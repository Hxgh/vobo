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
use sha2::Digest;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    time::Duration,
};
use tokio::sync::{Mutex, watch};
use vobo_proto::*;
#[derive(Clone, Default, Serialize, Deserialize)]
struct Snapshot {
    config: CoreConfig,
    nodes: Vec<ProxyNode>,
    samples: Samples,
}
#[derive(Clone, Default, Serialize, Deserialize)]
struct MobileState {
    target: Option<VpnExit>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum SampleBand {
    Current,
    Candidates,
    Full,
    Recovery,
}

pub struct VoboCore<E: EngineAdapter = SubprocessEngine> {
    guard: Guard,
    engine: E,
    store: Store,
    compiler: Compiler,
    units: Vec<ChannelUnit>,
    active: Snapshot,
    selector: Selector,
    saved_selector: Option<Selector>,
    status: CoreStatus,
    events: watch::Sender<CoreStatus>,
    diagnostics: Diagnostics,
    backoff: BTreeMap<String, healer::Backoff>,
    checks: BTreeMap<String, (u64, Option<String>, Option<DiagnosticLayer>)>,
    next_sample: u64,
    next_candidates: u64,
    next_full: u64,
    next_recovery: u64,
    recovery_offset: usize,
    sample_revision: u64,
    last_timers: (u64, usize),
    started: bool,
    mobile_target: Option<VpnExit>,
    configs: watch::Sender<CoreConfig>,
    generation: u64,
    force: bool,
    next_rules: u64,
    rule_retries: usize,
    rules_updated_at: Option<u64>,
    refresh_retries: BTreeMap<String, (u64, usize)>,
}
impl<E: EngineAdapter> VoboCore<E> {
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
            cleanup_stale_sockets(runtime);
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
        let mobile_target = if topology == Topology::SingleInstance {
            match store.load::<Option<MobileState>>(MOBILE)? {
                Some(m) => m.target,
                None => infer_legacy_mobile_target(&active.config),
            }
        } else {
            None
        };
        let mut core = Self {
            guard: Guard::new(store.clone(), Native)?,
            compiler: Compiler::new(runtime, topology),
            selector: store.load(SELECTED)?,
            saved_selector: None,
            diagnostics: Diagnostics::open(store.0.join("logs"))?,
            engine,
            configs: watch::channel(active.config.clone()).0,
            generation: 0,
            next_rules: 0,
            rule_retries: 0,
            rules_updated_at: None,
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
            next_candidates: 0,
            next_full: 0,
            next_recovery: 0,
            recovery_offset: 0,
            sample_revision: 0,
            last_timers: (0, 0),
            started: false,
            mobile_target,
        };
        core.sync_status_meta();
        core.events.send_replace(core.status.clone());
        Ok(core)
    }
    pub fn subscribe_config(&self) -> watch::Receiver<CoreConfig> {
        self.configs.subscribe()
    }
    /// Install the read-only baseline before starting. Legacy hosts without one
    /// use local-network rules and MATCH only, never nonexistent providers.
    pub fn set_rule_baseline(&mut self, dir: impl AsRef<std::path::Path>) -> Result<()> {
        ensure!(!self.started, "set rule baseline before starting");
        let installed = crate::rules::baseline(&self.store, dir.as_ref())?;
        self.rules_updated_at =
            file_mtime(&self.store.0.join(crate::rules::CURRENT)).or_else(|| file_mtime(&installed));
        self.compiler.rule_dir = Some(installed);
        Ok(())
    }
    pub fn config(&self) -> &CoreConfig {
        &self.active.config
    }
    fn effective_config<'a>(&self, raw: &'a CoreConfig) -> Cow<'a, CoreConfig> {
        effective_config_for(self.compiler.topology, raw, self.mobile_target.as_ref())
    }
    pub fn mobile_target(&self) -> Option<&VpnExit> {
        self.mobile_target.as_ref()
    }
    fn default_enabled(&self) -> bool {
        match self.compiler.topology {
            Topology::MultiProcess => self.active.config.default_channel.enabled,
            Topology::SingleInstance => self.mobile_target == Some(VpnExit::Default),
        }
    }
    pub fn has_enabled_channels(&self) -> bool {
        let eff = self.effective_config(&self.active.config);
        eff.default_channel.enabled || eff.residential_channels.iter().any(|ch| ch.enabled)
    }
    pub fn can_start_current(&self) -> bool {
        let eff = self.effective_config(&self.active.config);
        Self::can_start(&eff, &self.active.nodes)
    }
    pub fn can_resume(store: &Store) -> bool {
        let snapshot = match store.load_readonly::<Option<Snapshot>>(LKG) {
            Ok(Some(snapshot)) => snapshot,
            Ok(None) => match store.load_readonly::<CoreConfig>(CONFIG) {
                Ok(config) => Snapshot {
                    config,
                    ..Default::default()
                },
                Err(_) => return false,
            },
            Err(_) => return false,
        };
        let target = match store.load_readonly::<Option<MobileState>>(MOBILE) {
            Ok(Some(m)) => m.target,
            Ok(None) => infer_legacy_mobile_target(&snapshot.config),
            Err(_) => return false,
        };
        let eff = effective_config_for(Topology::SingleInstance, &snapshot.config, target.as_ref());
        Self::can_start(&eff, &snapshot.nodes)
    }
    fn can_start(c: &CoreConfig, nodes: &[ProxyNode]) -> bool {
        let has_enabled_sub = c.subscriptions.iter().any(|s| s.enabled);
        if c.default_channel.enabled
            && (c.default_channel.mode == Mode::Direct
                || has_enabled_sub
                || !pool(c, nodes, None, false).is_empty())
        {
            return true;
        }
        c.residential_channels.iter().any(|ch| {
            let transit_sub_ok = match &ch.transit {
                Transit::Direct => true,
                Transit::FollowDefault => has_enabled_sub,
                Transit::SelectedSubscriptions {
                    subscription_ids, ..
                } => c
                    .subscriptions
                    .iter()
                    .any(|s| s.enabled && subscription_ids.contains(&s.id)),
            };
            ch.enabled
                && c.exits
                    .iter()
                    .any(|e| e.id == ch.exit_id && !e.server.is_empty() && e.port > 0)
                && (transit_sub_ok || !pool(c, nodes, Some(&ch.transit), true).is_empty())
        })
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
    /// Projects human-readable node labels, selection metadata, and rule info for UI hosts.
    pub fn display_status(&self) -> serde_json::Value {
        let t = now();
        let mut view = serde_json::json!(self.status);
        let nodes = &self.active.nodes;
        let label = |ch: &mut serde_json::Value, include_protocol: bool| {
            if let Some(id) = ch["current_node"].as_str()
                && let Some(node) = nodes.iter().find(|n| n.id == id)
            {
                ch["current_node"] = serde_json::json!(node.name);
                ch["region_name"] = serde_json::json!(node.region_name);
                if include_protocol {
                    ch["protocol"] = serde_json::json!(node.protocol);
                }
            }
        };
        label(&mut view["default_channel"], true);
        if let Some(rows) = view["residential_channels"].as_array_mut() {
            for row in rows {
                label(row, false);
            }
        }
        if let Some(ms) = self.status.default_channel.latency_ms {
            view["default_channel"]["tier"] =
                serde_json::json!(tier(ms, &self.active.config.policy));
        }
        view["default_channel"]["dwell_remaining_secs"] =
            serde_json::json!(self.selector.dwell_remaining(t, &self.active.config.policy));
        view["default_channel"]["degrade_streak"] = serde_json::json!(self.selector.streak());
        view["default_channel"]["pinned_node_id"] = serde_json::json!(self.selector.pinned);
        view["default_channel"]["cooldown_count"] =
            serde_json::json!(self.selector.cooldown_count(t));
        view["sample_revision"] = self.sample_revision.into();
        view["rules_updated_at"] = serde_json::json!(self.rules_updated_at);
        view["rules_sets"] = serde_json::json!(crate::rules::SETS);
        view
    }
    pub fn subscribe(&self) -> watch::Receiver<CoreStatus> {
        self.events.subscribe()
    }
    pub fn engine_mut(&mut self) -> &mut E {
        &mut self.engine
    }
    fn compute_vpn_status(&self) -> VpnStatus {
        let target = self.mobile_target.clone();
        if !self.started {
            return VpnStatus {
                target,
                phase: VpnPhase::Disconnected,
                locked_reason: None,
            };
        }
        match &self.mobile_target {
            Some(VpnExit::Default) => {
                let ch = &self.status.default_channel;
                let (phase, locked_reason) = if ch.locked && ch.locked_reason.is_some() {
                    (VpnPhase::Blocked, ch.locked_reason.clone())
                } else if ch.locked {
                    (VpnPhase::Verifying, None)
                } else {
                    (VpnPhase::Connected, None)
                };
                VpnStatus {
                    target,
                    phase,
                    locked_reason,
                }
            }
            Some(VpnExit::Residential(id)) => {
                if let Some(ch) = self.status.residential_channels.iter().find(|c| &c.id == id) {
                    let (phase, locked_reason) = if ch.locked && ch.locked_reason.is_some() {
                        (VpnPhase::Blocked, ch.locked_reason.clone())
                    } else if ch.locked {
                        (VpnPhase::Verifying, None)
                    } else {
                        (VpnPhase::Connected, None)
                    };
                    VpnStatus {
                        target,
                        phase,
                        locked_reason,
                    }
                } else {
                    VpnStatus {
                        target,
                        phase: VpnPhase::Blocked,
                        locked_reason: Some(DiagnosticLayer::Engine),
                    }
                }
            }
            None => VpnStatus {
                target: None,
                phase: VpnPhase::Disconnected,
                locked_reason: None,
            },
        }
    }
    fn sync_status_meta(&mut self) {
        self.status.system_proxy = SystemProxyStatus {
            active: self.guard.port().is_some(),
            port: self.guard.port(),
        };
        if self.compiler.topology == Topology::SingleInstance {
            self.status.vpn = Some(self.compute_vpn_status());
        } else {
            self.status.vpn = None;
        }
    }
    fn notify(&mut self, issues: Vec<DiagnosticLayer>) {
        self.notify_status(issues, true);
    }
    fn notify_status(&mut self, issues: Vec<DiagnosticLayer>, force: bool) {
        let diagnostic = healer::diagnose(issues);
        if diagnostic != self.status.diagnostic
            && let Some(issue) = &diagnostic
        {
            let _ = self.diagnostics.log("warn", &issue.action);
        }
        self.status.diagnostic = diagnostic;
        self.status.state = if !self.started
            || (self.compiler.topology == Topology::MultiProcess && self.units.is_empty())
        {
            RunState::Stopped
        } else if self.status.diagnostic.is_some() {
            RunState::Degraded
        } else {
            RunState::Running
        };
        self.sync_status_meta();
        // Dwell and cooldown live outside CoreStatus. Emit their final transition
        // to zero, but don't wake the UI for subsequent unchanged scheduler ticks.
        let t = now();
        let timers = (
            self.selector.dwell_remaining(t, &self.active.config.policy),
            self.selector.cooldown_count(t),
        );
        if force || timers != self.last_timers || *self.events.borrow() != self.status {
            self.last_timers = timers;
            self.events.send_replace(self.status.clone());
        }
    }
    pub async fn connect_vpn(&mut self, target: VpnExit) -> Result<()> {
        ensure!(
            self.compiler.topology == Topology::SingleInstance,
            "ConnectVpn requires single-instance topology"
        );
        let eff = effective_config_for(Topology::SingleInstance, &self.active.config, Some(&target));
        ensure!(
            Self::can_start(&eff, &self.active.nodes),
            "Cannot start selected VPN exit with current config"
        );
        let units = self
            .compiler
            .compile(&eff, &self.active.nodes, &self.active.samples)?;
        for u in &units {
            self.engine.validate(u)?;
        }
        let switching = self.started && self.mobile_target.as_ref() != Some(&target);
        let label = match &target {
            VpnExit::Default => "Default".to_string(),
            VpnExit::Residential(id) => self
                .active
                .config
                .residential_channels
                .iter()
                .find(|c| &c.id == id)
                .map(|c| format!("Residential ({})", c.name))
                .unwrap_or_else(|| format!("Residential ({id})")),
        };
        self.mobile_target = Some(target.clone());
        self.store.save(
            MOBILE,
            &MobileState {
                target: Some(target),
            },
        )?;
        self.generation = self.generation.wrapping_add(1);
        self.checks.clear();
        self.next_sample = 0;
        self.force = true;
        if switching {
            self.status.vpn = Some(VpnStatus {
                target: self.mobile_target.clone(),
                phase: VpnPhase::Switching,
                locked_reason: None,
            });
            self.events.send_replace(self.status.clone());
        }
        if let Err(e) = self.publish_compiled(self.active.clone(), units).await {
            if switching {
                // Fail closed: never silently revert to a different exit after locking into a switch.
                let _ = self.stop();
            }
            return Err(e);
        }
        let _ = self
            .diagnostics
            .log("info", &format!("Connected VPN exit: {label}"));
        Ok(())
    }
    /// Discard measurements from the old network, including in default VPN mode.
    pub async fn on_network_change(&mut self) {
        if !self.started || self.compiler.topology != Topology::SingleInstance {
            return;
        }
        self.generation = self.generation.wrapping_add(1);
        self.force = true;
        self.next_sample = 0;
        let Some(VpnExit::Residential(id)) = self.mobile_target.clone() else {
            return;
        };
        self.checks.clear();
        if let Some(u) = self.units.iter().find(|u| u.id == "default") {
            let _ = Controller::from(u)
                .select(&crate::rules::data(&id), "REJECT")
                .await;
        }
        if let Some(ch) = self.status.residential_channels.iter_mut().find(|c| c.id == id) {
            ch.locked = true;
            ch.locked_reason = None;
        }
        self.notify(vec![]);
    }
    pub async fn start(&mut self) -> Result<()> {
        if self.started {
            return Ok(());
        }
        let last = self.active.clone();
        match self.apply_config(last.config.clone()).await {
            Ok(Some(units)) => self.publish_compiled(self.active.clone(), units).await?,
            Ok(None) if !self.started => self.publish(self.active.clone()).await?,
            Ok(None) => {}
            Err(e) => {
                if last.nodes.is_empty() {
                    return Err(e);
                }
                self.publish(last).await?;
            }
        }
        let _ = self.diagnostics.log(
            "info",
            &format!("Engine started ({} unit(s))", self.units.len()),
        );
        Ok(())
    }
    fn save_selector(&mut self) -> Result<()> {
        // Atomic writes sync both the file and its directory. Only skip a write
        // after a successful save, and include cooldowns, dwell and streak in equality.
        if self.saved_selector.as_ref() != Some(&self.selector) {
            self.saved_selector = None;
            self.store.save(SELECTED, &self.selector)?;
            self.saved_selector = Some(self.selector.clone());
        }
        Ok(())
    }
    pub async fn apply(&mut self, config: CoreConfig) -> Result<()> {
        self.apply_config(config).await.map(drop)
    }
    // A stopped core validates without launching. During start we can publish
    // these exact units immediately instead of compiling the same snapshot twice.
    async fn apply_config(&mut self, mut config: CoreConfig) -> Result<Option<Vec<ChannelUnit>>> {
        self.generation = self.generation.wrapping_add(1);
        let mut cache: Cache = self.store.load(CACHE)?;
        let mut nodes = vec![];
        let mut ids = BTreeSet::new();
        for s in &mut config.subscriptions {
            ensure!(
                !s.id.is_empty() && ids.insert(s.id.clone()),
                "duplicate subscription"
            );
            let expected_hash = format!("{:x}", sha2::Sha256::digest(s.url.as_bytes()));
            s.node_count = 0;
            s.userinfo = None;
            if let Some(entry) = cache
                .remove(&s.id)
                .filter(|entry| entry.url_hash.as_deref().is_none_or(|h| h == expected_hash))
            {
                s.node_count = entry.nodes.len();
                s.last_refresh = Some(entry.refreshed);
                s.userinfo = entry.userinfo;
                nodes.extend(entry.nodes);
            }
        }
        let samples = nodes
            .iter()
            .filter_map(|n| self.active.samples.get(&n.id).map(|&ms| (n.id.clone(), ms)))
            .collect();
        let next = Snapshot {
            config,
            nodes,
            samples,
        };
        let sub_changed = next.config.default_channel.active_subscription_id
            != self.active.config.default_channel.active_subscription_id;
        let regions_changed = next.config.default_channel.selected_regions
            != self.active.config.default_channel.selected_regions;
        let empty_policy_changed = next.config.default_channel.empty_region_policy
            != self.active.config.default_channel.empty_region_policy;
        let fallback_changed = next.config.default_channel.auto_fallback_subscriptions
            != self.active.config.default_channel.auto_fallback_subscriptions;
        let policy_changed = next.config.policy != self.active.config.policy;
        let nodes_changed = next.nodes != self.active.nodes;
        let pools_changed = next.config.default_channel.enabled
            != self.active.config.default_channel.enabled
            || next.config.subscriptions != self.active.config.subscriptions
            || next.config.residential_channels != self.active.config.residential_channels;
        let clear_pin = !sub_changed
            && self.selector.pinned.as_ref().is_some_and(|pinned| {
                (regions_changed || !next.nodes.iter().any(|n| &n.id == pinned))
                    && !pool(&next.config, &next.nodes, None, true)
                        .iter()
                        .any(|n| &n.id == pinned)
            });
        if !self.started && self.units.is_empty() {
            let eff = self.effective_config(&next.config);
            let d = &eff.default_channel;
            if d.enabled && d.take_system_proxy {
                ensure!(
                    local_host(&d.listen_host) == "127.0.0.1" && d.auth.is_none(),
                    "system proxy needs unauthenticated loopback"
                );
            }
            let units = self.compiler.compile(&eff, &next.nodes, &next.samples)?;
            if self.compiler.topology == Topology::SingleInstance
                && let Some(VpnExit::Residential(id)) = &self.mobile_target
                && !next.config.residential_channels.iter().any(|c| &c.id == id)
            {
                self.mobile_target = None;
                self.store.save(MOBILE, &MobileState { target: None })?;
            }
            if sub_changed {
                self.selector = Selector::default();
                self.save_selector()?;
            } else if clear_pin {
                self.selector.pinned = None;
                self.save_selector()?;
            }
            self.store.save(CONFIG, &next.config)?;
            self.store.save(LKG, &next)?;
            self.configs.send_replace(next.config.clone());
            self.active = next;
            self.notify(vec![]);
            return Ok(Some(units));
        }
        if self.compiler.topology == Topology::SingleInstance
            && let Some(VpnExit::Residential(id)) = &self.mobile_target
            && !next.config.residential_channels.iter().any(|c| &c.id == id)
        {
            self.mobile_target = None;
            self.store.save(MOBILE, &MobileState { target: None })?;
            self.stop()?;
            self.store.save(CONFIG, &next.config)?;
            self.store.save(LKG, &next)?;
            self.configs.send_replace(next.config.clone());
            self.active = next;
            self.notify(vec![]);
            return Ok(None);
        }
        let old_selector = self.selector.clone();
        if sub_changed {
            self.selector = Selector::default();
        } else if clear_pin {
            self.selector.pinned = None;
        }
        if let Err(e) = self.publish(next).await {
            self.selector = old_selector;
            return Err(e);
        }
        if sub_changed || clear_pin {
            self.save_selector()?;
        }
        let selection_changed = sub_changed
            || regions_changed
            || empty_policy_changed
            || fallback_changed
            || policy_changed
            || nodes_changed
            || clear_pin;
        let mut need_sample =
            nodes_changed || sub_changed || fallback_changed || policy_changed || pools_changed;
        let eff_active = self.effective_config(&self.active.config);
        if self.started
            && eff_active.default_channel.enabled
            && eff_active.default_channel.mode != Mode::Direct
            && (selection_changed || self.status.default_channel.locked)
        {
            need_sample |= self.reselect_default(now()).await;
        }
        if need_sample {
            self.next_sample = 0;
        }
        Ok(None)
    }
    /// Immediately switch the default group using cached samples when regions or policies change.
    /// Returns true when the allowed pool has candidates that still need a fresh delay sample.
    async fn reselect_default(&mut self, now: u64) -> bool {
        let Some(u) = self.units.iter().find(|u| u.id == "default") else {
            return false;
        };
        let eff = self.effective_config(&self.active.config);
        let c = &eff;
        let d = &c.default_channel;
        if !d.enabled || d.mode == Mode::Direct {
            return false;
        }
        let ctrl = Controller::from(u);
        let eligible = pool(c, &self.active.nodes, None, true);
        let has_candidates = !eligible.is_empty();
        let ranked = self
            .selector
            .rank(eligible, &self.active.samples, &c.policy, now);
        let old_selector = self.selector.clone();
        let old_current = old_selector.current.clone();
        let selected = self
            .selector
            .choose(&ranked, &self.active.samples, &c.policy, now);
        if ctrl
            .select("default", selected.as_deref().unwrap_or("REJECT"))
            .await
            .is_err()
        {
            self.selector = old_selector;
            self.status.default_channel = ChannelStatus {
                id: "default".into(),
                running: true,
                locked: true,
                locked_reason: Some(DiagnosticLayer::Engine),
                ..Default::default()
            };
            self.notify(vec![DiagnosticLayer::Engine]);
            return true;
        }
        if let Some(old_id) = &old_current
            && selected.is_none()
        {
            close_chains(&ctrl, old_id).await;
        }
        if self.selector.current != old_current {
            let _ = self.save_selector();
        }
        let (locked, locked_reason, latency_ms, need_sample) = match selected.as_ref() {
            Some(id) => (false, None, self.active.samples.get(id).copied(), false),
            None => {
                let reason = if !has_candidates {
                    Some(if self.active.nodes.is_empty() {
                        DiagnosticLayer::Subscription
                    } else {
                        DiagnosticLayer::Transit
                    })
                } else {
                    None
                };
                (true, reason, None, has_candidates)
            }
        };
        self.status.default_channel = ChannelStatus {
            id: "default".into(),
            running: true,
            locked,
            locked_reason: locked_reason.clone(),
            latency_ms,
            current_node: selected,
            ..Default::default()
        };
        if let Some(reason) = locked_reason {
            self.notify(vec![reason]);
        } else {
            self.events.send_replace(self.status.clone());
        }
        need_sample
    }
    async fn publish(&mut self, next: Snapshot) -> Result<()> {
        let eff = self.effective_config(&next.config);
        let units = self.compiler.compile(&eff, &next.nodes, &next.samples)?;
        self.publish_compiled(next, units).await
    }
    async fn publish_compiled(
        &mut self,
        next: Snapshot,
        mut units: Vec<ChannelUnit>,
    ) -> Result<()> {
        let eff = self.effective_config(&next.config);
        let c = &next.config;
        let d = &eff.default_channel;
        if d.enabled && d.take_system_proxy {
            ensure!(
                local_host(&d.listen_host) == "127.0.0.1" && d.auth.is_none(),
                "system proxy needs unauthenticated loopback"
            );
        }
        if self.compiler.topology == Topology::MultiProcess {
            self.preserve_residential_units(&next, &mut units, now());
        }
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
                ch.locked_reason = Some(DiagnosticLayer::Engine);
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
        let t = now();
        let region_pool: Vec<&ProxyNode> = if !d.enabled && self.compiler.topology == Topology::SingleInstance {
            eff.residential_channels
                .iter()
                .find(|ch| ch.enabled)
                .map(|ch| pool(&eff, &next.nodes, Some(&ch.transit), true))
                .unwrap_or_default()
        } else {
            pool(&eff, &next.nodes, None, false)
        };
        self.status.available_regions = region::counts_with_samples(
            region_pool
                .into_iter()
                .filter(|n| self.selector.ready(&n.id, t)),
            &next.samples,
        );
        if !d.enabled {
            self.status.default_channel = ChannelStatus::default();
        }
        if self.active.config.default_channel.rule_update_interval_secs
            != d.rule_update_interval_secs
            || self.next_rules == 0
        {
            self.next_rules = now().saturating_add(d.rule_update_interval_secs);
            self.rule_retries = 0;
        }
        if *self.configs.borrow() != next.config {
            self.refresh_retries.retain(|id, _| {
                c.subscriptions
                    .iter()
                    .any(|s| &s.id == id && self.active.config.subscriptions.contains(s))
            });
            self.configs.send_replace(next.config.clone());
        }
        for old in &self.units {
            if !units.iter().any(|u| u.endpoint == old.endpoint) {
                remove_socket(&old.endpoint);
            }
        }
        let old_mode = self.active.config.default_channel.mode.clone();
        let next_mode = next.config.default_channel.mode.clone();
        let old_fallback = self.active.config.default_channel.fallback_policy;
        let next_fallback = next.config.default_channel.fallback_policy;
        let has_units = !units.is_empty();
        self.active = next;
        self.units = units;
        self.started = self.compiler.topology != Topology::SingleInstance || has_units;
        if old_mode != next_mode {
            let _ = self.diagnostics.log(
                "info",
                &format!("Default mode changed: {old_mode:?} -> {next_mode:?}"),
            );
        }
        if old_fallback != next_fallback {
            let _ = self.diagnostics.log(
                "info",
                &format!("Default fallback changed: {old_fallback:?} -> {next_fallback:?}"),
            );
        }
        if !has_units {
            self.checks.clear();
            self.status.default_channel = ChannelStatus::default();
            self.status.residential_channels.clear();
            self.status.healthy_by_subscription.clear();
        }
        self.notify(vec![]);
        Ok(())
    }
    pub fn stop(&mut self) -> Result<()> {
        let was_started = self.started || !self.units.is_empty();
        self.generation = self.generation.wrapping_add(1);
        let mut result = self.guard.restore();
        if let Err(ref e) = result {
            let _ = self
                .diagnostics
                .log("error", &format!("system proxy restore failed: {e}"));
        }
        self.units.retain(|u| match self.engine.stop(&u.id) {
            Ok(()) => {
                remove_socket(&u.endpoint);
                false
            }
            Err(e) => {
                let _ = self
                    .diagnostics
                    .log("error", &format!("engine stop failed ({}): {e}", u.id));
                if result.is_ok() {
                    result = Err(e);
                }
                true
            }
        });
        self.checks.clear();
        self.next_sample = 0;
        self.started = false;
        self.status.default_channel = ChannelStatus::default();
        self.status.residential_channels.clear();
        self.status.healthy_by_subscription.clear();
        if was_started {
            let _ = self.diagnostics.log("info", "Engine stopped");
        }
        self.notify(vec![]);
        result
    }
    fn local_default_proxy(&self) -> Result<Option<String>> {
        let eff = self.effective_config(&self.active.config);
        let d = &eff.default_channel;
        if !self.started || !d.enabled || !self.units.iter().any(|u| u.id == "default") {
            return Ok(None);
        }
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
        Ok(Some(url.to_string()))
    }
    fn local_residential_proxy(&self, id: &str) -> Result<Option<String>> {
        let eff = self.effective_config(&self.active.config);
        let Some(ch) = eff.residential_channels.iter().find(|c| c.id == id && c.enabled) else {
            return Ok(None);
        };
        if !self.started || self.units.is_empty() {
            return Ok(None);
        }
        let mut url = url::Url::parse(&format!(
            "http://{}",
            std::net::SocketAddr::new(local_host(&ch.listen_host).parse()?, ch.port)
        ))?;
        if let Some(a) = &ch.auth {
            url.set_username(&a.username)
                .map_err(|_| anyhow::anyhow!("username"))?;
            url.set_password(Some(&a.password))
                .map_err(|_| anyhow::anyhow!("password"))?;
        }
        Ok(Some(url.to_string()))
    }
    fn healthy_proxy(&self) -> Result<Option<String>> {
        if self.status.default_channel.locked {
            return Ok(None);
        }
        self.local_default_proxy()
    }
    fn refresh_proxy_first(&self, proxy: Option<&str>) -> bool {
        proxy.is_some() && self.active.config.policy.refresh_route == RefreshRoute::ProxyFirst
    }
    pub async fn refresh(&mut self, id: &str) -> Result<()> {
        let c = &self.active.config;
        let source = c
            .subscriptions
            .iter()
            .find(|s| s.id == id)
            .context("unknown subscription")?;
        let proxy = self.healthy_proxy()?;
        let proxy_first = self.refresh_proxy_first(proxy.as_deref());
        let entry = match subscription::download(source, proxy.as_deref(), proxy_first).await {
            Ok(entry) => entry,
            Err(e) => {
                let mut issues = vec![DiagnosticLayer::Subscription];
                issues.extend(network_issues().await);
                self.notify(issues);
                return Err(e);
            }
        };
        let sub_name = self
            .active
            .config
            .subscriptions
            .iter()
            .find(|s| s.id == id)
            .map(|s| s.name.clone())
            .unwrap_or_else(|| id.to_owned());
        let node_count = entry.nodes.len();
        self.install_subscription(id, entry).await?;
        self.refresh_retries.remove(id);
        let _ = self.diagnostics.log(
            "info",
            &format!("Refreshed subscription {sub_name}: {node_count} nodes"),
        );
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
    fn sample_band(&self, now: u64, force: bool) -> Option<SampleBand> {
        if force || self.next_sample == 0 {
            Some(SampleBand::Full)
        } else if now < self.next_sample {
            None
        } else if now >= self.next_full {
            Some(SampleBand::Full)
        } else if now >= self.next_candidates {
            Some(SampleBand::Candidates)
        } else {
            Some(SampleBand::Current)
        }
    }

    fn advance_sampling(&mut self, now: u64, band: SampleBand) {
        if band == SampleBand::Recovery {
            return;
        }
        let base = self.active.config.policy.sample_interval_secs.max(10);
        if band == SampleBand::Full {
            self.next_full = now.saturating_add(base.saturating_mul(5));
        }
        if band != SampleBand::Current {
            self.next_candidates = now.saturating_add(base);
        }
        self.next_sample = now
            .saturating_add((base / 2).max(10))
            .min(self.next_candidates)
            .min(self.next_full);
    }

    fn sample_names(&self, now: u64, band: SampleBand, force: bool) -> Vec<String> {
        let eff = self.effective_config(&self.active.config);
        let nodes = &self.active.nodes;
        let mut current = BTreeSet::new();
        if eff.default_channel.enabled {
            current.extend(self.selector.current.iter());
            current.extend(self.selector.pinned.iter());
        }
        current.extend(
            self.status
                .residential_channels
                .iter()
                .filter_map(|s| s.current_node.as_ref()),
        );
        let mut preferred = current.clone();
        if band == SampleBand::Candidates {
            preferred.extend(
                self.units
                    .iter()
                    .flat_map(|u| &u.probes)
                    .flat_map(|p| p.chains.values().flatten()),
            );
        }
        // A shared transit only needs the largest K requested by its channels.
        let mut pools = BTreeMap::new();
        if eff.default_channel.enabled {
            pools.insert(None, 5);
        }
        for ch in eff.residential_channels.iter().filter(|ch| ch.enabled) {
            let k = pools.entry(Some(&ch.transit)).or_default();
            *k = (*k).max(ch.top_k_candidates);
        }
        let mut ids = BTreeSet::new();
        for (transit, k) in pools {
            // Full rounds also populate the region picker outside the active region.
            let candidates = pool(
                &eff,
                nodes,
                transit,
                transit.is_some() || band != SampleBand::Full,
            );
            for n in &candidates {
                if (force || self.selector.ready(&n.id, now))
                    && (band == SampleBand::Full
                        || preferred.contains(&n.id)
                        || (band == SampleBand::Candidates
                            && !self.active.samples.contains_key(&n.id)))
                {
                    ids.insert(&n.id);
                }
            }
            if band == SampleBand::Candidates {
                ids.extend(
                    self.selector
                        .rank_top(candidates, &self.active.samples, &eff.policy, now, k)
                        .into_iter()
                        .map(|n| &n.id),
                );
            }
        }
        let mut names = Vec::with_capacity(ids.len());
        for id in current {
            if ids.remove(id) {
                names.push(id.clone());
            }
        }
        names.extend(ids.into_iter().cloned());
        names
    }

    // A shared outage can put an entire pool into cooldown. Probe a rotating
    // subset without lifting the breaker: only a fresh success in choose() can.
    fn sample_plan(&mut self, now: u64, force: bool) -> Option<(SampleBand, Vec<String>)> {
        const BATCH: usize = 5;
        let band = self.sample_band(now, force);
        let mut names = band.map_or_else(Vec::new, |b| self.sample_names(now, b, force));
        if !force && now < self.next_recovery {
            return band.map(|b| (b, names));
        }
        self.next_recovery = now.saturating_add(10);
        if force {
            return Some((SampleBand::Full, names));
        }
        let mut extra = self.recovery_candidates(now, BATCH);
        if !extra.is_empty() {
            for id in &names {
                extra.remove(id);
            }
            names.extend(extra.into_iter().cloned());
            self.recovery_offset = self.recovery_offset.wrapping_add(BATCH);
        }
        match band {
            Some(b) => Some((b, names)),
            None if !names.is_empty() => Some((SampleBand::Recovery, names)),
            None => None,
        }
    }

    fn recovery_candidates(&self, now: u64, batch: usize) -> BTreeSet<&String> {
        let mut pools = BTreeSet::new();
        let c = &self.active.config;
        if self.default_enabled()
            && c.default_channel.mode != Mode::Direct
            && self.status.default_channel.locked
        {
            pools.insert(None);
        }
        // An empty probe group cannot heal via the independent exit checks.
        for probe in self.units.iter().flat_map(|u| &u.probes) {
            if probe.chains.is_empty()
                && let Some(ch) = c.residential_channels.iter().find(|ch| ch.id == probe.id)
            {
                pools.insert(Some(&ch.transit));
            }
        }
        let mut extra = BTreeSet::new();
        for transit in pools {
            let mut candidates = pool(c, &self.active.nodes, transit, true);
            candidates.retain(|n| {
                !self.selector.ready(&n.id, now) || !self.active.samples.contains_key(&n.id)
            });
            if candidates.is_empty() {
                continue;
            }
            let start = self.recovery_offset % candidates.len();
            candidates.rotate_left(start);
            extra.extend(candidates.into_iter().take(batch).map(|n| &n.id));
        }
        extra
    }

    // If the current node fails or slips a tier, verify alternatives in this
    // same round. Never promote a node on the strength of a five-minute-old delay.
    fn backups(&self, now: u64, band: SampleBand, fresh: &Samples) -> Vec<String> {
        if !self.default_enabled() {
            return vec![];
        }
        let c = &self.active.config;
        let current = self.selector.current.as_ref();
        let measured = current
            .and_then(|id| fresh.get(id))
            .map(|&ms| tier(ms, &c.policy));
        if measured == Some(0)
            || (measured.is_some()
                && (band == SampleBand::Candidates || self.selector.pinned.as_ref() == current))
        {
            return vec![];
        }
        let eligible = pool(c, &self.active.nodes, None, true);
        if band == SampleBand::Current {
            let top = self
                .selector
                .rank_top(eligible, &self.active.samples, &c.policy, now, 5);
            if measured.is_some_and(|level| {
                !top.iter().any(|n| {
                    Some(&n.id) != current && tier(self.active.samples[&n.id], &c.policy) < level
                })
            }) {
                return vec![];
            }
            top.into_iter().map(|n| n.id.clone()).collect()
        } else if eligible.iter().any(|n| fresh.contains_key(&n.id)) {
            vec![]
        } else {
            eligible
                .into_iter()
                .filter(|n| self.selector.ready(&n.id, now))
                .map(|n| n.id.clone())
                .collect()
        }
    }

    async fn choose(
        &mut self,
        ctrl: &Controller,
        now: u64,
        names: Vec<String>,
        mut samples: Samples,
        band: SampleBand,
    ) -> Result<()> {
        let c = &self.active.config;
        let nodes = &self.active.nodes;
        for id in &names {
            self.selector
                .record(id, samples.contains_key(id), now, &c.policy);
        }
        // A residential-only recovery batch has no sample for a healthy default.
        if self.default_enabled()
            && (band != SampleBand::Recovery || self.status.default_channel.locked)
        {
            let ranked = self
                .selector
                .rank(pool(c, nodes, None, true), &samples, &c.policy, now);
            let previous = self.selector.current.clone();
            let selected = self.selector.choose(&ranked, &samples, &c.policy, now);
            ctrl.select("default", selected.as_deref().unwrap_or("REJECT"))
                .await?;
            if let Some(old) = previous
                && !samples.contains_key(&old)
            {
                close_chains(ctrl, &old).await;
            }
            let locked = selected.is_none() && c.default_channel.mode != Mode::Direct;
            self.status.default_channel = ChannelStatus {
                id: "default".into(),
                running: true,
                locked,
                locked_reason: locked.then_some(if nodes.is_empty() {
                    DiagnosticLayer::Subscription
                } else {
                    DiagnosticLayer::Transit
                }),
                latency_ms: selected.as_ref().map(|id| samples[id]),
                current_node: selected,
                ..Default::default()
            };
        }
        self.save_selector()?;
        // The selection above uses only fresh measurements. For the node list
        // and residential compiler, retain untested nodes, never failed ones.
        if band != SampleBand::Full {
            let attempted: BTreeSet<_> = names.iter().collect();
            samples.extend(
                self.active
                    .samples
                    .iter()
                    .filter(|(id, _)| !attempted.contains(id))
                    .map(|(id, &ms)| (id.clone(), ms)),
            );
        }
        if self.active.samples != samples {
            // Only residential hop membership depends on samples. Avoid building the
            // entire YAML tree on ordinary latency jitter, including default-only runs.
            let can_rotate = self
                .units
                .iter()
                .flat_map(|u| &u.probes)
                .any(|p| self.can_rotate_hops(p, &samples, now));
            if can_rotate
                && let units = self.compiler.compile(
                    &self.effective_config(&self.active.config),
                    &self.active.nodes,
                    &samples,
                )?
                && self.needs_resample(&units, &samples, now)
            {
                let next = Snapshot {
                    config: self.active.config.clone(),
                    nodes: self.active.nodes.clone(),
                    samples,
                };
                self.publish_compiled(next, units).await?;
            } else {
                self.active.samples = samples;
            }
            self.sample_revision = self.sample_revision.wrapping_add(1);
        }
        let c = &self.effective_config(&self.active.config);
        let mut healthy_by_sub: BTreeMap<String, usize> = self
            .active
            .config
            .subscriptions
            .iter()
            .filter(|s| s.enabled)
            .map(|s| (s.id.clone(), 0))
            .collect();
        for n in &self.active.nodes {
            if self.active.samples.get(&n.id).is_some_and(|d| *d > 0)
                && let Some(count) = healthy_by_sub.get_mut(&n.subscription_id)
            {
                *count += 1;
            }
        }
        self.status.healthy_by_subscription = healthy_by_sub;
        let region_pool: Vec<&ProxyNode> =
            if !c.default_channel.enabled && self.compiler.topology == Topology::SingleInstance {
                c.residential_channels
                    .iter()
                    .find(|ch| ch.enabled)
                    .map(|ch| pool(c, &self.active.nodes, Some(&ch.transit), true))
                    .unwrap_or_default()
            } else {
                pool(c, &self.active.nodes, None, false)
            };
        self.status.available_regions = region::counts_with_samples(
            region_pool.into_iter().filter(|n| {
                self.active.samples.get(&n.id).is_some_and(|&d| d > 0)
                    && self.selector.ready(&n.id, now)
            }),
            &self.active.samples,
        );
        Ok(())
    }
    /// Keep running residential units intact across unrelated publishes (rules/mode/sysproxy edits)
    /// when their exit, channel config, transit pool, and hop health did not change.
    fn preserve_residential_units(&self, next: &Snapshot, units: &mut [ChannelUnit], now: u64) {
        let old_cfg = &self.active.config;
        let next_cfg = &next.config;
        for unit in units.iter_mut() {
            if unit.id == "default" {
                continue;
            }
            let Some(old_unit) = self.units.iter().find(|u| u.id == unit.id) else {
                continue;
            };
            if old_unit == unit {
                continue;
            }
            let (Some(old_ch), Some(next_ch)) = (
                old_cfg
                    .residential_channels
                    .iter()
                    .find(|c| c.id == unit.id),
                next_cfg
                    .residential_channels
                    .iter()
                    .find(|c| c.id == unit.id),
            ) else {
                continue;
            };
            if old_ch != next_ch {
                continue;
            }
            let old_exit = old_cfg.exits.iter().find(|e| e.id == old_ch.exit_id);
            let next_exit = next_cfg.exits.iter().find(|e| e.id == next_ch.exit_id);
            if old_exit != next_exit {
                continue;
            }
            if pool(old_cfg, &self.active.nodes, Some(&old_ch.transit), true)
                != pool(next_cfg, &next.nodes, Some(&next_ch.transit), true)
            {
                continue;
            }
            let old_probes: BTreeMap<&str, &Probe> =
                old_unit.probes.iter().map(|p| (p.id.as_str(), p)).collect();
            if !self.probes_need_resample(&old_probes, unit.probes.iter(), &next.samples, now) {
                *unit = old_unit.clone();
            }
        }
    }
    /// Avoid restarting healthy or in-flight probing residential units on latency jitter.
    /// Only rebuild from fresh samples on cold start or after a locked probe has no viable hops left.
    fn needs_resample(&self, next_units: &[ChannelUnit], samples: &Samples, now: u64) -> bool {
        let current: BTreeMap<&str, &Probe> = self
            .units
            .iter()
            .flat_map(|u| &u.probes)
            .map(|p| (p.id.as_str(), p))
            .collect();
        let next_probes = next_units.iter().flat_map(|u| &u.probes);
        self.probes_need_resample(&current, next_probes, samples, now)
    }
    fn probes_need_resample<'a>(
        &self,
        current: &BTreeMap<&str, &Probe>,
        next_probes: impl Iterator<Item = &'a Probe>,
        samples: &Samples,
        now: u64,
    ) -> bool {
        for next in next_probes {
            let Some(old) = current.get(next.id.as_str()) else {
                return true;
            };
            let old_hops: BTreeSet<&str> =
                old.chains.values().filter_map(Option::as_deref).collect();
            let next_hops: BTreeSet<&str> =
                next.chains.values().filter_map(Option::as_deref).collect();
            if old_hops != next_hops && self.can_rotate_hops(old, samples, now) {
                return true;
            }
        }
        false
    }
    fn can_rotate_hops(&self, probe: &Probe, samples: &Samples, now: u64) -> bool {
        if probe.chains.is_empty() {
            return !samples.is_empty();
        }
        // A direct exit has no sampled hop. Healthy channels keep their current set.
        if probe.chains.values().all(Option::is_none)
            || self
                .status
                .residential_channels
                .iter()
                .any(|s| s.id == probe.id && !s.locked)
        {
            return false;
        }
        let checked_failed = self
            .checks
            .get(&probe.id)
            .is_some_and(|(due, selected, _)| *due > 0 && selected.is_none());
        checked_failed
            || !probe.chains.values().flatten().any(|id| {
                self.selector.ready(id, now)
                    && samples.get(id).is_some_and(|&d| d > 0)
                    && self.active.nodes.iter().any(|n| n.id == *id)
            })
    }
    async fn supervise(&mut self, now: u64) -> Result<(Vec<DiagnosticLayer>, BTreeSet<String>)> {
        let mut issues = vec![];
        let mut dead = BTreeSet::new();
        for u in &self.units {
            if !self.engine.is_alive(&u.id) {
                let b = self.backoff.entry(u.id.clone()).or_default();
                if now >= b.next {
                    b.fail(now);
                    match self.engine.start(u) {
                        Ok(()) => match healer::confirm(&mut self.engine, u, Duration::from_secs(3)).await {
                            Ok(()) => {
                                self.next_sample = 0;
                                for p in &u.probes {
                                    self.checks.remove(&p.id);
                                }
                                continue;
                            }
                            Err(e) => {
                                let _ = self
                                    .diagnostics
                                    .log("warn", &format!("restart confirm failed ({}): {e}", u.id));
                            }
                        },
                        Err(e) => {
                            let _ = self
                                .diagnostics
                                .log("warn", &format!("restart failed ({}): {e}", u.id));
                        }
                    }
                    self.engine.stop(&u.id)?;
                }
                dead.insert(u.id.clone());
                issues.push(DiagnosticLayer::Engine);
                for s in &mut self.status.residential_channels {
                    if u.probes.iter().any(|p| p.id == s.id) {
                        s.running = false;
                        s.locked = true;
                        s.locked_reason = Some(DiagnosticLayer::Engine);
                    }
                }
                if u.id == "default" {
                    self.status.default_channel.running = false;
                    self.status.default_channel.locked = true;
                    self.status.default_channel.locked_reason = Some(DiagnosticLayer::Engine);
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
    async fn sample_round(
        core: &Mutex<impl std::borrow::BorrowMut<Self> + Send>,
        generation: u64,
        ctrl: &Controller,
        band: SampleBand,
        mut attempted: Vec<String>,
    ) -> Option<(Vec<String>, Samples)> {
        let mut fresh = prober::sample(ctrl, attempted.clone()).await;
        for stage in [SampleBand::Current, SampleBand::Candidates] {
            if stage < band {
                continue;
            }
            let mut extra = {
                let mut guard = core.lock().await;
                let this = guard.borrow_mut();
                if generation != this.generation {
                    return None;
                }
                this.backups(now(), stage, &fresh)
            };
            if !extra.is_empty() {
                let seen: BTreeSet<_> = attempted.iter().collect();
                extra.retain(|id| !seen.contains(id));
                attempted.extend(extra.iter().cloned());
                fresh.extend(prober::sample(ctrl, extra).await);
            }
        }
        Some((attempted, fresh))
    }

    async fn cycle(
        core: &Mutex<impl std::borrow::BorrowMut<Self> + Send>,
        force: bool,
    ) -> Result<()> {
        let started = now();
        let (generation, mut force, mut issues, dead, plan) = {
            let mut guard = core.lock().await;
            let this = guard.borrow_mut();
            if !this.started {
                return Ok(());
            }
            let force = std::mem::take(&mut this.force) || force;
            let (issues, dead) = this.supervise(started).await?;
            let plan = if !dead.contains("default")
                && let Some((band, batch)) = this.sample_plan(started, force)
            {
                this.units
                    .iter()
                    .find(|u| u.id == "default")
                    .map(|u| (Controller::from(u), band, batch))
            } else {
                None
            };
            (this.generation, force, issues, dead, plan)
        };
        let mut sampled = false;
        if let Some((ctrl, band, batch)) = plan {
            let pending = Self::sample_round(core, generation, &ctrl, band, batch);
            tokio::pin!(pending);
            // Keep one owner of the probe groups. A long sweep must not
            // postpone an existing residential channel's exit-IP check.
            let result = loop {
                tokio::select! {
                    result = &mut pending => break result,
                    _ = tokio::time::sleep(Duration::from_secs(1)) => {
                        let mut interim = issues.clone();
                        if !Self::verify_due(core, generation, force, &dead, &mut interim, true).await? {
                            return Ok(());
                        }
                        force = false;
                    }
                }
            };
            let Some((attempted, fresh)) = result else {
                return Ok(());
            };
            let mut guard = core.lock().await;
            let this = guard.borrow_mut();
            if generation != this.generation {
                return Ok(());
            }
            this.advance_sampling(started, band);
            sampled = band == SampleBand::Full || !attempted.is_empty();
            if sampled
                && this
                    .choose(&ctrl, now(), attempted, fresh, band)
                    .await
                    .is_err()
            {
                issues.push(DiagnosticLayer::Engine);
            }
        }
        if !Self::verify_due(core, generation, force, &dead, &mut issues, false).await? {
            return Ok(());
        }
        if !issues.is_empty() {
            issues.extend(network_issues().await);
        }
        let mut guard = core.lock().await;
        let this = guard.borrow_mut();
        if generation != this.generation {
            return Ok(());
        }
        this.notify_status(issues, sampled);
        // One oldest-due source per scheduler cycle. Never let an obsolete
        // download write the shared cache after a stop, edit or manual refresh.
        let Some(source) = this.due_subscription(now()).cloned() else {
            return Ok(());
        };
        let proxy = this.healthy_proxy()?;
        let proxy_first = this.refresh_proxy_first(proxy.as_deref());
        drop(guard);
        let downloaded = subscription::download(&source, proxy.as_deref(), proxy_first).await;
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
    async fn verify_due(
        core: &Mutex<impl std::borrow::BorrowMut<Self> + Send>,
        generation: u64,
        force: bool,
        dead: &BTreeSet<String>,
        issues: &mut Vec<DiagnosticLayer>,
        interim: bool,
    ) -> Result<bool> {
        let now = now();
        let mut probes = vec![];
        {
            let mut guard = core.lock().await;
            let this = guard.borrow_mut();
            if generation != this.generation {
                return Ok(false);
            }
            if this.default_enabled()
                && this.active.config.default_channel.mode != Mode::Direct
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
                for p in &u.probes {
                    if interim && p.chains.is_empty() {
                        continue;
                    }
                    let (due, old, issue) = this.checks.entry(p.id.clone()).or_default();
                    if force || now >= *due {
                        probes.push((u.id.clone(), Controller::from(u), p.clone(), old.clone()));
                    } else {
                        issues.extend(issue.clone());
                    }
                }
            }
        }
        let checked = !probes.is_empty();
        for (id, ctrl, p, old) in probes {
            let result = prober::evaluate(&ctrl, &p, old.as_deref()).await;
            let group = crate::rules::data(&p.id);
            let mut guard = core.lock().await;
            let this = guard.borrow_mut();
            if generation != this.generation {
                return Ok(false);
            }
            let status = this
                .status
                .residential_channels
                .iter_mut()
                .find(|s| s.id == p.id)
                .context("missing channel")?;
            if let Ok((mut s, reason, selected)) = result
                && ctrl
                    .select(&group, selected.as_deref().unwrap_or("REJECT"))
                    .await
                    .is_ok()
            {
                s.locked_reason = s.locked.then_some(reason.clone()).flatten();
                *status = s;
                issues.extend(reason.clone());
                this.checks.insert(
                    p.id.clone(),
                    (now.saturating_add(p.interval), selected, reason),
                );
            } else {
                status.locked = true;
                status.locked_reason = Some(DiagnosticLayer::Engine);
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
        if interim && checked {
            let mut guard = core.lock().await;
            let this = guard.borrow_mut();
            if this.generation != generation {
                return Ok(false);
            }
            this.notify_status(std::mem::take(issues), false);
        }
        Ok(true)
    }
    pub async fn execute(&mut self, command: CoreCommand) -> Result<CoreReply> {
        match command {
            CoreCommand::Status => (),
            CoreCommand::GetConfig => {
                return Ok(CoreReply::Config(Box::new(self.active.config.clone())));
            }
            CoreCommand::Start => self.start().await?,
            CoreCommand::Stop => self.stop()?,
            CoreCommand::ConnectVpn(target) => self.connect_vpn(target).await?,
            CoreCommand::Apply(c) => self.apply(*c).await?,
            CoreCommand::Refresh(id) => self.refresh(&id).await?,
            CoreCommand::Check => {
                self.force = true;
                let _ = self.diagnostics.log("info", "Triggered route recheck");
            }
            CoreCommand::ConnectivityCheck => {
                if self.compiler.topology == Topology::SingleInstance
                    && self.started
                    && let Some(VpnExit::Residential(id)) = self.mobile_target.clone()
                {
                    let locked = self
                        .status
                        .residential_channels
                        .iter()
                        .find(|c| c.id == id)
                        .is_none_or(|c| c.locked);
                    if locked {
                        let results: Vec<_> = ["google", "github", "domestic", "exit_ip"]
                            .into_iter()
                            .map(|target| ProbeTargetResult {
                                id: target.into(),
                                ok: false,
                                error: Some("blocked".into()),
                                ..Default::default()
                            })
                            .collect();
                        let _ = self
                            .diagnostics
                            .log("info", "Connectivity (residential): blocked");
                        return Ok(CoreReply::Connectivity(results));
                    }
                    let proxy = self.local_residential_proxy(&id)?;
                    let results = prober::connectivity(proxy.as_deref()).await;
                    let summary = results
                        .iter()
                        .map(|r| {
                            if r.ok {
                                if let Some(detail) = &r.detail {
                                    format!("{}={} ({}ms)", r.id, detail, r.latency_ms.unwrap_or(0))
                                } else {
                                    format!("{}={}ms", r.id, r.latency_ms.unwrap_or(0))
                                }
                            } else {
                                format!("{}=err({})", r.id, r.error.as_deref().unwrap_or("fail"))
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(", ");
                    let _ = self
                        .diagnostics
                        .log("info", &format!("Connectivity (residential): {summary}"));
                    return Ok(CoreReply::Connectivity(results));
                }
                let proxy = self.local_default_proxy()?;
                let via = if proxy.is_some() { "proxy" } else { "direct" };
                let results = prober::connectivity(proxy.as_deref()).await;
                let summary = results
                    .iter()
                    .map(|r| {
                        if r.ok {
                            if let Some(detail) = &r.detail {
                                format!("{}={} ({}ms)", r.id, detail, r.latency_ms.unwrap_or(0))
                            } else {
                                format!("{}={}ms", r.id, r.latency_ms.unwrap_or(0))
                            }
                        } else {
                            format!("{}=err({})", r.id, r.error.as_deref().unwrap_or("fail"))
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                let _ = self
                    .diagnostics
                    .log("info", &format!("Connectivity ({via}): {summary}"));
                return Ok(CoreReply::Connectivity(results));
            }
            CoreCommand::ExportBundle { passphrase } => {
                let bundle =
                    crate::sync::export_bundle(&self.active.config, passphrase.as_deref())?;
                let _ = self.diagnostics.log("info", "Exported configuration bundle");
                return Ok(CoreReply::Bundle(bundle));
            }
            CoreCommand::ImportBundle { bundle, passphrase } => {
                let mut imported = crate::sync::import_bundle(&bundle, passphrase.as_deref())?;
                if self.compiler.topology == Topology::SingleInstance {
                    imported.default_channel.take_system_proxy = false;
                }
                let subs = imported.subscriptions.len();
                let exits = imported.exits.len();
                let rules = imported.rules.len();
                self.apply(imported).await?;
                let _ = self.diagnostics.log(
                    "info",
                    &format!("Imported configuration bundle ({subs} subs, {exits} exits, {rules} rules)"),
                );
                return Ok(CoreReply::Config(Box::new(self.active.config.clone())));
            }
            CoreCommand::Traffic => {
                if self.started && !self.units.is_empty() {
                    let mut rates = tokio::task::JoinSet::new();
                    for u in &self.units {
                        if !self.engine.is_alive(&u.id) {
                            continue;
                        }
                        let meter = Controller::from(u);
                        rates.spawn(async move {
                            let sample = meter.traffic().await?;
                            let totals = meter.traffic_totals().await.ok();
                            Ok::<_, anyhow::Error>((sample, totals))
                        });
                    }
                    if !rates.is_empty() {
                        let mut traffic = TrafficSnapshot {
                            timestamp: now(),
                            ..Default::default()
                        };
                        let mut has_totals = false;
                        let mut up_total = 0u64;
                        let mut down_total = 0u64;
                        while let Some(result) = rates.join_next().await {
                            if let Ok(Ok((t, totals))) = result {
                                traffic.up = traffic.up.saturating_add(t.up);
                                traffic.down = traffic.down.saturating_add(t.down);
                                if let Some((ut, dt)) = totals {
                                    has_totals = true;
                                    up_total = up_total.saturating_add(ut);
                                    down_total = down_total.saturating_add(dt);
                                }
                            }
                        }
                        if has_totals {
                            traffic.upload_total = Some(up_total);
                            traffic.download_total = Some(down_total);
                        }
                        self.diagnostics.record(traffic);
                    }
                }
                return Ok(CoreReply::Traffic(self.diagnostics.history()));
            }
            CoreCommand::Logs => return Ok(CoreReply::Logs(self.diagnostics.logs())),
            CoreCommand::ClearLogs => {
                self.clear_logs()?;
                return Ok(CoreReply::Logs(vec![]));
            }
            CoreCommand::Nodes => return Ok(CoreReply::Nodes(self.node_infos())),
            CoreCommand::PinNode(node_id) => self.pin_node(node_id).await?,
            CoreCommand::UpdateRules => self.update_rules_now().await?,
            CoreCommand::CloseFlow(id) => {
                self.close_flow(&id).await?;
                let mut flows = vec![];
                for u in &self.units {
                    match Controller::from(u).connections().await {
                        Ok(items) => flows.extend(items),
                        Err(e) => {
                            let _ = self.diagnostics.log("warn", &e.to_string());
                        }
                    }
                }
                self.humanize_flows(&mut flows);
                return Ok(CoreReply::Flows(flows));
            }
            CoreCommand::Flows => {
                let mut flows = vec![];
                for u in &self.units {
                    match Controller::from(u).connections().await {
                        Ok(items) => flows.extend(items),
                        Err(e) => {
                            let _ = self.diagnostics.log("warn", &e.to_string());
                        }
                    }
                }
                self.humanize_flows(&mut flows);
                return Ok(CoreReply::Flows(flows));
            }
        }
        Ok(CoreReply::Status(Box::new(self.status())))
    }
    fn humanize_flows(&self, flows: &mut [FlowEntry]) {
        let node_names: BTreeMap<&str, &str> = self
            .active
            .nodes
            .iter()
            .map(|n| (n.id.as_str(), n.name.as_str()))
            .collect();
        let channels: Vec<(&str, &str, String, String, String, String)> = self
            .active
            .config
            .residential_channels
            .iter()
            .map(|ch| {
                (
                    ch.id.as_str(),
                    ch.name.as_str(),
                    crate::rules::data(&ch.id),
                    format!("probe-{}", ch.id),
                    format!("chain-{}-", ch.id),
                    format!("via-{}-", ch.id),
                )
            })
            .collect();
        for flow in flows {
            let mut mapped: Vec<String> = Vec::with_capacity(flow.chains.len());
            for raw in &flow.chains {
                let label = if let Some(name) = node_names.get(raw.as_str()) {
                    (*name).to_string()
                } else if let Some(found) = channels.iter().find_map(|(_, ch_name, data, probe, chain_pfx, via_pfx)| {
                    if raw == data || raw == probe {
                        Some((*ch_name).to_string())
                    } else if let Some(rest) = raw.strip_prefix(via_pfx.as_str()) {
                        Some(node_names.get(rest).copied().unwrap_or(rest).to_string())
                    } else if raw.starts_with(chain_pfx.as_str()) {
                        Some((*ch_name).to_string())
                    } else {
                        None
                    }
                }) {
                    found
                } else {
                    raw.clone()
                };
                if mapped.last().is_none_or(|prev| prev != &label) {
                    mapped.push(label);
                }
            }
            flow.chains = mapped;
            // Retain only UI-visible target metadata to keep mobile IPC payloads compact.
            flow.metadata
                .retain(|k, _| k == "host" || k == "destinationIP");
        }
    }
    fn node_infos(&self) -> Vec<NodeInfo> {
        let t = now();
        let eff = self.effective_config(&self.active.config);
        let c = &eff;
        let active_res = (self.compiler.topology == Topology::SingleInstance
            && !c.default_channel.enabled)
            .then(|| c.residential_channels.iter().find(|ch| ch.enabled))
            .flatten();
        let current = if let Some(ch) = active_res {
            self.status
                .residential_channels
                .iter()
                .find(|s| s.id == ch.id)
                .and_then(|s| s.current_node.as_deref())
        } else {
            self.status.default_channel.current_node.as_deref()
        };
        let pinned = if active_res.is_some() {
            None
        } else {
            self.selector.pinned.as_deref()
        };
        let eligible = if let Some(ch) = active_res {
            pool(c, &self.active.nodes, Some(&ch.transit), true)
        } else {
            pool(c, &self.active.nodes, None, true)
        };
        let mut nodes: Vec<NodeInfo> = eligible
            .into_iter()
            .map(|n| {
                let latency_ms = self.active.samples.get(&n.id).copied().filter(|&ms| ms > 0);
                let node_tier = latency_ms.map(|ms| tier(ms, &c.policy));
                NodeInfo {
                    id: n.id.clone(),
                    subscription_id: n.subscription_id.clone(),
                    name: n.name.clone(),
                    region: n.region.clone(),
                    region_name: n.region_name.clone(),
                    protocol: n.protocol.clone(),
                    multiplier: n.multiplier,
                    latency_ms,
                    tier: node_tier,
                    cooldown_remaining_secs: self.selector.cooldown_remaining(&n.id, t),
                    selected: current == Some(n.id.as_str()),
                    pinned: pinned == Some(n.id.as_str()),
                }
            })
            .collect();
        let bucket = |n: &NodeInfo| -> u8 {
            if n.selected {
                0
            } else if n.cooldown_remaining_secs == 0 && n.latency_ms.is_some() {
                1
            } else if n.cooldown_remaining_secs == 0 {
                2
            } else {
                3
            }
        };
        nodes.sort_by(|a, b| {
            let ba = bucket(a);
            ba.cmp(&bucket(b)).then_with(|| match ba {
                1 => (
                    a.tier.unwrap_or(usize::MAX),
                    a.latency_ms.unwrap_or(u32::MAX),
                    a.name.as_str(),
                )
                    .cmp(&(
                        b.tier.unwrap_or(usize::MAX),
                        b.latency_ms.unwrap_or(u32::MAX),
                        b.name.as_str(),
                    )),
                2 => (a.region.as_str(), a.name.as_str()).cmp(&(b.region.as_str(), b.name.as_str())),
                3 => (a.cooldown_remaining_secs, a.name.as_str())
                    .cmp(&(b.cooldown_remaining_secs, b.name.as_str())),
                _ => std::cmp::Ordering::Equal,
            })
        });
        nodes
    }
    async fn pin_node(&mut self, node_id: Option<String>) -> Result<()> {
        if let Some(ref id) = node_id {
            ensure!(self.active.nodes.iter().any(|n| &n.id == id), "unknown node");
        }
        self.generation = self.generation.wrapping_add(1);
        let pin_label = node_id.as_deref().and_then(|id| {
            self.active
                .nodes
                .iter()
                .find(|n| n.id == id)
                .map(|n| n.name.clone())
        });
        self.selector.pinned = node_id.clone();
        self.save_selector()?;
        if let Some(name) = pin_label {
            let _ = self.diagnostics.log("info", &format!("Pinned node: {name}"));
        } else {
            let _ = self
                .diagnostics
                .log("info", "Resumed automatic node selection");
        }
        let eff = self.effective_config(&self.active.config);
        if self.started && eff.default_channel.enabled {
            let ctrl = self
                .units
                .iter()
                .find(|u| u.id == "default")
                .map(Controller::from);
            if let Some(ctrl) = ctrl {
                let t = now();
                if let Some(id) = node_id {
                    let c = &eff;
                    let eligible = pool(c, &self.active.nodes, None, true);
                    let in_pool = eligible.iter().any(|n| n.id == id);
                    let ranked = self
                        .selector
                        .rank(eligible, &self.active.samples, &c.policy, t);
                    if !ranked.iter().any(|n| n.id == id) && in_pool {
                        ctrl.select("default", &id).await?;
                        self.selector.set_current(id.clone(), t);
                        self.save_selector()?;
                        self.status.default_channel = ChannelStatus {
                            id: "default".into(),
                            running: true,
                            locked: false,
                            locked_reason: None,
                            latency_ms: self.active.samples.get(&id).copied(),
                            current_node: Some(id),
                            ..Default::default()
                        };
                        self.force = true;
                    } else {
                        self.choose(
                            &ctrl,
                            t,
                            vec![],
                            self.active.samples.clone(),
                            SampleBand::Full,
                        )
                        .await?;
                    }
                } else {
                    self.choose(
                        &ctrl,
                        t,
                        vec![],
                        self.active.samples.clone(),
                        SampleBand::Full,
                    )
                    .await?;
                }
            }
        }
        if self.started
            && !self.status.default_channel.locked
            && self.status.residential_channels.iter().all(|c| !c.locked)
        {
            self.notify(vec![]);
        } else {
            self.events.send_replace(self.status.clone());
        }
        Ok(())
    }
    async fn update_rules_now(&mut self) -> Result<()> {
        ensure!(self.started, "start Vobo before updating rules");
        let eff = self.effective_config(&self.active.config);
        ensure!(
            eff.default_channel.enabled,
            "rule updates are paused while residential exclusive mode is active"
        );
        let dir = self.compiler.rule_dir.clone().context("no rule baseline")?;
        let root = dir.parent().context("missing rule root")?.to_owned();
        let proxy = self.healthy_proxy()?;
        let proxy_first = self.refresh_proxy_first(proxy.as_deref());
        let candidate = crate::rules::download(&root, proxy.as_deref(), proxy_first).await?;
        self.install_rules(candidate).await?;
        self.rule_retries = 0;
        self.next_rules =
            now().saturating_add(self.active.config.default_channel.rule_update_interval_secs);
        let _ = self.diagnostics.log("info", "Built-in rule sets updated");
        self.events.send_replace(self.status.clone());
        Ok(())
    }
    async fn install_rules(&mut self, candidate: tempfile::TempDir) -> Result<()> {
        ensure!(self.started, "start Vobo before updating rules");
        let old = self.compiler.rule_dir.clone().context("no rule baseline")?;
        if crate::rules::SETS.iter().all(|name| {
            let file=format!("{name}.mrs");
            matches!((std::fs::read(old.join(&file)),std::fs::read(candidate.path().join(file))),(Ok(a),Ok(b)) if a==b)
        }) {
            self.rules_updated_at = Some(now());
            return Ok(());
        }
        let version = uuid::Uuid::new_v4();
        let path = old.with_file_name(version.to_string());
        std::fs::rename(candidate.path(), &path)?;
        self.compiler.rule_dir = Some(path.clone());
        let result: Result<()> = async {
            let eff = self.effective_config(&self.active.config);
            let compiled = self.compiler.compile(
                &eff,
                &self.active.nodes,
                &self.active.samples,
            )?;
            let next = if self.compiler.topology == Topology::MultiProcess {
                if let Some(pos) = self.units.iter().position(|u| u.id == "default") {
                    let default_unit = compiled
                        .into_iter()
                        .find(|u| u.id == "default")
                        .context("missing default channel")?;
                    let mut units = self.units.clone();
                    units[pos] = default_unit;
                    units
                } else {
                    self.units.clone()
                }
            } else {
                compiled
            };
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
                    if let Some(node) = selected
                        && let Some(unit) = next.iter().find(|u| u.id == "default")
                    {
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
        } else {
            self.rules_updated_at = Some(now());
            if old.file_name().is_some_and(|n| n != "baseline") {
                let _ = std::fs::remove_dir_all(old);
            }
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
        let (generation, root, proxy, proxy_first) = {
            let Some(core) = weak.upgrade() else {
                return Ok(());
            };
            let mut this = core.lock().await;
            let d = &this.active.config.default_channel;
            if !this.started
                || !this.default_enabled()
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
            let proxy = this.healthy_proxy()?;
            let proxy_first = this.refresh_proxy_first(proxy.as_deref());
            this.next_rules = now().saturating_add(d.rule_update_interval_secs);
            (this.generation, root, proxy, proxy_first)
        };
        let candidate = match crate::rules::download(&root, proxy.as_deref(), proxy_first).await {
            Ok(candidate) => candidate,
            Err(e) => {
                if let Some(core) = weak.upgrade() {
                    let mut this = core.lock().await;
                    this.next_rules =
                        now().saturating_add([900, 3600, 14400][this.rule_retries.min(2)]);
                    this.rule_retries = (this.rule_retries + 1).min(2);
                }
                return Err(e);
            }
        };
        if let Some(core) = weak.upgrade() {
            let mut this = core.lock().await;
            if this.generation == generation {
                match this.install_rules(candidate).await {
                    Ok(()) => {
                        this.rule_retries = 0;
                        this.events.send_replace(this.status.clone());
                    }
                    Err(e) => {
                        this.next_rules =
                            now().saturating_add([900, 3600, 14400][this.rule_retries.min(2)]);
                        this.rule_retries = (this.rule_retries + 1).min(2);
                        return Err(e);
                    }
                }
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
fn infer_legacy_mobile_target(c: &CoreConfig) -> Option<VpnExit> {
    let enabled_res: Vec<&ResidentialChannelConfig> = c
        .residential_channels
        .iter()
        .filter(|ch| ch.enabled)
        .collect();
    match (c.default_channel.enabled, enabled_res.as_slice()) {
        (true, []) => Some(VpnExit::Default),
        (false, [only]) => Some(VpnExit::Residential(only.id.clone())),
        _ => None,
    }
}
fn effective_config_for<'a>(
    topology: Topology,
    raw: &'a CoreConfig,
    target: Option<&VpnExit>,
) -> Cow<'a, CoreConfig> {
    if topology == Topology::MultiProcess {
        return Cow::Borrowed(raw);
    }
    let mut out = raw.clone();
    out.default_channel.take_system_proxy = false;
    match target {
        Some(VpnExit::Default) => {
            out.default_channel.enabled = true;
            for ch in &mut out.residential_channels {
                ch.enabled = false;
            }
        }
        Some(VpnExit::Residential(id)) => {
            out.default_channel.enabled = false;
            for ch in &mut out.residential_channels {
                ch.enabled = ch.id == *id;
            }
        }
        None => {
            out.default_channel.enabled = false;
            for ch in &mut out.residential_channels {
                ch.enabled = false;
            }
        }
    }
    Cow::Owned(out)
}
fn file_mtime(path: &std::path::Path) -> Option<u64> {
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_secs())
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
#[cfg(unix)]
fn is_generated_sock_name(name: &str) -> bool {
    name.strip_suffix(".sock")
        .is_some_and(|stem| stem.len() == 12 && stem.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
}

#[cfg(unix)]
fn is_stale_unix_socket(path: &std::path::Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::{FromRawFd, OwnedFd};
    let bytes = path.as_os_str().as_bytes();
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    if bytes.is_empty() || bytes.len() >= addr.sun_path.len() || bytes.contains(&0) {
        return false;
    }
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    // SAFETY: bytes.len() < addr.sun_path.len(), leaving a trailing NUL byte.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), addr.sun_path.as_mut_ptr().cast(), bytes.len());
    }
    // SAFETY: AF_UNIX/SOCK_STREAM socket creation has no preconditions.
    let raw_fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    if raw_fd < 0 {
        return false;
    }
    // SAFETY: raw_fd is a freshly opened owned descriptor.
    let _fd = unsafe { OwnedFd::from_raw_fd(raw_fd) };
    // SAFETY: raw_fd is valid; make connect non-blocking so a saturated listener never stalls startup.
    unsafe {
        let flags = libc::fcntl(raw_fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(raw_fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return false;
        }
    }
    let addr_len = (std::mem::size_of::<libc::sockaddr_un>() - addr.sun_path.len() + bytes.len() + 1)
        as libc::socklen_t;
    // SAFETY: addr is initialized with sun_family and NUL-terminated sun_path within addr_len.
    let rc = unsafe { libc::connect(raw_fd, (&addr as *const libc::sockaddr_un).cast(), addr_len) };
    if rc == 0 {
        return false;
    }
    // Only ECONNREFUSED proves no listener owns this socket; EAGAIN/EINPROGRESS mean alive or busy.
    std::io::Error::last_os_error().raw_os_error() == Some(libc::ECONNREFUSED)
}

#[cfg(unix)]
fn cleanup_stale_sockets(runtime: &std::path::Path) {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let Ok(entries) = std::fs::read_dir(runtime) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !is_generated_sock_name(name) {
            continue;
        }
        let path = entry.path();
        let Ok(orig) = path.symlink_metadata() else {
            continue;
        };
        if !orig.file_type().is_socket() {
            continue;
        }
        if !is_stale_unix_socket(&path) {
            continue;
        }
        // Recheck file type and inode right before unlink to avoid racing a replacement file/socket.
        if let Ok(curr) = path.symlink_metadata()
            && curr.file_type().is_socket()
            && curr.dev() == orig.dev()
            && curr.ino() == orig.ino()
        {
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn remove_socket(endpoint: &str) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        let path = std::path::Path::new(endpoint);
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return;
        };
        if !is_generated_sock_name(name) {
            return;
        }
        if let Ok(meta) = path.symlink_metadata()
            && meta.file_type().is_socket()
        {
            let _ = std::fs::remove_file(path);
        }
    }
    #[cfg(not(unix))]
    let _ = endpoint;
}

#[cfg(test)]
mod tests {
    use super::*;
    use SampleBand::{Candidates, Current, Full};

    #[test]
    fn sampling_deadlines_force_restart_and_custom_intervals() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let mut core = VoboCore::new(store, MockEngine::default(), Topology::MultiProcess)?;
        for (t, band) in [
            (0, Full),
            (30, Current),
            (60, Candidates),
            (90, Current),
            (120, Candidates),
            (180, Candidates),
            (240, Candidates),
            (300, Full),
        ] {
            assert_eq!(core.sample_band(t, false), Some(band));
            core.advance_sampling(t, band);
            assert_eq!(core.sample_band(t + 29, false), None);
            assert_eq!(core.sample_band(t + 1, true), Some(Full));
        }
        for base in [10, 15, 61, 121, 3600] {
            core.active.config.policy.sample_interval_secs = base;
            core.advance_sampling(0, Full);
            let fast = (base / 2).max(10);
            if fast < base {
                assert_eq!(core.sample_band(fast, false), Some(Current));
                core.advance_sampling(fast, Current);
            }
            assert_eq!(core.sample_band(base, false), Some(Candidates));
            assert_eq!(core.sample_band(base * 5, false), Some(Full));
        }
        core.stop()?;
        assert_eq!(core.sample_band(1, false), Some(Full));
        Ok(())
    }

    fn sampling_snapshot() -> Snapshot {
        let mut snap = Snapshot::default();
        snap.config.default_channel.enabled = true;
        snap.config.subscriptions.push(SubscriptionSource {
            id: "s".into(),
            ..Default::default()
        });
        for i in 1..=9 {
            let id = format!("n{i}");
            snap.samples.insert(id.clone(), i * 10);
            snap.nodes.push(ProxyNode {
                id,
                subscription_id: "s".into(),
                protocol: "socks5".into(),
                region: if i <= 7 { "HK" } else { "JP" }.into(),
                ..Default::default()
            });
        }
        snap
    }

    #[test]
    fn sampling_limits_candidates_and_isolates_android_transit() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let mut core = VoboCore::new(store, MockEngine::default(), Topology::MultiProcess)?;
        core.active = sampling_snapshot();
        core.selector.set_current("n7".into(), 0);
        core.active.config.default_channel.selected_regions = vec!["HK".into()];
        core.active.samples.remove("n6");
        core.selector
            .record("n6", false, 0, &core.active.config.policy);
        assert_eq!(core.sample_names(30, Current, false), ["n7"]);
        assert_eq!(
            core.sample_names(60, Candidates, false),
            ["n7", "n1", "n2", "n3", "n4", "n5"]
        );
        assert_eq!(core.sample_names(120, Candidates, false).len(), 7);
        assert_eq!(core.sample_names(300, Full, false).len(), 9);
        let ch = ResidentialChannelConfig {
            id: "home".into(),
            enabled: true,
            top_k_candidates: 1,
            transit: Transit::SelectedSubscriptions {
                subscription_ids: vec!["s".into()],
                regions: vec!["JP".into()],
            },
            ..Default::default()
        };
        core.active.config.residential_channels = vec![
            ch.clone(),
            ResidentialChannelConfig {
                id: "other".into(),
                top_k_candidates: 2,
                ..ch
            },
        ];
        core.status.residential_channels.push(ChannelStatus {
            id: "home".into(),
            current_node: Some("n9".into()),
            ..Default::default()
        });
        assert_eq!(core.sample_names(130, Current, false), ["n7", "n9"]);
        assert_eq!(core.sample_names(180, Candidates, false).len(), 9);
        core.compiler.topology = Topology::SingleInstance;
        core.mobile_target = Some(VpnExit::Residential("home".into()));
        assert_eq!(core.sample_names(210, Current, false), ["n9"]);
        assert_eq!(core.sample_names(240, Candidates, false), ["n9", "n8"]);
        assert_eq!(core.sample_names(300, Full, false), ["n9", "n8"]);
        core.active.config.residential_channels[0].transit = Transit::Direct;
        assert!(core.sample_names(360, Candidates, false).is_empty());
        Ok(())
    }

    #[test]
    fn recovery_rotates_within_the_allowed_pool_and_respects_deadlines() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let mut core = VoboCore::new(store, MockEngine::default(), Topology::MultiProcess)?;
        core.active = sampling_snapshot();
        let cfg = &mut core.active.config;
        cfg.default_channel.selected_regions = vec!["HK".into()];
        cfg.default_channel.empty_region_policy = EmptyRegionPolicy::StrictLock;
        cfg.policy.sample_interval_secs = 3600;
        for n in &core.active.nodes[..7] {
            core.selector.record(&n.id, false, 0, &cfg.policy);
            core.active.samples.remove(&n.id);
        }
        core.advance_sampling(0, Full);
        let (band, first) = core.sample_plan(10, false).unwrap();
        assert_eq!(band, SampleBand::Recovery);
        assert_eq!(first, ["n1", "n2", "n3", "n4", "n5"]);
        assert!(core.sample_plan(19, false).is_none());
        let (_, second) = core.sample_plan(20, false).unwrap();
        assert_eq!(second, ["n1", "n2", "n3", "n6", "n7"]);
        // The breaker can expire well before a custom candidate interval.
        assert_eq!(core.sample_plan(121, false).unwrap().1.len(), 5);
        core.active.config.default_channel.selected_regions = vec!["SG".into()];
        assert!(core.sample_plan(131, false).is_none());
        core.active.config.default_channel.selected_regions.clear();
        core.active.config.default_channel.mode = Mode::Direct;
        assert!(core.sample_plan(141, false).is_none());
        Ok(())
    }

    #[test]
    fn selection_persistence_skips_only_successfully_saved_state() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let mut core = VoboCore::new(store, MockEngine::default(), Topology::MultiProcess)?;
        let file = tmp.path().join(SELECTED);
        core.save_selector()?;
        // A directory in place of the file makes an attempted atomic replace fail.
        std::fs::remove_file(&file)?;
        std::fs::create_dir(&file)?;
        core.save_selector()?;
        core.selector
            .record("a", false, 1, &SelectionPolicy::default());
        assert!(core.save_selector().is_err());
        std::fs::remove_dir(&file)?;
        core.save_selector()?;
        let saved: Selector = core.store.load(SELECTED)?;
        assert!(!saved.ready("a", 2));
        Ok(())
    }

    #[tokio::test]
    async fn sampling_failover_uses_fresh_backups_and_preserves_untried_nodes() -> Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let mut core = VoboCore::new(store, MockEngine::default(), Topology::MultiProcess)?;
        let mut snap = sampling_snapshot();
        snap.config.subscriptions[0].update_interval_secs = 0;
        core.publish(snap).await?;
        core.selector.set_current("n7".into(), now());
        core.advance_sampling(now() - 30, Full);
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let ctrl = Controller {
            endpoint: crate::controller::Endpoint::Tcp(socket.local_addr()?),
            secret: String::new(),
        };
        let mut measured = BTreeSet::new();
        let mut closed = false;
        let server = async {
            while let Ok((mut stream, _)) = socket.accept().await {
                let mut buf = [0; 1024];
                let n = stream.read(&mut buf).await?;
                let request = String::from_utf8_lossy(&buf[..n]);
                let body = if let Some(path) = request.strip_prefix("GET /proxies/") {
                    let id = path.split('/').next().unwrap();
                    assert!(measured.insert(id.to_owned()), "duplicate measurement");
                    match id {
                        "n1" | "n7" => r#"{"delay":0}"#,
                        "n2" => r#"{"delay":450}"#,
                        _ => r#"{"delay":510}"#,
                    }
                } else if request.starts_with("GET /connections ") {
                    r#"{"connections":[{"id":"f","chains":["n7"]}]}"#
                } else {
                    closed |= request.starts_with("DELETE /connections/f ");
                    "{}"
                };
                stream
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await?;
            }
            Ok::<(), anyhow::Error>(())
        };
        let round = async {
            let band = core.sample_band(now(), false).unwrap();
            assert_eq!(band, Current);
            let batch = core.sample_names(now(), band, false);
            let generation = core.generation;
            let (names, fresh) = VoboCore::<MockEngine>::sample_round(
                &Mutex::new(&mut core),
                generation,
                &ctrl,
                band,
                batch,
            )
            .await
            .unwrap();
            core.choose(&ctrl, now(), names, fresh, band).await
        };
        tokio::select! {
            result = round => result?,
            result = server => result?,
        }
        assert_eq!(measured.len(), 6);
        assert!(closed);
        assert_eq!(core.selector.current.as_deref(), Some("n2"));
        assert_eq!(core.active.samples["n2"], 450);
        assert_eq!(core.active.samples["n6"], 60);
        for id in ["n1", "n7"] {
            assert!(!core.active.samples.contains_key(id));
            assert!(!core.selector.ready(id, now()));
        }
        core.stop()
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn outage_recovers_before_cooldown_without_restarting() -> Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let mut core = VoboCore::new(store, MockEngine::default(), Topology::MultiProcess)?;
        let mut snap = sampling_snapshot();
        snap.config.subscriptions[0].update_interval_secs = 0;
        snap.config.policy.sample_interval_secs = 3600;
        core.publish(snap).await?;
        core.selector.set_current("n1".into(), now());
        core.engine.events.clear();
        let socket = tokio::net::UnixListener::bind(&core.units[0].endpoint)?;
        let mut selections = vec![];
        let mut online = false;
        let server = async {
            loop {
                let (mut stream, _) = socket.accept().await.unwrap();
                let mut buf = [0; 1024];
                let n = stream.read(&mut buf).await.unwrap();
                let req = String::from_utf8_lossy(&buf[..n]);
                let body = if req.starts_with("GET /proxies/") {
                    if online {
                        r#"{"delay":20}"#
                    } else {
                        r#"{"delay":0}"#
                    }
                } else if req.starts_with("PUT /proxies/default ") {
                    let (_, json) = req.split_once("\r\n\r\n").unwrap();
                    let selection: serde_json::Value = serde_json::from_str(json).unwrap();
                    selections.push(selection["name"].as_str().unwrap().to_owned());
                    online = true;
                    "{}"
                } else {
                    r#"{"connections":[]}"#
                };
                stream
                    .write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    )
                    .await
                    .unwrap();
            }
        };
        let rounds = async {
            core.tick(false).await?;
            assert!(core.status.default_channel.locked);
            assert_eq!(core.selector.cooldown_count(now()), 9);
            assert!(core.active.samples.is_empty());
            let normal_due = core.next_sample;
            core.next_recovery = 0;
            core.tick(false).await?;
            assert!(!core.status.default_channel.locked);
            assert_eq!(core.selector.cooldown_count(now()), 4);
            assert_eq!(core.next_sample, normal_due);
            assert_eq!(core.status.state, RunState::Running);
            core.execute(CoreCommand::Check).await?;
            core.tick(false).await?;
            assert!(!core.status.default_channel.locked);
            assert_eq!(core.selector.cooldown_count(now()), 0);
            assert!(core.engine.events.is_empty());
            core.stop()
        };
        tokio::select! {
            result = rounds => result?,
            _ = server => unreachable!(),
        }
        assert_eq!(selections, ["REJECT", "n1", "n1"]);
        Ok(())
    }

    #[tokio::test]
    async fn idle_cycles_only_notify_for_status_or_timer_changes() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let mut core = VoboCore::new(store, MockEngine::default(), Topology::MultiProcess)?;
        let mut c = CoreConfig::default();
        c.default_channel.enabled = true;
        c.default_channel.mode = Mode::Direct;
        core.apply(c).await?;
        core.start().await?;
        core.next_sample = now() + 600;
        let mut events = core.subscribe();
        core.tick(false).await?;
        assert!(!events.has_changed()?);

        core.selector.set_current("node".into(), now());
        core.tick(false).await?;
        assert!(events.has_changed()?);
        events.borrow_and_update();
        core.selector.set_current("node".into(), 0);
        core.tick(false).await?;
        assert!(events.has_changed()?);
        events.borrow_and_update();
        core.tick(false).await?;
        assert!(!events.has_changed()?);
        core.stop()?;
        assert!(events.has_changed()?);
        Ok(())
    }

    #[tokio::test]
    async fn transit_recovery_keeps_exit_locked_and_healthy_default_untouched() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let mut core = VoboCore::new(store, MockEngine::default(), Topology::MultiProcess)?;
        let mut snap = sampling_snapshot();
        snap.config.default_channel.selected_regions = vec!["HK".into()];
        snap.config.exits.push(ResidentialExit {
            id: "x".into(),
            server: "example.com".into(),
            port: 443,
            ..Default::default()
        });
        snap.config
            .residential_channels
            .push(ResidentialChannelConfig {
                id: "home".into(),
                exit_id: "x".into(),
                enabled: true,
                transit: Transit::SelectedSubscriptions {
                    subscription_ids: vec!["s".into()],
                    regions: vec!["JP".into()],
                },
                ..Default::default()
            });
        for id in ["n8", "n9"] {
            core.selector.record(id, false, 0, &snap.config.policy);
            snap.samples.remove(id);
        }
        core.publish(snap).await?;
        core.selector.set_current("n1".into(), 0);
        core.status.default_channel.current_node = Some("n1".into());
        core.status.default_channel.locked = false;
        core.advance_sampling(0, Full);
        let (band, names) = core.sample_plan(10, false).unwrap();
        assert_eq!(band, SampleBand::Recovery);
        assert_eq!(names, ["n8", "n9"]);
        let ctrl = Controller::from(&core.units[0]);
        core.choose(&ctrl, 10, names, Samples::from([("n9".into(), 30)]), band)
            .await?;
        assert_eq!(core.selector.cooldown_remaining("n8", 10), 110);
        assert!(core.selector.ready("n9", 10));
        assert_eq!(core.selector.current.as_deref(), Some("n1"));
        assert!(!core.status.default_channel.locked);
        assert_eq!(core.units[1].probes[0].chains.len(), 1);
        assert!(core.status.residential_channels[0].locked);
        assert!(core.sample_plan(20, false).is_none());
        core.stop()
    }

    #[tokio::test]
    async fn network_change_invalidates_old_vpn_samples_and_rechecks_cooling_nodes() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let mut core = VoboCore::new(store, MockEngine::default(), Topology::SingleInstance)?;
        core.active = sampling_snapshot();
        core.mobile_target = Some(VpnExit::Default);
        core.started = true;
        core.advance_sampling(0, Full);
        core.selector
            .record("n1", false, 0, &core.active.config.policy);
        let generation = core.generation;
        core.on_network_change().await;
        assert_ne!(generation, core.generation);
        assert!(core.force);
        assert_eq!(core.sample_plan(1, core.force).unwrap().1.len(), 9);
        assert!(!core.selector.ready("n1", 1));
        Ok(())
    }

    #[tokio::test]
    async fn sample_changes_rotate_only_cold_or_failed_hops() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let mut core = VoboCore::new(store, MockEngine::default(), Topology::MultiProcess)?;
        let mut c = CoreConfig::default();
        c.subscriptions.push(SubscriptionSource {
            id: "s".into(),
            ..Default::default()
        });
        c.exits.push(ResidentialExit {
            id: "x".into(),
            server: "example.com".into(),
            port: 443,
            ..Default::default()
        });
        c.residential_channels.push(ResidentialChannelConfig {
            id: "home".into(),
            exit_id: "x".into(),
            enabled: true,
            top_k_candidates: 1,
            ..Default::default()
        });
        let nodes = ["a", "b"]
            .map(|id| ProxyNode {
                id: id.into(),
                subscription_id: "s".into(),
                protocol: "socks5".into(),
                ..Default::default()
            })
            .to_vec();
        core.publish(Snapshot {
            config: c,
            nodes,
            ..Default::default()
        })
        .await?;
        let hops = |core: &VoboCore<MockEngine>| {
            core.units[1].probes[0]
                .chains
                .values()
                .next()
                .cloned()
                .flatten()
        };
        let samples = |a, b| Samples::from([("a".into(), a), ("b".into(), b)]);
        let ctrl = Controller::from(&core.units[0]);
        assert_eq!(hops(&core), None);
        core.choose(&ctrl, 1, vec![], samples(10, 20), SampleBand::Full)
            .await?;
        assert_eq!(hops(&core).as_deref(), Some("a"));
        assert!(core.status.residential_channels[0].locked);
        core.engine.events.clear();
        // Waiting for verification, then healthy: neither should reload on jitter.
        core.choose(&ctrl, 2, vec![], samples(20, 10), SampleBand::Full)
            .await?;
        core.status.residential_channels[0].locked = false;
        core.choose(&ctrl, 3, vec![], samples(30, 10), SampleBand::Full)
            .await?;
        assert_eq!(hops(&core).as_deref(), Some("a"));
        assert!(core.engine.events.is_empty());
        assert_eq!(core.display_status()["sample_revision"], 3);

        core.status.residential_channels[0].locked = true;
        core.checks.insert(
            "home".into(),
            (40, None, Some(DiagnosticLayer::Residential)),
        );
        core.choose(&ctrl, 4, vec![], samples(31, 10), SampleBand::Full)
            .await?;
        assert_eq!(hops(&core).as_deref(), Some("b"));
        assert!(core.status.residential_channels[0].locked);
        core.choose(&ctrl, 5, vec![], Samples::new(), SampleBand::Full)
            .await?;
        assert_eq!(hops(&core), None);
        Ok(())
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn cleanup_stale_sockets_keeps_live_and_regular_files() -> Result<()> {
        use std::os::unix::net::UnixListener;
        let tmp = tempfile::tempdir()?;
        let dead = tmp.path().join("0123456789ab.sock");
        let live = tmp.path().join("abcdef012345.sock");
        let other = tmp.path().join("custom.sock");
        let file = tmp.path().join("fedcba987654.sock");
        let link = tmp.path().join("112233445566.sock");
        drop(UnixListener::bind(&dead)?);
        let _live_listener = UnixListener::bind(&live)?;
        drop(UnixListener::bind(&other)?);
        std::fs::write(&file, b"keep")?;
        std::os::unix::fs::symlink(&file, &link)?;

        let store = Store::new(tmp.path())?;
        let _core = VoboCore::new(store, MockEngine::default(), Topology::MultiProcess)?;
        assert!(!dead.exists(), "dead generated socket should be removed");
        assert!(live.exists(), "live socket should stay untouched");
        assert!(other.exists(), "non-generated socket name should stay");
        assert!(file.exists(), "regular file should stay");
        assert!(link.symlink_metadata()?.file_type().is_symlink(), "symlink should stay");
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn socket_cleanup_respects_publish_rollback_stop_and_file_type() -> Result<()> {
        use std::os::unix::net::UnixListener;
        struct StopToggleEngine {
            inner: MockEngine,
            fail_stop: bool,
        }
        impl EngineAdapter for StopToggleEngine {
            fn validate(&mut self, u: &ChannelUnit) -> Result<()> {
                self.inner.validate(u)
            }
            fn start(&mut self, u: &ChannelUnit) -> Result<()> {
                self.inner.start(u)
            }
            fn stop(&mut self, id: &str) -> Result<()> {
                ensure!(!self.fail_stop, "stop blocked");
                self.inner.stop(id)
            }
            fn reload(&mut self, old: &ChannelUnit, new: &ChannelUnit) -> Result<()> {
                self.inner.reload(old, new)
            }
            fn is_alive(&mut self, id: &str) -> bool {
                self.inner.is_alive(id)
            }
            async fn healthy(&mut self, u: &ChannelUnit) -> bool {
                self.inner.healthy(u).await
            }
        }

        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let engine = StopToggleEngine {
            inner: MockEngine::default(),
            fail_stop: false,
        };
        let mut core = VoboCore::new(store, engine, Topology::MultiProcess)?;
        let mut cfg = CoreConfig::default();
        cfg.default_channel.enabled = true;
        cfg.default_channel.take_system_proxy = false;
        cfg.default_channel.port = 17890;
        core.apply(cfg.clone()).await?;
        core.start().await?;

        let sock = std::path::PathBuf::from(&core.units[0].endpoint);
        drop(UnixListener::bind(&sock)?);
        assert!(sock.exists());

        // Failed apply (rollback) must keep the active endpoint socket intact.
        core.engine_mut().inner.invalid.insert("default".into());
        let mut bad_cfg = cfg.clone();
        bad_cfg.default_channel.port = 17891;
        assert!(core.apply(bad_cfg).await.is_err());
        assert!(sock.exists(), "rollback must preserve old endpoint socket");
        core.engine_mut().inner.invalid.clear();

        // Successful stop failure retains socket; successful stop removes it.
        core.engine_mut().fail_stop = true;
        assert!(core.stop().is_err());
        assert!(sock.exists(), "failed stop must keep socket");
        core.engine_mut().fail_stop = false;
        core.stop()?;
        assert!(!sock.exists(), "successful stop must remove generated socket");

        // remove_socket must ignore a regular file even with a generated .sock filename.
        let regular = tmp.path().join("001122334455.sock");
        std::fs::write(&regular, b"not-a-socket")?;
        remove_socket(regular.to_str().unwrap());
        assert!(regular.exists(), "regular file must not be removed");
        Ok(())
    }

    #[tokio::test]
    async fn stopped_apply_only_persists_without_starting_engine() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let mut core = VoboCore::new(store, MockEngine::default(), Topology::MultiProcess)?;
        let mut config = CoreConfig::default();
        config.default_channel.enabled = true;
        core.apply(config).await?;
        assert!(!core.started);
        assert!(core.units.is_empty());
        assert!(core.engine.active.is_empty());
        Ok(())
    }
    #[tokio::test]
    async fn scheduled_subscription_refresh() -> Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let mut core = VoboCore::new(store.clone(), MockEngine::default(), Topology::MultiProcess)?;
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
        core.start().await?;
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
                tokio::join!(VoboCore::cycle(&core, false), serve)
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
        let mut core = VoboCore::new(store.clone(), MockEngine::default(), Topology::MultiProcess)?;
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
        core.start().await?;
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
        assert!(core.rules_updated_at.is_some());
        let current = store
            .load::<Option<uuid::Uuid>>(crate::rules::CURRENT)?
            .unwrap();
        assert!(core.engine.active["default"].contains(&current.to_string()));
        assert!(core.engine.events.iter().all(|e| e.ends_with(":default")));
        Ok(())
    }
    #[tokio::test]
    async fn unrelated_apply_preserves_running_residential_unit() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let mut core = VoboCore::new(store.clone(), MockEngine::default(), Topology::MultiProcess)?;
        let nodes = vec![
            ProxyNode {
                id: "n1".into(),
                subscription_id: "s".into(),
                protocol: "socks5".into(),
                name: "HK 1".into(),
                region: "HK".into(),
                ..Default::default()
            },
            ProxyNode {
                id: "n2".into(),
                subscription_id: "s".into(),
                protocol: "socks5".into(),
                name: "JP 1".into(),
                region: "JP".into(),
                ..Default::default()
            },
        ];
        store.save(
            CACHE,
            &subscription::Cache::from([(
                "s".into(),
                subscription::CacheEntry {
                    nodes,
                    ..Default::default()
                },
            )]),
        )?;
        let mut c = CoreConfig::default();
        c.default_channel.enabled = true;
        c.subscriptions.push(SubscriptionSource {
            id: "s".into(),
            enabled: true,
            ..Default::default()
        });
        c.exits.push(ResidentialExit {
            id: "exit".into(),
            server: "example.com".into(),
            port: 443,
            ..Default::default()
        });
        c.residential_channels.push(ResidentialChannelConfig {
            id: "home".into(),
            exit_id: "exit".into(),
            enabled: true,
            top_k_candidates: 1,
            ..Default::default()
        });
        core.apply(c.clone()).await?;
        core.start().await?;
        core.active.samples.insert("n1".into(), 50);
        core.active.samples.insert("n2".into(), 200);
        core.publish(core.active.clone()).await?;
        if let Some(ch) = core.status.residential_channels.iter_mut().find(|r| r.id == "home") {
            ch.locked = false;
        }
        core.active.samples.insert("n1".into(), 200);
        core.active.samples.insert("n2".into(), 50);
        let before_home = core.engine.active["home"].clone();
        core.engine.events.clear();
        c.rules.push(CustomRule {
            id: "r1".into(),
            enabled: true,
            match_type: MatchType::DomainSuffix,
            pattern: "example.com".into(),
            target: RuleTarget::Direct,
            ..Default::default()
        });
        core.apply(c).await?;
        assert_eq!(core.engine.active["home"], before_home);
        assert!(core.engine.events.iter().all(|e| e.ends_with(":default")));
        Ok(())
    }
    #[tokio::test]
    async fn refresh_route_and_status_metrics() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let mut core = VoboCore::new(store, MockEngine::default(), Topology::MultiProcess)?;
        assert_eq!(core.config().policy.sample_interval_secs, 60);
        assert_eq!(core.config().policy.refresh_route, RefreshRoute::ProxyFirst);
        assert!(core.refresh_proxy_first(Some("http://127.0.0.1:18080")));
        assert!(!core.refresh_proxy_first(None));
        let mut c = CoreConfig::default();
        c.default_channel.enabled = true;
        c.policy.refresh_route = RefreshRoute::DirectFirst;
        c.policy.sample_interval_secs = 10;
        c.subscriptions.push(SubscriptionSource {
            id: "a".into(),
            enabled: true,
            ..Default::default()
        });
        core.apply(c).await?;
        core.start().await?;
        assert!(!core.refresh_proxy_first(Some("http://127.0.0.1:18080")));
        #[cfg(unix)]
        let sock_task = {
            let sock = core.units[0].endpoint.clone();
            let ul = tokio::net::UnixListener::bind(&sock)?;
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                if let Ok((mut s, _)) = ul.accept().await {
                    let mut buf = [0; 512];
                    let _ = s.read(&mut buf).await;
                    let _ = s
                        .write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")
                        .await;
                }
            })
        };
        #[cfg(unix)]
        {
            core.choose(
                &Controller::from(&core.units[0]),
                now(),
                vec![],
                Samples::new(),
                SampleBand::Full,
            )
            .await?;
            sock_task.await?;
            assert_eq!(core.status().healthy_by_subscription.get("a"), Some(&0));
            assert!(core.status().default_channel.locked);
            assert_eq!(
                core.status().default_channel.locked_reason,
                Some(DiagnosticLayer::Subscription)
            );
        }
        // Verify direct_first hits the target directly even when a proxy is configured.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let serve = tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let (mut s, _) = listener.accept().await?;
            let mut buf = [0; 512];
            let _ = s.read(&mut buf).await?;
            let body = "socks5://example.com:443#JP";
            s.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await?;
            Ok::<_, anyhow::Error>(())
        });
        let src = SubscriptionSource {
            id: "a".into(),
            url: format!("http://{addr}/sub"),
            ..Default::default()
        };
        let entry = subscription::download(&src, Some("http://127.0.0.1:1"), false).await?;
        assert_eq!(entry.nodes.len(), 1);
        serve.await??;
        Ok(())
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn traffic_is_on_demand_only() -> Result<()> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let mut core = VoboCore::new(store, MockEngine::default(), Topology::MultiProcess)?;
        match core.execute(CoreCommand::Traffic).await? {
            CoreReply::Traffic(items) => assert!(items.is_empty()),
            _ => anyhow::bail!("expected traffic reply"),
        }
        let mut c = CoreConfig::default();
        c.default_channel.enabled = true;
        c.default_channel.mode = Mode::Direct;
        core.apply(c).await?;
        core.start().await?;
        core.next_sample = now().saturating_add(600);
        let sock = core.units[0].endpoint.clone();
        let ul = tokio::net::UnixListener::bind(&sock)?;
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_srv = hits.clone();
        let srv = tokio::spawn(async move {
            while let Ok((mut s, _)) = ul.accept().await {
                let mut buf = [0; 512];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("GET /traffic ") {
                    hits_srv.fetch_add(1, Ordering::SeqCst);
                    let body = r#"{"up":120,"down":340}"#;
                    let _ = s
                        .write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                                body.len()
                            )
                            .as_bytes(),
                        )
                        .await;
                    break;
                }
            }
        });
        core.tick(false).await?;
        assert_eq!(hits.load(Ordering::SeqCst), 0);
        assert!(core.diagnostics.history().is_empty());
        match core.execute(CoreCommand::Traffic).await? {
            CoreReply::Traffic(items) => {
                assert_eq!(items.len(), 1);
                assert_eq!((items[0].up, items[0].down), (120, 340));
            }
            _ => anyhow::bail!("expected traffic reply"),
        }
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        srv.await?;
        Ok(())
    }
    #[tokio::test]
    async fn nodes_pin_display_status_and_region_clear() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let mut core = VoboCore::new(store.clone(), MockEngine::default(), Topology::MultiProcess)?;
        assert!(core.execute(CoreCommand::UpdateRules).await.is_err());
        let mut c = CoreConfig::default();
        c.subscriptions.push(SubscriptionSource {
            id: "s1".into(),
            enabled: true,
            ..Default::default()
        });
        c.default_channel.empty_region_policy = EmptyRegionPolicy::StrictLock;
        let mk = |id: &str, name: &str, region: &str, region_name: &str, protocol: &str| ProxyNode {
            id: id.into(),
            subscription_id: "s1".into(),
            name: name.into(),
            region: region.into(),
            region_name: region_name.into(),
            protocol: protocol.into(),
            params: serde_json::from_value(serde_json::json!({"server":"example.com","port":443}))
                .unwrap(),
            ..Default::default()
        };
        core.active.config = c.clone();
        core.active.nodes = vec![
            mk("hk1", "HK-1", "HK", "香港", "trojan"),
            mk("jp1", "JP-1", "JP", "日本", "vless"),
            mk("sg1", "SG-1", "SG", "新加坡", "ss"),
            mk("us1", "US-1", "US", "美国", "socks5"),
        ];
        core.active.samples = Samples::from([("hk1".into(), 750), ("jp1".into(), 90)]);
        let t = now();
        core.selector.record("us1", false, t, &c.policy);
        core.selector.set_current("hk1".into(), t);
        core.status.default_channel.current_node = Some("hk1".into());
        core.status.default_channel.latency_ms = Some(750);
        core.rules_updated_at = Some(123456);
        match core.execute(CoreCommand::Nodes).await? {
            CoreReply::Nodes(nodes) => {
                let ids: Vec<_> = nodes.iter().map(|n| n.id.as_str()).collect();
                assert_eq!(ids, vec!["hk1", "jp1", "sg1", "us1"]);
                assert!(nodes[0].selected);
                assert_eq!(nodes[1].tier, Some(0));
                assert_eq!(nodes[2].latency_ms, None);
                assert!(nodes[3].cooldown_remaining_secs > 0);
            }
            _ => anyhow::bail!("expected nodes reply"),
        }
        assert!(
            core.execute(CoreCommand::PinNode(Some("missing".into())))
                .await
                .is_err()
        );
        core.execute(CoreCommand::PinNode(Some("jp1".into())))
            .await?;
        let saved: Selector = store.load(SELECTED)?;
        assert_eq!(saved.pinned.as_deref(), Some("jp1"));
        let view = core.display_status();
        assert_eq!(view["default_channel"]["current_node"], "HK-1");
        assert_eq!(view["default_channel"]["region_name"], "香港");
        assert_eq!(view["default_channel"]["protocol"], "trojan");
        assert_eq!(view["default_channel"]["tier"], 2);
        assert!(view["default_channel"]["dwell_remaining_secs"].as_u64().unwrap() > 0);
        assert_eq!(view["default_channel"]["degrade_streak"], 0);
        assert_eq!(view["default_channel"]["pinned_node_id"], "jp1");
        assert_eq!(view["default_channel"]["cooldown_count"], 1);
        assert_eq!(view["rules_updated_at"], 123456);
        assert_eq!(view["rules_sets"].as_array().unwrap().len(), 5);
        // Changing regions so pinned node leaves the pool clears the pin.
        let mut cache = Cache::new();
        cache.insert(
            "s1".into(),
            subscription::CacheEntry {
                nodes: core.active.nodes.clone(),
                userinfo: None,
                refreshed: t,
                url_hash: None,
            },
        );
        store.save(CACHE, &cache)?;
        c.default_channel.selected_regions = vec!["HK".into()];
        core.apply(c).await?;
        assert_eq!(core.selector.pinned, None);
        let saved: Selector = store.load(SELECTED)?;
        assert_eq!(saved.pinned, None);
        Ok(())
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn region_switch_reselects_without_restarting_default_engine() -> Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let mut core = VoboCore::new(store.clone(), MockEngine::default(), Topology::MultiProcess)?;
        let mk = |id: &str, name: &str, region: &str| ProxyNode {
            id: id.into(),
            subscription_id: "s1".into(),
            name: name.into(),
            region: region.into(),
            region_name: region.into(),
            protocol: "vless".into(),
            params: serde_json::from_value(serde_json::json!({"server":"example.com","port":443}))
                .unwrap(),
            ..Default::default()
        };
        let nodes = vec![
            mk("hk1", "HK-1", "HK"),
            mk("jp1", "JP-1", "JP"),
            mk("us1", "US-1", "US"),
        ];
        store.save(
            CACHE,
            &Cache::from([(
                "s1".into(),
                subscription::CacheEntry {
                    nodes: nodes.clone(),
                    userinfo: None,
                    refreshed: now(),
                    url_hash: None,
                },
            )]),
        )?;
        let mut c = CoreConfig::default();
        c.default_channel.enabled = true;
        c.subscriptions.push(SubscriptionSource {
            id: "s1".into(),
            enabled: true,
            ..Default::default()
        });
        core.apply(c.clone()).await?;
        core.start().await?;
        let sock = core.units[0].endpoint.clone();
        let ul = tokio::net::UnixListener::bind(&sock)?;
        let recorded = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let recorded_bg = recorded.clone();
        let server = tokio::spawn(async move {
            while let Ok((mut s, _)) = ul.accept().await {
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                if req.starts_with("PUT /proxies/default ")
                    && let Some((_, body)) = req.split_once("\r\n\r\n")
                {
                    recorded_bg.lock().unwrap().push(body.to_string());
                    let _ = s
                        .write_all(b"HTTP/1.1 204 No Content\r\nContent-Length: 0\r\n\r\n")
                        .await;
                } else {
                    let body = r#"{"connections":[]}"#;
                    let _ = s
                        .write_all(
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                                body.len()
                            )
                            .as_bytes(),
                        )
                        .await;
                }
            }
        });
        let cached = Samples::from([("hk1".into(), 700), ("jp1".into(), 450)]);
        core.active.samples = cached.clone();
        core.choose(
            &Controller::from(&core.units[0]),
            now(),
            vec![],
            cached,
            SampleBand::Full,
        )
        .await?;
        assert_eq!(
            core.status.default_channel.current_node.as_deref(),
            Some("jp1")
        );
        core.engine.events.clear();
        recorded.lock().unwrap().clear();
        core.next_sample = u64::MAX;

        // Switching to a region with a cached sample updates immediately without restarting mihomo.
        c.default_channel.selected_regions = vec!["HK".into()];
        core.apply(c.clone()).await?;
        assert!(core.engine.events.is_empty());
        assert_eq!(core.status.default_channel.current_node.as_deref(), Some("hk1"));
        assert!(!core.status.default_channel.locked);
        assert_eq!(core.status.default_channel.latency_ms, Some(700));
        assert_eq!(core.next_sample, u64::MAX);

        // Switching to a region whose candidate has not been sampled yet queues a probe.
        c.default_channel.selected_regions = vec!["US".into()];
        c.default_channel.empty_region_policy = EmptyRegionPolicy::StrictLock;
        core.apply(c.clone()).await?;
        assert!(core.engine.events.is_empty());
        assert!(core.status.default_channel.locked);
        assert_eq!(core.status.default_channel.locked_reason, None);
        assert_eq!(core.next_sample, 0);

        // StrictLock on an empty region immediately selects REJECT without restarting mihomo.
        c.default_channel.selected_regions = vec!["SG".into()];
        core.apply(c.clone()).await?;
        assert!(core.engine.events.is_empty());
        assert!(core.status.default_channel.locked);
        assert_eq!(
            core.status.default_channel.locked_reason,
            Some(DiagnosticLayer::Transit)
        );
        assert_eq!(
            *recorded.lock().unwrap(),
            vec![
                r#"{"name":"hk1"}"#,
                r#"{"name":"REJECT"}"#,
                r#"{"name":"REJECT"}"#
            ]
        );

        // Returning to Any unlocks immediately from cached samples without restarting.
        c.default_channel.selected_regions = vec![];
        core.apply(c).await?;
        assert!(core.engine.events.is_empty());
        assert!(!core.status.default_channel.locked);
        assert_eq!(core.status.default_channel.current_node.as_deref(), Some("jp1"));
        server.abort();
        Ok(())
    }

    #[test]
    fn humanize_flows_maps_internal_ids_and_dedups_channels() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let mut core = VoboCore::new(store, MockEngine::default(), Topology::MultiProcess)?;
        let node_id = "n".to_string() + &"a".repeat(64);
        core.active.nodes.push(ProxyNode {
            id: node_id.clone(),
            name: "SG-01".into(),
            ..Default::default()
        });
        core.active.config.residential_channels.push(ResidentialChannelConfig {
            id: "res-us-1".into(),
            name: "Home US".into(),
            ..Default::default()
        });
        let mut flows = vec![
            FlowEntry {
                id: "1".into(),
                chains: vec![node_id.clone(), "default".into()],
                ..Default::default()
            },
            FlowEntry {
                id: "2".into(),
                chains: vec![
                    format!("via-res-us-1-{node_id}"),
                    format!("chain-res-us-1-{node_id}"),
                    "data-res-us-1".into(),
                ],
                ..Default::default()
            },
            FlowEntry {
                id: "3".into(),
                chains: vec!["chain-res-us-1-exit".into(), "probe-res-us-1".into()],
                ..Default::default()
            },
            FlowEntry {
                id: "4".into(),
                chains: vec!["DIRECT".into()],
                ..Default::default()
            },
        ];
        core.humanize_flows(&mut flows);
        assert_eq!(flows[0].chains, vec!["SG-01", "default"]);
        assert_eq!(flows[1].chains, vec!["SG-01", "Home US"]);
        assert_eq!(flows[2].chains, vec!["Home US"]);
        assert_eq!(flows[3].chains, vec!["DIRECT"]);
        Ok(())
    }

    #[tokio::test]
    async fn install_rules_rejects_when_stopped() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let mut core = VoboCore::new(store.clone(), MockEngine::default(), Topology::MultiProcess)?;
        let files = |tag: &[u8]| -> Result<tempfile::TempDir> {
            let dir = tempfile::tempdir_in(tmp.path())?;
            for name in crate::rules::SETS {
                std::fs::write(dir.path().join(format!("{name}.mrs")), tag)?;
            }
            Ok(dir)
        };
        let old = files(b"old")?;
        core.compiler.rule_dir = Some(old.path().to_owned());
        let mut config = CoreConfig::default();
        config.default_channel.enabled = true;
        core.apply(config).await?;
        assert!(!core.started);
        assert!(core.execute(CoreCommand::UpdateRules).await.is_err());
        assert!(core.install_rules(files(b"new")?).await.is_err());
        assert!(!core.started);
        assert!(core.engine.active.is_empty());
        assert!(
            store
                .load::<Option<uuid::Uuid>>(crate::rules::CURRENT)?
                .is_none()
        );
        Ok(())
    }

    #[tokio::test]
    async fn install_rules_preserves_residential_unit_on_sample_reorder() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let mut core = VoboCore::new(store.clone(), MockEngine::default(), Topology::MultiProcess)?;
        let files = |tag: &[u8]| -> Result<tempfile::TempDir> {
            let dir = tempfile::tempdir_in(tmp.path())?;
            for name in crate::rules::SETS {
                std::fs::write(dir.path().join(format!("{name}.mrs")), tag)?;
            }
            Ok(dir)
        };
        let old = files(b"old")?;
        core.compiler.rule_dir = Some(old.path().to_owned());
        let nodes = vec![
            ProxyNode {
                id: "n1".into(),
                subscription_id: "s".into(),
                protocol: "socks5".into(),
                name: "HK 1".into(),
                region: "HK".into(),
                ..Default::default()
            },
            ProxyNode {
                id: "n2".into(),
                subscription_id: "s".into(),
                protocol: "socks5".into(),
                name: "JP 1".into(),
                region: "JP".into(),
                ..Default::default()
            },
        ];
        store.save(
            CACHE,
            &subscription::Cache::from([(
                "s".into(),
                subscription::CacheEntry {
                    nodes,
                    ..Default::default()
                },
            )]),
        )?;
        let mut c = CoreConfig::default();
        c.default_channel.enabled = true;
        c.subscriptions.push(SubscriptionSource {
            id: "s".into(),
            enabled: true,
            ..Default::default()
        });
        c.exits.push(ResidentialExit {
            id: "exit".into(),
            server: "example.com".into(),
            port: 443,
            ..Default::default()
        });
        c.residential_channels.push(ResidentialChannelConfig {
            id: "home".into(),
            exit_id: "exit".into(),
            enabled: true,
            top_k_candidates: 1,
            ..Default::default()
        });
        core.apply(c).await?;
        core.start().await?;
        core.active.samples.insert("n1".into(), 50);
        core.active.samples.insert("n2".into(), 200);
        core.publish(core.active.clone()).await?;
        if let Some(ch) = core.status.residential_channels.iter_mut().find(|r| r.id == "home") {
            ch.locked = false;
        }
        core.checks.insert("home".into(), (now() + 60, Some("chain-home-n1".into()), None));
        core.active.samples.insert("n1".into(), 200);
        core.active.samples.insert("n2".into(), 50);
        let before_home = core.engine.active["home"].clone();
        core.engine.events.clear();

        core.install_rules(files(b"new")?).await?;
        assert_eq!(core.engine.active["home"], before_home);
        assert!(core.engine.events.iter().all(|e| e.ends_with(":default")));
        assert!(
            !core
                .status
                .residential_channels
                .iter()
                .find(|r| r.id == "home")
                .unwrap()
                .locked
        );
        assert!(core.checks.contains_key("home"));

        // Direct residential-only MultiProcess without a default unit commits without touching home.
        let mut res_only = core.active.config.clone();
        res_only.default_channel.enabled = false;
        res_only.residential_channels[0].transit = Transit::Direct;
        core.apply(res_only).await?;
        let home_direct = core.engine.active["home"].clone();
        core.engine.events.clear();
        core.install_rules(files(b"newest")?).await?;
        assert!(core.engine.events.is_empty());
        assert_eq!(core.engine.active["home"], home_direct);
        Ok(())
    }
}
