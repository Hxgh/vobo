use crate::{
    compiler::*,
    controller::Controller,
    diagnostics::Diagnostics,
    engine::*,
    healer, now, prober, region,
    selector::*,
    store::*,
    subscription::{self, Cache},
    sysproxy::{Guard, Native},
};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{Mutex, watch};
use zelu_proto::*;
#[derive(Clone, Default, Serialize, Deserialize)]
struct Snapshot {
    config: CoreConfig,
    nodes: Vec<ProxyNode>,
    samples: Samples,
}
pub struct ZeluCore<E: EngineAdapter = SubprocessEngine> {
    guard: Guard,
    engine: E,
    store: Store,
    compiler: Compiler,
    units: Vec<ChannelUnit>,
    active: Snapshot,
    selector: Selector,
    status: CoreStatus,
    events: watch::Sender<CoreStatus>,
    diagnostics: Diagnostics,
    backoff: BTreeMap<String, healer::Backoff>,
    checks: BTreeMap<String, (u64, Option<String>, Option<DiagnosticLayer>)>,
    next_sample: u64,
    started: bool,
}
impl<E: EngineAdapter> ZeluCore<E> {
    pub fn new(store: Store, engine: E, topology: Topology) -> Result<Self> {
        let status = CoreStatus {
            version: env!("CARGO_PKG_VERSION").into(),
            ..Default::default()
        };
        let (events, _) = watch::channel(status.clone());
        let active = match store.load::<Option<Snapshot>>(LKG)? {
            Some(snapshot) => snapshot,
            None => Snapshot {
                config: store.load(CONFIG)?,
                ..Default::default()
            },
        };
        Ok(Self {
            guard: Guard::new(store.clone(), Native)?,
            compiler: Compiler::new(&store.0, topology),
            selector: store.load(SELECTED)?,
            diagnostics: Diagnostics::open(store.0.join("logs"))?,
            engine,
            active,
            store,
            status,
            events,
            units: vec![],
            backoff: BTreeMap::new(),
            checks: BTreeMap::new(),
            next_sample: 0,
            started: false,
        })
    }
    pub fn config(&self) -> &CoreConfig {
        &self.active.config
    }
    pub fn nodes(&self) -> &[ProxyNode] {
        &self.active.nodes
    }
    pub fn clear_logs(&mut self) -> Result<()> {
        self.diagnostics.clear_logs()
    }
    pub async fn close_flow(&self, id: &str) -> Result<()> {
        for u in &self.units {
            let _ = Controller::from(u).close(id).await;
        }
        Ok(())
    }
    pub fn status(&self) -> CoreStatus {
        self.status.clone()
    }
    pub fn subscribe(&self) -> watch::Receiver<CoreStatus> {
        self.events.subscribe()
    }
    pub fn engine_mut(&mut self) -> &mut E {
        &mut self.engine
    }
    fn notify(&mut self, issues: Vec<DiagnosticLayer>) {
        let diagnostic = healer::diagnose(issues);
        if diagnostic != self.status.diagnostic
            && let Some(issue) = &diagnostic
        {
            let _ = self.diagnostics.log("warn", &issue.action);
        }
        self.status.diagnostic = diagnostic;
        self.status.state = if !self.started {
            RunState::Stopped
        } else if self.status.diagnostic.is_some() {
            RunState::Degraded
        } else {
            RunState::Running
        };
        self.events.send_replace(self.status.clone());
    }
    pub async fn start(&mut self) -> Result<()> {
        if self.started {
            return Ok(());
        }
        let last = self.active.clone();
        if let Err(e) = self.apply(last.config.clone()).await {
            if last.nodes.is_empty() {
                return Err(e);
            }
            self.publish(last).await?;
        }
        Ok(())
    }
    pub async fn apply(&mut self, mut config: CoreConfig) -> Result<()> {
        let cache: Cache = self.store.load(CACHE)?;
        let mut nodes = vec![];
        let mut ids = BTreeSet::new();
        for s in &mut config.subscriptions {
            ensure!(
                !s.id.is_empty() && ids.insert(s.id.clone()),
                "duplicate subscription"
            );
            if let Some(entry) = cache.get(&s.id) {
                s.node_count = entry.nodes.len();
                s.last_refresh = Some(entry.refreshed);
                s.userinfo = entry.userinfo.clone();
                nodes.extend(entry.nodes.iter().cloned());
            }
        }
        let mut samples = self.active.samples.clone();
        samples.retain(|id, _| nodes.iter().any(|n| &n.id == id));
        self.publish(Snapshot {
            config,
            nodes,
            samples,
        })
        .await?;
        self.next_sample = 0;
        Ok(())
    }
    async fn publish(&mut self, next: Snapshot) -> Result<()> {
        let c = &next.config;
        let d = &c.default_channel;
        if d.enabled && d.take_system_proxy {
            ensure!(
                local_host(&d.listen_host) == "127.0.0.1" && d.auth.is_none(),
                "system proxy needs unauthenticated loopback"
            );
        }
        let units = self.compiler.compile(c, &next.nodes, &next.samples)?;
        let old_port = self.guard.port();
        let store = &self.store;
        let result = healer::publish(
            &mut self.engine,
            &self.units,
            &units,
            Duration::from_secs(5),
            || {
                if d.enabled && d.take_system_proxy {
                    self.guard.enable(d.port)?
                } else {
                    self.guard.restore()?
                }
                store.save(CONFIG, c)?;
                store.save(LKG, &next)
            },
        )
        .await;
        if let Err(e) = result {
            self.checks.clear();
            self.next_sample = 0;
            for ch in &mut self.status.residential_channels {
                ch.locked = true;
            }
            if let Some(p) = old_port {
                self.guard.enable(p)?
            } else {
                self.guard.restore()?
            }
            store.save(CONFIG, &self.active.config)?;
            self.notify(vec![DiagnosticLayer::Engine]);
            return Err(e);
        }
        for u in &units {
            if !self.units.contains(u) {
                for p in &u.probes {
                    self.checks.remove(&p.id);
                }
                if u.id == "default" {
                    self.status.default_channel = ChannelStatus {
                        id: "default".into(),
                        running: d.enabled,
                        ..Default::default()
                    };
                    if d.enabled
                        && let Some(id) = &self.selector.current
                        && pool(c, &next.nodes, None, true).iter().any(|n| &n.id == id)
                        && Controller::from(u).select("default", id).await.is_ok()
                    {
                        self.status.default_channel.current_node = Some(id.clone());
                        self.status.default_channel.locked = false;
                    }
                }
            }
        }
        self.status.residential_channels = units
            .iter()
            .flat_map(|u| &u.probes)
            .map(|p| {
                if self.checks.contains_key(&p.id)
                    && let Some(s) = self
                        .status
                        .residential_channels
                        .iter()
                        .find(|s| s.id == p.id)
                {
                    return s.clone();
                }
                ChannelStatus {
                    id: p.id.clone(),
                    running: true,
                    ..Default::default()
                }
            })
            .collect();
        self.status.available_regions = region::counts(pool(c, &next.nodes, None, false));
        if !d.enabled {
            self.status.default_channel = ChannelStatus::default();
        }
        self.active = next;
        self.units = units;
        self.started = true;
        self.notify(vec![]);
        Ok(())
    }
    pub fn stop(&mut self) -> Result<()> {
        self.guard.restore()?;
        for u in &self.units {
            self.engine.stop(&u.id)?;
        }
        self.units.clear();
        self.checks.clear();
        self.started = false;
        self.status.default_channel = ChannelStatus::default();
        self.status.residential_channels.clear();
        self.notify(vec![]);
        Ok(())
    }
    pub async fn refresh(&mut self, id: &str) -> Result<()> {
        let c = &self.active.config;
        let source = c
            .subscriptions
            .iter()
            .find(|s| s.id == id)
            .context("unknown subscription")?;
        let d = &c.default_channel;
        let proxy = if d.enabled && !self.status.default_channel.locked {
            let mut url = url::Url::parse(&format!(
                "http://{}",
                std::net::SocketAddr::new(local_host(&d.listen_host).parse()?, d.port)
            ))?;
            if let Some(a) = &d.auth {
                url.set_username(&a.username)
                    .map_err(|_| anyhow::anyhow!("username"))?;
                url.set_password(Some(&a.password))
                    .map_err(|_| anyhow::anyhow!("password"))?;
            }
            Some(url.to_string())
        } else {
            None
        };
        if let Err(e) =
            subscription::refresh(&self.store, source, proxy.as_deref(), proxy.is_some()).await
        {
            let mut issues = vec![DiagnosticLayer::Subscription];
            issues.extend(network_issues().await);
            self.notify(issues);
            return Err(e);
        }
        self.apply(c.clone()).await
    }
    async fn choose(&mut self, now: u64) -> Result<()> {
        let Some(u) = self.units.iter().find(|u| u.id == "default") else {
            return Ok(());
        };
        let ctrl = Controller::from(u);
        let c = &self.active.config;
        let nodes = &self.active.nodes;
        let mut ids: BTreeSet<_> = pool(c, nodes, None, false)
            .iter()
            .map(|n| n.id.clone())
            .collect();
        for ch in c.residential_channels.iter().filter(|ch| ch.enabled) {
            ids.extend(
                pool(c, nodes, Some(&ch.transit), true)
                    .iter()
                    .map(|n| n.id.clone()),
            );
        }
        let names: Vec<_> = ids
            .into_iter()
            .filter(|id| self.selector.ready(id, now))
            .collect();
        let samples = prober::sample(&ctrl, names.clone()).await;
        for id in names {
            self.selector
                .record(&id, samples.contains_key(&id), now, &c.policy);
        }
        let ranked = self
            .selector
            .rank(pool(c, nodes, None, true), &samples, &c.policy, now);
        let previous = self.selector.current.clone();
        let selected = self.selector.choose(&ranked, &samples, &c.policy, now);
        if c.default_channel.enabled {
            ctrl.select("default", selected.as_deref().unwrap_or("REJECT"))
                .await?;
            if let Some(old) = previous
                && !samples.contains_key(&old)
            {
                close_chains(&ctrl, &old).await;
            }
            self.status.default_channel = ChannelStatus {
                id: "default".into(),
                running: true,
                locked: selected.is_none() && c.default_channel.mode != Mode::Direct,
                latency_ms: selected.as_ref().map(|id| samples[id]),
                current_node: selected,
                ..Default::default()
            };
        }
        self.store.save(SELECTED, &self.selector)?;
        if self.active.samples != samples {
            let mut next = self.active.clone();
            next.samples = samples;
            if self
                .compiler
                .compile(&next.config, &next.nodes, &next.samples)?
                != self.units
            {
                self.publish(next).await?;
            } else {
                self.active.samples = next.samples;
            }
        }
        self.status.available_regions = region::counts(
            pool(&self.active.config, &self.active.nodes, None, false)
                .into_iter()
                .filter(|n| self.active.samples.contains_key(&n.id)),
        );
        Ok(())
    }
    pub async fn tick(&mut self, force: bool) -> Result<()> {
        if !self.started {
            return Ok(());
        }
        let now = now();
        let mut issues = vec![];
        let mut dead = BTreeSet::new();
        for u in &self.units {
            if !self.engine.is_alive(&u.id) {
                let b = self.backoff.entry(u.id.clone()).or_default();
                if now >= b.next {
                    b.fail(now);
                    if self.engine.start(u).is_ok()
                        && healer::confirm(&mut self.engine, u, Duration::from_secs(3))
                            .await
                            .is_ok()
                    {
                        self.next_sample = 0;
                        for p in &u.probes {
                            self.checks.remove(&p.id);
                        }
                        continue;
                    }
                    self.engine.stop(&u.id)?;
                }
                dead.insert(u.id.clone());
                issues.push(DiagnosticLayer::Engine);
                for s in &mut self.status.residential_channels {
                    if u.probes.iter().any(|p| p.id == s.id) {
                        s.running = false;
                        s.locked = true;
                    }
                }
                if u.id == "default" {
                    self.status.default_channel.running = false;
                    self.status.default_channel.locked = true;
                }
            } else if self.backoff.get(&u.id).is_some_and(|b| now > b.next + 60) {
                self.backoff.remove(&u.id);
            }
        }
        if (force || now >= self.next_sample) && !dead.contains("default") {
            self.next_sample = now + 30;
            if self.choose(now).await.is_err() {
                issues.push(DiagnosticLayer::Engine);
            }
        }
        let d = &self.active.config.default_channel;
        if d.enabled
            && d.mode != Mode::Direct
            && self.status.default_channel.locked
            && !dead.contains("default")
        {
            issues.push(if self.active.nodes.is_empty() {
                DiagnosticLayer::Subscription
            } else {
                DiagnosticLayer::Transit
            });
        }
        let mut traffic = TrafficSnapshot {
            timestamp: now,
            ..Default::default()
        };
        let mut rates = tokio::task::JoinSet::new();
        for u in &self.units {
            if dead.contains(&u.id) {
                continue;
            }
            let ctrl = Controller::from(u);
            let meter = ctrl.clone();
            rates.spawn(async move { meter.traffic().await });
            for p in &u.probes {
                let (due, old, issue) = self.checks.entry(p.id.clone()).or_default();
                if force || now >= *due {
                    let status = self
                        .status
                        .residential_channels
                        .iter_mut()
                        .find(|s| s.id == p.id)
                        .unwrap();
                    match prober::verify(&ctrl, p, old.as_deref()).await {
                        Ok((s, reason, selected)) => {
                            if s.locked {
                                close_chains(&ctrl, &crate::rules::data(&p.id)).await;
                            }
                            *status = s;
                            *old = selected;
                            *issue = reason;
                            *due = now.saturating_add(p.interval);
                        }
                        Err(_) => {
                            if ctrl
                                .select(&crate::rules::data(&p.id), "REJECT")
                                .await
                                .is_err()
                            {
                                self.engine.stop(&u.id)?;
                                status.running = false;
                            }
                            status.locked = true;
                            *old = None;
                            *issue = Some(DiagnosticLayer::Engine);
                        }
                    }
                }
                if let Some(i) = issue {
                    issues.push(i.clone());
                }
            }
        }
        while let Some(result) = rates.join_next().await {
            if let Ok(Ok(t)) = result {
                traffic.up += t.up;
                traffic.down += t.down;
            }
        }
        if !issues.is_empty() {
            issues.extend(network_issues().await);
        }
        self.diagnostics.record(traffic);
        self.notify(issues);
        Ok(())
    }
    pub async fn execute(&mut self, command: CoreCommand) -> Result<CoreReply> {
        match command {
            CoreCommand::Status => (),
            CoreCommand::GetConfig => return Ok(CoreReply::Config(Box::new(self.active.config.clone()))),
            CoreCommand::Start => self.start().await?,
            CoreCommand::Stop => self.stop()?,
            CoreCommand::Apply(c) => self.apply(*c).await?,
            CoreCommand::Refresh(id) => self.refresh(&id).await?,
            CoreCommand::Check => self.tick(true).await?,
            CoreCommand::Traffic => return Ok(CoreReply::Traffic(self.diagnostics.history())),
            CoreCommand::Logs => return Ok(CoreReply::Logs(self.diagnostics.logs())),
            CoreCommand::ClearLogs => {
                self.clear_logs()?;
                return Ok(CoreReply::Logs(vec![]));
            }
            CoreCommand::CloseFlow(id) => {
                self.close_flow(&id).await?;
                let mut flows = vec![];
                for u in &self.units {
                    flows.extend(Controller::from(u).connections().await?);
                }
                return Ok(CoreReply::Flows(flows));
            }
            CoreCommand::Flows => {
                let mut flows = vec![];
                for u in &self.units {
                    flows.extend(Controller::from(u).connections().await?);
                }
                return Ok(CoreReply::Flows(flows));
            }
        }
        Ok(CoreReply::Status(Box::new(self.status())))
    }
    pub fn schedule(core: &Arc<Mutex<Self>>) -> tokio::task::JoinHandle<()>
    where
        E: 'static,
    {
        let weak = Arc::downgrade(core);
        tokio::spawn(async move {
            while let Some(core) = weak.upgrade() {
                {
                    let mut core = core.lock().await;
                    if let Err(e) = core.tick(false).await {
                        let _ = core.diagnostics.log("error", &e.to_string());
                    }
                }
                drop(core);
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        })
    }
}
async fn close_chains(ctrl: &Controller, name: &str) {
    if let Ok(flows) = ctrl.connections().await {
        for f in flows {
            if f.chains.iter().any(|n| n == name) {
                let _ = ctrl.close(&f.id).await;
            }
        }
    }
}
async fn network_issues() -> Option<DiagnosticLayer> {
    let socket = tokio::net::UdpSocket::bind("0.0.0.0:0").await.ok()?;
    if socket.connect("1.1.1.1:443").await.is_err() {
        return Some(DiagnosticLayer::Network);
    }
    if !matches!(
        tokio::time::timeout(
            Duration::from_secs(2),
            tokio::net::lookup_host(("www.gstatic.com", 443))
        )
        .await,
        Ok(Ok(_))
    ) {
        return Some(DiagnosticLayer::Dns);
    }
    None
}
