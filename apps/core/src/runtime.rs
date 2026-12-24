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
    configs: watch::Sender<CoreConfig>,
    generation: u64,
    force: bool,
    next_rules: u64,
    refresh_retries: BTreeMap<String, (u64, usize)>,
}
impl<E: EngineAdapter> ZeluCore<E> {
    pub fn new(store: Store, engine: E, topology: Topology) -> Result<Self> {
        let runtime = store.0.clone();
        Self::new_with_runtime(store, engine, topology, &runtime)
    }
    pub fn new_with_runtime(
        store: Store,
        engine: E,
        topology: Topology,
        runtime: &std::path::Path,
    ) -> Result<Self> {
        // mihomo v1.19.35 ignores the bearer secret on local controllers and
        // chmods Unix sockets to 0666. The parent directory is the access boundary.
        #[cfg(unix)]
        {
            use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(runtime)?;
            let meta = runtime.symlink_metadata()?;
            // SAFETY: geteuid has no preconditions.
            ensure!(
                meta.is_dir() && meta.uid() == unsafe { libc::geteuid() },
                "runtime must be a directory owned by the current user"
            );
            std::fs::set_permissions(runtime, std::fs::Permissions::from_mode(0o700))?;
        }
        #[cfg(not(unix))]
        std::fs::create_dir_all(runtime)?;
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
            compiler: Compiler::new(runtime, topology),
            selector: store.load(SELECTED)?,
            diagnostics: Diagnostics::open(store.0.join("logs"))?,
            engine,
            configs: watch::channel(active.config.clone()).0,
            generation: 0,
            next_rules: 0,
            refresh_retries: BTreeMap::new(),
            force: false,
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
    pub fn subscribe_config(&self) -> watch::Receiver<CoreConfig> {
        self.configs.subscribe()
    }
    /// Install the read-only baseline before starting. Legacy hosts without one
    /// use local-network rules and MATCH only, never nonexistent providers.
    pub fn set_rule_baseline(&mut self, dir: impl AsRef<std::path::Path>) -> Result<()> {
        ensure!(!self.started, "set rule baseline before starting");
        self.compiler.rule_dir = Some(crate::rules::baseline(&self.store, dir.as_ref())?);
        Ok(())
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
        self.generation = self.generation.wrapping_add(1);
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
        if self.active.config.default_channel.rule_update_interval_secs
            != d.rule_update_interval_secs
            || self.next_rules == 0
        {
            self.next_rules = now().saturating_add(d.rule_update_interval_secs);
        }
        if *self.configs.borrow() != next.config {
            self.refresh_retries.retain(|id, _| {
                c.subscriptions
                    .iter()
                    .any(|s| &s.id == id && self.active.config.subscriptions.contains(s))
            });
            self.configs.send_replace(next.config.clone());
        }
        self.active = next;
        self.units = units;
        self.started = true;
        self.notify(vec![]);
        Ok(())
    }
    pub fn stop(&mut self) -> Result<()> {
        self.generation = self.generation.wrapping_add(1);
        let mut result = self.guard.restore();
        self.units.retain(|u| match self.engine.stop(&u.id) {
            Ok(()) => false,
            Err(e) => {
                if result.is_ok() {
                    result = Err(e);
                }
                true
            }
        });
        self.checks.clear();
        self.started = false;
        self.status.default_channel = ChannelStatus::default();
        self.status.residential_channels.clear();
        self.notify(vec![]);
        result
    }
    fn healthy_proxy(&self) -> Result<Option<String>> {
        let c = &self.active.config;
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
        Ok(proxy)
    }
    pub async fn refresh(&mut self, id: &str) -> Result<()> {
        let c = &self.active.config;
        let source = c
            .subscriptions
            .iter()
            .find(|s| s.id == id)
            .context("unknown subscription")?;
        let proxy = self.healthy_proxy()?;
        if let Err(e) =
            subscription::refresh(&self.store, source, proxy.as_deref(), proxy.is_some()).await
        {
            let mut issues = vec![DiagnosticLayer::Subscription];
            issues.extend(network_issues().await);
            self.notify(issues);
            return Err(e);
        }
        self.apply(c.clone()).await?;
        self.refresh_retries.remove(id);
        Ok(())
    }
    fn due_subscription(&self, now: u64) -> Option<&SubscriptionSource> {
        self.config()
            .subscriptions
            .iter()
            .filter(|s| s.enabled && s.update_interval_secs != 0)
            .filter_map(|s| {
                let due = self.refresh_retries.get(&s.id).map_or_else(
                    || {
                        s.last_refresh
                            .map_or(0, |t| t.saturating_add(s.update_interval_secs))
                    },
                    |retry| retry.0,
                );
                (due <= now).then_some((due, s))
            })
            .min_by_key(|(due, _)| *due)
            .map(|(_, source)| source)
    }
    async fn install_subscription(
        &mut self,
        id: &str,
        entry: subscription::CacheEntry,
    ) -> Result<()> {
        // parse() returns unique nodes in stable ID order. Compare with the running
        // snapshot, not a cache that may have survived an interrupted publication.
        let changed = self
            .nodes()
            .iter()
            .filter(|n| n.subscription_id == id)
            .ne(&entry.nodes);
        let mut config = self.config().clone();
        let source = config
            .subscriptions
            .iter_mut()
            .find(|s| s.id == id)
            .context("missing subscription")?;
        source.last_refresh = Some(entry.refreshed);
        source.node_count = entry.nodes.len();
        source.userinfo = entry.userinfo.clone();
        let mut cache: Cache = self.store.load(CACHE)?;
        let previous = cache.insert(id.to_owned(), entry);
        self.store.save(CACHE, &cache)?;
        let result = async {
            if changed {
                return self.apply(config).await;
            }
            let mut next = self.active.clone();
            next.config = config;
            self.store.save(CONFIG, &next.config)?;
            if let Err(e) = self.store.save(LKG, &next) {
                self.store.save(CONFIG, self.config())?;
                return Err(e);
            }
            self.configs.send_replace(next.config.clone());
            self.active = next;
            Ok(())
        }
        .await;
        if result.is_err() {
            cache.remove(id);
            if let Some(old) = previous {
                cache.insert(id.to_owned(), old);
            }
            self.store.save(CACHE, &cache)?;
        }
        result
    }
    fn names(&self, now: u64) -> Vec<String> {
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
        ids.into_iter()
            .filter(|id| self.selector.ready(id, now))
            .collect()
    }
    async fn choose(&mut self, now: u64, names: Vec<String>, samples: Samples) -> Result<()> {
        let Some(u) = self.units.iter().find(|u| u.id == "default") else {
            return Ok(());
        };
        let ctrl = Controller::from(u);
        let c = &self.active.config;
        let nodes = &self.active.nodes;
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
    async fn supervise(&mut self, now: u64) -> Result<(Vec<DiagnosticLayer>, BTreeSet<String>)> {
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
        Ok((issues, dead))
    }
    pub async fn tick(&mut self, force: bool) -> Result<()> {
        Self::cycle(&Mutex::new(self), force).await
    }
    async fn cycle(
        core: &Mutex<impl std::borrow::BorrowMut<Self> + Send>,
        force: bool,
    ) -> Result<()> {
        let now = now();
        let (generation, force, mut issues, dead, plan) = {
            let mut guard = core.lock().await;
            let this = guard.borrow_mut();
            if !this.started {
                return Ok(());
            }
            let force = std::mem::take(&mut this.force) || force;
            let (issues, dead) = this.supervise(now).await?;
            let plan = if (force || now >= this.next_sample) && !dead.contains("default") {
                this.units
                    .iter()
                    .find(|u| u.id == "default")
                    .map(|u| (Controller::from(u), this.names(now)))
            } else {
                None
            };
            (this.generation, force, issues, dead, plan)
        };
        if let Some((ctrl, names)) = plan {
            let samples = prober::sample(&ctrl, names.clone()).await;
            let mut guard = core.lock().await;
            let this = guard.borrow_mut();
            if generation != this.generation {
                return Ok(());
            }
            this.next_sample = now + 30;
            if this.choose(now, names, samples).await.is_err() {
                issues.push(DiagnosticLayer::Engine);
            }
        }
        let mut rates = tokio::task::JoinSet::new();
        let mut probes = vec![];
        {
            let mut guard = core.lock().await;
            let this = guard.borrow_mut();
            if generation != this.generation {
                return Ok(());
            }
            let d = &this.active.config.default_channel;
            if d.enabled
                && d.mode != Mode::Direct
                && this.status.default_channel.locked
                && !dead.contains("default")
            {
                issues.push(if this.active.nodes.is_empty() {
                    DiagnosticLayer::Subscription
                } else {
                    DiagnosticLayer::Transit
                });
            }
            for u in &this.units {
                if dead.contains(&u.id) {
                    continue;
                }
                let meter = Controller::from(u);
                rates.spawn(async move { meter.traffic().await });
                for p in &u.probes {
                    let (due, old, issue) = this.checks.entry(p.id.clone()).or_default();
                    if force || now >= *due {
                        probes.push((u.id.clone(), Controller::from(u), p.clone(), old.clone()));
                    } else {
                        issues.extend(issue.clone());
                    }
                }
            }
        }
        for (id, ctrl, p, old) in probes {
            let result = prober::evaluate(&ctrl, &p, old.as_deref()).await;
            let group = crate::rules::data(&p.id);
            let mut guard = core.lock().await;
            let this = guard.borrow_mut();
            if generation != this.generation {
                return Ok(());
            }
            let status = this
                .status
                .residential_channels
                .iter_mut()
                .find(|s| s.id == p.id)
                .context("missing channel")?;
            if let Ok((s, reason, selected)) = result
                && ctrl
                    .select(&group, selected.as_deref().unwrap_or("REJECT"))
                    .await
                    .is_ok()
            {
                *status = s;
                issues.extend(reason.clone());
                this.checks.insert(
                    p.id.clone(),
                    (now.saturating_add(p.interval), selected, reason),
                );
            } else {
                status.locked = true;
                this.checks.remove(&p.id);
                issues.push(DiagnosticLayer::Engine);
                if ctrl.select(&group, "REJECT").await.is_err() {
                    this.engine.stop(&id)?;
                    status.running = false;
                }
            }
            let locked = status.locked;
            drop(guard);
            if locked {
                close_chains(&ctrl, &group).await;
            }
        }
        let mut traffic = TrafficSnapshot {
            timestamp: now,
            ..Default::default()
        };
        while let Some(result) = rates.join_next().await {
            if let Ok(Ok(t)) = result {
                traffic.up += t.up;
                traffic.down += t.down;
            }
        }
        if !issues.is_empty() {
            issues.extend(network_issues().await);
        }
        let mut guard = core.lock().await;
        let this = guard.borrow_mut();
        if generation != this.generation {
            return Ok(());
        }
        this.diagnostics.record(traffic);
        this.notify(issues);
        // One oldest-due source per scheduler cycle. Never let an obsolete
        // download write the shared cache after a stop, edit or manual refresh.
        let Some(source) = this.due_subscription(now).cloned() else {
            return Ok(());
        };
        let proxy = this.healthy_proxy()?;
        drop(guard);
        let downloaded = subscription::download(&source, proxy.as_deref(), proxy.is_some()).await;
        let mut guard = core.lock().await;
        let this = guard.borrow_mut();
        if generation != this.generation {
            return Ok(());
        }
        let result = match downloaded {
            Ok(entry) => this.install_subscription(&source.id, entry).await,
            Err(e) => Err(e),
        };
        if let Err(e) = result {
            let (due, step) = this.refresh_retries.entry(source.id).or_default();
            *due = crate::now().saturating_add([300, 900, 3600][*step]);
            *step = (*step + 1).min(2);
            return Err(e);
        }
        this.refresh_retries.remove(&source.id);
        Ok(())
    }
    pub async fn execute(&mut self, command: CoreCommand) -> Result<CoreReply> {
        match command {
            CoreCommand::Status => (),
            CoreCommand::GetConfig => {
                return Ok(CoreReply::Config(Box::new(self.active.config.clone())));
            }
            CoreCommand::Start => self.start().await?,
            CoreCommand::Stop => self.stop()?,
            CoreCommand::Apply(c) => self.apply(*c).await?,
            CoreCommand::Refresh(id) => self.refresh(&id).await?,
            CoreCommand::Check => self.force = true,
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
    async fn install_rules(&mut self, candidate: tempfile::TempDir) -> Result<()> {
        let old = self.compiler.rule_dir.clone().context("no rule baseline")?;
        if crate::rules::SETS.iter().all(|name| {
            let file=format!("{name}.mrs");
            matches!((std::fs::read(old.join(&file)),std::fs::read(candidate.path().join(file))),(Ok(a),Ok(b)) if a==b)
        }) {return Ok(());}
        let version = uuid::Uuid::new_v4();
        let path = old.with_file_name(version.to_string());
        std::fs::rename(candidate.path(), &path)?;
        self.compiler.rule_dir = Some(path.clone());
        let result: Result<()> = async {
            let next = self.compiler.compile(
                &self.active.config,
                &self.active.nodes,
                &self.active.samples,
            )?;
            // Generation paths are immutable. The pointer is committed only after
            // isolated validation and a successful start; rollback still sees old files.
            let selected = &self.status.default_channel.current_node;
            let store = &self.store;
            healer::publish_async(
                &mut self.engine,
                &self.units,
                &next,
                Duration::from_secs(5),
                async {
                    if let Some(node) = selected {
                        let unit = next
                            .iter()
                            .find(|u| u.id == "default")
                            .context("missing default channel")?;
                        Controller::from(unit).select("default", node).await?;
                    }
                    store.save(crate::rules::CURRENT, &version)
                },
            )
            .await?;
            self.units = next;
            Ok(())
        }
        .await;
        self.generation = self.generation.wrapping_add(1);
        self.next_sample = 0;
        if result.is_err() {
            self.compiler.rule_dir = Some(old);
            let _ = std::fs::remove_dir_all(path);
        } else if old.file_name().is_some_and(|n| n != "baseline") {
            let _ = std::fs::remove_dir_all(old);
        }
        if let Some(u) = self.units.iter().find(|u| u.id == "default") {
            if result.is_err()
                && let Some(node) = &self.status.default_channel.current_node
            {
                self.status.default_channel.locked =
                    Controller::from(u).select("default", node).await.is_err();
            }
            for status in &mut self.status.residential_channels {
                if u.probes.iter().any(|p| p.id == status.id) {
                    self.checks.remove(&status.id);
                    status.locked = true;
                }
            }
        }
        result
    }
    async fn update_rules(weak: &std::sync::Weak<Mutex<Self>>) -> Result<()> {
        let (generation, root, proxy) = {
            let Some(core) = weak.upgrade() else {
                return Ok(());
            };
            let mut this = core.lock().await;
            let d = &this.active.config.default_channel;
            if !this.started
                || !d.enabled
                || d.mode != Mode::Smart
                || d.rule_update_interval_secs == 0
                || now() < this.next_rules
            {
                return Ok(());
            }
            let Some(dir) = &this.compiler.rule_dir else {
                return Ok(());
            };
            let root = dir.parent().context("missing rule root")?.to_owned();
            this.next_rules = now().saturating_add(d.rule_update_interval_secs);
            (this.generation, root, this.healthy_proxy()?)
        };
        let candidate = crate::rules::download(&root, proxy.as_deref()).await?;
        if let Some(core) = weak.upgrade() {
            let mut this = core.lock().await;
            if this.generation == generation {
                this.install_rules(candidate).await?;
            }
        }
        Ok(())
    }
    pub fn schedule(core: &Arc<Mutex<Self>>) -> tokio::task::JoinHandle<()>
    where
        E: 'static,
    {
        let weak = Arc::downgrade(core);
        tokio::spawn(async move {
            let cycles = async {
                while let Some(core) = weak.upgrade() {
                    if let Err(e) = Self::cycle(core.as_ref(), false).await {
                        let _ = core.lock().await.diagnostics.log("error", &e.to_string());
                    }
                    drop(core);
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
            };
            let updates = async {
                loop {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    if let Err(e) = Self::update_rules(&weak).await
                        && let Some(core) = weak.upgrade()
                    {
                        let _ = core.lock().await.diagnostics.log("warn", &e.to_string());
                    }
                }
            };
            tokio::select! {_=cycles=>(),_=updates=>()}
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
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn scheduled_subscription_refresh() -> Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let mut core = ZeluCore::new(store.clone(), MockEngine::default(), Topology::MultiProcess)?;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let mut c = CoreConfig::default();
        for id in ["disabled", "a", "b"] {
            c.subscriptions.push(SubscriptionSource {
                id: id.into(),
                url: format!("http://{}/{id}", listener.local_addr()?),
                update_interval_secs: if id == "disabled" { 0 } else { 43200 },
                ..Default::default()
            });
        }
        core.apply(c).await?;
        let core = Mutex::new(core);
        let node = "socks5://example.com:443#HK";
        let cycle = async |id: &str, body: &str, stale: bool| -> Result<()> {
            let serve = async {
                let (mut stream, _) = listener.accept().await?;
                let mut buf = [0; 1024];
                let n = stream.read(&mut buf).await?;
                assert!(String::from_utf8_lossy(&buf[..n]).starts_with(&format!("GET /{id} ")));
                // The download must not hold the core lock.
                let mut guard = core.try_lock().unwrap();
                if stale {
                    guard.stop()?;
                }
                drop(guard);
                stream.write_all(format!("HTTP/1.1 200 OK\r\nSubscription-Userinfo: total=42\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await?;
                Ok::<_, anyhow::Error>(())
            };
            let (result, served) = tokio::time::timeout(Duration::from_secs(3), async {
                tokio::join!(ZeluCore::cycle(&core, false), serve)
            })
            .await?;
            served?;
            result
        };
        cycle("a", node, false).await?;
        assert_eq!(core.lock().await.nodes().len(), 1);
        cycle("b", node, false).await?;
        let before = {
            let mut guard = core.lock().await;
            assert_eq!(guard.nodes().len(), 2);
            assert!(guard.due_subscription(now()).is_none());
            guard.active.config.subscriptions[1].last_refresh = Some(1);
            guard.generation
        };
        cycle("a", node, false).await?;
        {
            let mut guard = core.lock().await;
            assert_eq!(guard.generation, before);
            assert!(guard.due_subscription(now()).is_none());
            assert_eq!(
                guard.config().subscriptions[1]
                    .userinfo
                    .as_ref()
                    .unwrap()
                    .total,
                42
            );
            guard.active.config.subscriptions[1].last_refresh = Some(1);
        }
        for delay in [300, 900, 3600, 3600] {
            assert!(cycle("a", "proxies: []", false).await.is_err());
            let mut guard = core.lock().await;
            let due = guard.refresh_retries["a"].0;
            assert!(due >= now() + delay - 5 && due <= now() + delay);
            assert!(guard.due_subscription(due - 1).is_none());
            assert_eq!(guard.due_subscription(due).unwrap().id, "a");
            guard.tick(false).await?;
            assert_eq!(store.load::<Cache>(CACHE)?["a"].nodes[0].name, "HK");
            guard.refresh_retries.get_mut("a").unwrap().0 = 0;
        }
        cycle("a", "socks5://example.com:443#JP", false).await?;
        {
            let mut guard = core.lock().await;
            assert!(guard.refresh_retries.is_empty());
            assert_eq!(guard.generation, before + 1);
            assert_eq!(guard.nodes()[0].name, "JP");
            guard.active.config.subscriptions[1].last_refresh = Some(1);
        }
        cycle("a", node, true).await?;
        assert_eq!(store.load::<Cache>(CACHE)?["a"].nodes[0].name, "JP");
        Ok(())
    }
    #[tokio::test]
    async fn rule_generation_is_atomic_and_isolated() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let mut core = ZeluCore::new(store.clone(), MockEngine::default(), Topology::MultiProcess)?;
        // The mock engine checks publication semantics; live.rs uses real MRS.
        let files = || -> Result<tempfile::TempDir> {
            let dir = tempfile::tempdir_in(tmp.path())?;
            for name in crate::rules::SETS {
                std::fs::write(dir.path().join(format!("{name}.mrs")), b"mock")?;
            }
            Ok(dir)
        };
        let old = files()?;
        std::fs::write(old.path().join("geoip-cn.mrs"), b"old")?;
        core.compiler.rule_dir = Some(old.path().to_owned());
        let mut config = CoreConfig::default();
        config.default_channel.enabled = true;
        config.residential_channels.push(ResidentialChannelConfig {
            id: "home".into(),
            exit_id: "exit".into(),
            enabled: true,
            transit: Transit::Direct,
            ..Default::default()
        });
        config.exits.push(ResidentialExit {
            id: "exit".into(),
            server: "example.com".into(),
            port: 443,
            ..Default::default()
        });
        core.apply(config).await?;
        let before = core.engine.active.clone();
        core.engine.events.clear();
        core.engine.invalid.insert("default".into());
        assert!(core.install_rules(files()?).await.is_err());
        core.engine.invalid.clear();
        core.engine.fail_next_start.insert("default".into());
        assert!(core.install_rules(files()?).await.is_err());
        assert_eq!(core.engine.active, before);
        assert!(
            store
                .load::<Option<uuid::Uuid>>(crate::rules::CURRENT)?
                .is_none()
        );
        assert!(old.path().is_dir());
        core.install_rules(files()?).await?;
        let current = store
            .load::<Option<uuid::Uuid>>(crate::rules::CURRENT)?
            .unwrap();
        assert!(core.engine.active["default"].contains(&current.to_string()));
        assert!(core.engine.events.iter().all(|e| e.ends_with(":default")));
        Ok(())
    }
}
