use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, net::IpAddr};
pub type Params = BTreeMap<String, serde_json::Value>;
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
    #[default]
    Socks5,
    Http,
    Https,
    Hysteria2,
    Ss,
    Trojan,
    Vless,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FallbackPolicy {
    #[default]
    DefaultProxy,
    Direct,
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    #[default]
    Smart,
    Global,
    Direct,
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmptyRegionPolicy {
    #[default]
    FallbackAll,
    StrictLock,
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transit {
    #[default]
    FollowDefault,
    Direct,
    SelectedSubscriptions {
        subscription_ids: Vec<String>,
        regions: Vec<String>,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchType {
    #[default]
    DomainSuffix,
    Domain,
    DomainKeyword,
    IpCidr,
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleTarget {
    #[default]
    Direct,
    DefaultProxy,
    Residential(String),
    Reject,
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticLayer {
    #[default]
    Network,
    Dns,
    Subscription,
    Transit,
    Residential,
    IpDrift,
    Engine,
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    #[default]
    Stopped,
    Starting,
    Running,
    Degraded,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Auth {
    pub username: String,
    pub password: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SubscriptionUserinfo {
    pub upload: u64,
    pub download: u64,
    pub total: u64,
    pub expire: Option<u64>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SubscriptionSource {
    pub id: String,
    pub name: String,
    pub url: String,
    pub enabled: bool,
    pub priority: u32,
    pub node_count: usize,
    pub userinfo: Option<SubscriptionUserinfo>,
    pub last_refresh: Option<u64>,
    /// Zero disables automatic subscription refresh.
    #[serde(default = "subscription_interval")]
    pub update_interval_secs: u64,
}
fn subscription_interval() -> u64 {
    43200
}
impl Default for SubscriptionSource {
    fn default() -> Self {
        Self {
            id: Default::default(),
            name: Default::default(),
            url: Default::default(),
            enabled: true,
            priority: Default::default(),
            node_count: Default::default(),
            userinfo: Default::default(),
            last_refresh: Default::default(),
            update_interval_secs: subscription_interval(),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProxyNode {
    pub id: String,
    pub subscription_id: String,
    pub protocol: String,
    pub name: String,
    pub region: String,
    pub region_name: String,
    pub multiplier: f64,
    pub info: bool,
    pub transport: String,
    pub params: Params,
}
impl Default for ProxyNode {
    fn default() -> Self {
        Self {
            id: Default::default(),
            subscription_id: Default::default(),
            protocol: Default::default(),
            name: Default::default(),
            region: Default::default(),
            region_name: Default::default(),
            multiplier: 1.0,
            info: Default::default(),
            transport: Default::default(),
            params: Default::default(),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ResidentialExit {
    pub id: String,
    pub name: String,
    pub protocol: Protocol,
    pub server: String,
    pub port: u16,
    pub auth: Option<Auth>,
    pub params: Params,
    pub expected_ip: Option<IpAddr>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DefaultChannelConfig {
    pub enabled: bool,
    pub listen_host: String,
    pub allow_lan: bool,
    #[serde(default)]
    pub allowed_ips: Vec<String>,
    pub auth: Option<Auth>,
    pub port: u16,
    pub mode: Mode,
    #[serde(default)]
    pub fallback_policy: FallbackPolicy,
    /// Zero disables automatic rule updates.
    #[serde(default = "rule_interval")]
    pub rule_update_interval_secs: u64,
    pub take_system_proxy: bool,
    pub active_subscription_id: Option<String>,
    pub auto_fallback_subscriptions: bool,
    pub selected_regions: Vec<String>,
    pub empty_region_policy: EmptyRegionPolicy,
}
fn rule_interval() -> u64 {
    86400
}
impl Default for DefaultChannelConfig {
    fn default() -> Self {
        Self {
            enabled: Default::default(),
            listen_host: "127.0.0.1".into(),
            allow_lan: Default::default(),
            allowed_ips: vec![],
            auth: Default::default(),
            port: 7890,
            mode: Default::default(),
            fallback_policy: FallbackPolicy::default(),
            rule_update_interval_secs: rule_interval(),
            take_system_proxy: Default::default(),
            active_subscription_id: Default::default(),
            auto_fallback_subscriptions: true,
            selected_regions: Default::default(),
            empty_region_policy: Default::default(),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResidentialChannelConfig {
    pub enabled: bool,
    pub listen_host: String,
    pub allow_lan: bool,
    #[serde(default)]
    pub allowed_ips: Vec<String>,
    pub auth: Option<Auth>,
    pub id: String,
    pub name: String,
    pub exit_id: String,
    pub port: u16,
    pub transit: Transit,
    pub top_k_candidates: usize,
    pub ip_check_interval_secs: u64,
    pub android_app_packages: Vec<String>,
}
impl Default for ResidentialChannelConfig {
    fn default() -> Self {
        Self {
            enabled: Default::default(),
            listen_host: "127.0.0.1".into(),
            allow_lan: Default::default(),
            allowed_ips: vec![],
            auth: Default::default(),
            id: Default::default(),
            name: Default::default(),
            exit_id: Default::default(),
            port: 7898,
            transit: Default::default(),
            top_k_candidates: 4,
            ip_check_interval_secs: 30,
            android_app_packages: Default::default(),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CustomRule {
    pub id: String,
    pub enabled: bool,
    pub match_type: MatchType,
    pub pattern: String,
    pub target: RuleTarget,
    pub remark: String,
}
impl Default for CustomRule {
    fn default() -> Self {
        Self {
            id: Default::default(),
            enabled: true,
            match_type: Default::default(),
            pattern: Default::default(),
            target: Default::default(),
            remark: Default::default(),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefreshRoute {
    #[default]
    ProxyFirst,
    DirectFirst,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SelectionPolicy {
    pub latency_thresholds_ms: Vec<u32>,
    pub degrade_confirm_count: u32,
    pub min_dwell_secs: u64,
    pub circuit_breaker_base_secs: u64,
    /// Base cadence for candidate sampling, not the residential exit IP check.
    #[serde(default = "default_sample_interval")]
    pub sample_interval_secs: u64,
    #[serde(default)]
    pub refresh_route: RefreshRoute,
    pub exclude_info_nodes: bool,
    pub max_multiplier: f64,
    pub excluded_transit_transports: Vec<String>,
    pub allowed_protocols: Vec<String>,
    pub excluded_protocols: Vec<String>,
}
fn default_sample_interval() -> u64 {
    60
}
impl Default for SelectionPolicy {
    fn default() -> Self {
        Self {
            latency_thresholds_ms: vec![300, 600, 1200],
            degrade_confirm_count: 2,
            min_dwell_secs: 300,
            circuit_breaker_base_secs: 120,
            sample_interval_secs: default_sample_interval(),
            refresh_route: RefreshRoute::default(),
            exclude_info_nodes: true,
            max_multiplier: 1.5,
            excluded_transit_transports: vec!["ws".into()],
            allowed_protocols: Default::default(),
            excluded_protocols: Default::default(),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CoreConfig {
    pub subscriptions: Vec<SubscriptionSource>,
    pub exits: Vec<ResidentialExit>,
    pub default_channel: DefaultChannelConfig,
    pub residential_channels: Vec<ResidentialChannelConfig>,
    pub rules: Vec<CustomRule>,
    pub policy: SelectionPolicy,
}

/// Reserved for Android package attribution. Not accepted as a CoreConfig
/// field until the host can reliably resolve a flow's owning UID.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AndroidAppRoute {
    pub package: String,
    pub residential_id: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct RegionCount {
    pub code: String,
    pub name: String,
    pub count: usize,
    /// Lowest measured latency among ready nodes in this region.
    pub best_latency_ms: Option<u32>,
}
/// Credential-free view of one default-channel candidate.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct NodeInfo {
    pub id: String,
    pub subscription_id: String,
    pub name: String,
    pub region: String,
    pub region_name: String,
    pub protocol: String,
    pub multiplier: f64,
    pub latency_ms: Option<u32>,
    pub tier: Option<usize>,
    pub cooldown_remaining_secs: u64,
    pub selected: bool,
    pub pinned: bool,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DiagnosticIssue {
    pub layer: DiagnosticLayer,
    pub action: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ChannelStatus {
    pub id: String,
    pub running: bool,
    pub locked: bool,
    pub locked_reason: Option<DiagnosticLayer>,
    pub current_node: Option<String>,
    pub exit_ip: Option<IpAddr>,
    pub latency_ms: Option<u32>,
}
impl Default for ChannelStatus {
    fn default() -> Self {
        Self {
            id: Default::default(),
            running: Default::default(),
            locked: true,
            locked_reason: Default::default(),
            current_node: Default::default(),
            exit_ip: Default::default(),
            latency_ms: Default::default(),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "id", rename_all = "snake_case")]
pub enum VpnExit {
    Default,
    Residential(String),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VpnPhase {
    #[default]
    Disconnected,
    Switching,
    Verifying,
    Connected,
    Blocked,
}
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct VpnStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<VpnExit>,
    pub phase: VpnPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locked_reason: Option<DiagnosticLayer>,
}
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SystemProxyStatus {
    pub active: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CoreStatus {
    pub state: RunState,
    pub default_channel: ChannelStatus,
    pub residential_channels: Vec<ChannelStatus>,
    pub available_regions: Vec<RegionCount>,
    pub healthy_by_subscription: BTreeMap<String, usize>,
    pub diagnostic: Option<DiagnosticIssue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vpn: Option<VpnStatus>,
    #[serde(default)]
    pub system_proxy: SystemProxyStatus,
    pub version: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct LogEntry {
    pub timestamp: u64,
    pub level: String,
    pub message: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct TrafficSnapshot {
    pub timestamp: u64,
    pub up: u64,
    pub down: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_total: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_total: Option<u64>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ProbeTargetResult {
    pub id: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct FlowEntry {
    pub id: String,
    pub chains: Vec<String>,
    pub upload: u64,
    pub download: u64,
    #[serde(default)]
    pub rule: String,
    #[serde(default, alias = "rulePayload")]
    pub rule_payload: String,
    pub metadata: Params,
}
impl ResidentialChannelConfig {
    pub fn at(index: u16) -> Option<Self> {
        Some(Self {
            port: 7898u16.checked_add(index)?,
            ..Self::default()
        })
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoreCommand {
    Status,
    GetConfig,
    Start,
    Stop,
    ConnectVpn(VpnExit),
    Apply(Box<CoreConfig>),
    Refresh(String),
    Check,
    ConnectivityCheck,
    ExportBundle {
        #[serde(default)]
        passphrase: Option<String>,
    },
    ImportBundle {
        bundle: String,
        #[serde(default)]
        passphrase: Option<String>,
    },
    Flows,
    CloseFlow(String),
    Traffic,
    Logs,
    ClearLogs,
    Nodes,
    PinNode(Option<String>),
    UpdateRules,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoreReply {
    Status(Box<CoreStatus>),
    Config(Box<CoreConfig>),
    Flows(Vec<FlowEntry>),
    Traffic(Vec<TrafficSnapshot>),
    Connectivity(Vec<ProbeTargetResult>),
    Bundle(String),
    Logs(Vec<LogEntry>),
    Nodes(Vec<NodeInfo>),
    Error(String),
}
