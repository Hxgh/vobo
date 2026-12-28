use crate::{
    rules,
    selector::{Samples, Selector, pool},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::IpAddr,
    path::Path,
};
use uuid::Uuid;
use vobo_proto::*;
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Topology {
    MultiProcess,
    SingleInstance,
}
#[derive(Clone, PartialEq)]
pub struct Probe {
    pub id: String,
    pub port: u16,
    pub auth: Auth,
    pub chains: BTreeMap<String, Option<String>>,
    pub expected: Option<IpAddr>,
    pub interval: u64,
}
#[derive(Clone, PartialEq)]
pub struct ChannelUnit {
    pub id: String,
    pub yaml: String,
    pub endpoint: String,
    pub secret: String,
    pub probes: Vec<Probe>,
    pub sockets: Vec<std::net::SocketAddr>,
}
#[derive(Clone, Debug, PartialEq, Eq, Default)]
enum DnsPolicy {
    #[default]
    DirectDomestic,
    DefaultSmart,
    DefaultGlobal,
    ResidentialExclusive(String),
}
#[derive(Default)]
struct Parts {
    listeners: Vec<Value>,
    groups: Vec<Value>,
    nodes: Vec<Value>,
    rules: Vec<String>,
    probes: Vec<Probe>,
    access: Option<(Vec<String>, Option<Auth>)>,
    dns_policy: DnsPolicy,
}
pub struct Compiler {
    seed: Uuid,
    root: std::path::PathBuf,
    pub topology: Topology,
    pub(crate) rule_dir: Option<std::path::PathBuf>,
}
fn check(
    ports: &mut BTreeSet<u16>,
    host: &str,
    port: u16,
    lan: bool,
    auth: Option<&Auth>,
    allowed: &[String],
) -> Result<()> {
    ensure!(port > 0 && ports.insert(port), "port conflict");
    ensure!(
        lan || host.parse::<IpAddr>()?.is_loopback(),
        "external binding requires LAN"
    );
    for cidr in allowed {
        cidr.parse::<ipnet::IpNet>()?;
    }
    ensure!(
        host.parse::<IpAddr>()?.is_loopback() || auth.is_some() || !allowed.is_empty(),
        "LAN authentication or whitelist required"
    );
    if let Some(a) = auth {
        ensure!(
            !a.username.trim().is_empty()
                && !a.password.trim().is_empty()
                && !a.username.contains(':'),
            "invalid auth"
        );
    }
    Ok(())
}
fn listener(name: &str, host: &str, port: u16, auth: Option<&Auth>, proxy: Option<&str>) -> Value {
    let mut l = json!({"name":name,"type":"mixed","listen":host,"port":port,"udp":false});
    if let Some(a) = auth {
        l["users"] = json!([a]);
    }
    if let Some(p) = proxy {
        l["proxy"] = json!(p);
    }
    l
}
fn node(n: &ProxyNode, name: &str) -> Result<Value> {
    let mut v = json!(n.params);
    ensure!(
        matches!(
            n.protocol.as_str(),
            "http" | "ss" | "socks5" | "vmess" | "vless" | "hysteria2" | "trojan"
        ),
        "invalid upstream"
    );
    v.as_object_mut().unwrap().remove("dialer-proxy");
    v["type"] = json!(n.protocol);
    v["name"] = json!(name);
    Ok(v)
}
fn group(name: &str, items: impl Iterator<Item = String>) -> Value {
    let choices: Vec<_> = std::iter::once("REJECT".to_string()).chain(items).collect();
    json!({"name":name,"type":"select","proxies":choices})
}
impl Compiler {
    pub fn new(root: &Path, topology: Topology) -> Self {
        Self {
            seed: Uuid::new_v4(),
            root: root.into(),
            topology,
            rule_dir: None,
        }
    }
    pub fn set_rule_dir(&mut self, dir: std::path::PathBuf) {
        self.rule_dir = Some(dir);
    }
    fn token(&self, key: &str) -> String {
        format!("{:x}", Sha256::digest(format!("{}{key}", self.seed)))
    }
    fn render(&self, id: &str, p: Parts) -> Result<ChannelUnit> {
        let secret = self.token(&format!("controller:{id}"));
        let tag = &self.token(&format!("path:{id}"))[..12];
        let (key, endpoint) = if cfg!(windows) {
            ("external-controller-pipe", format!(r"\\.\pipe\vobo-{tag}"))
        } else {
            let path = std::path::absolute(self.root.join(format!("{tag}.sock")))?;
            let path = path
                .to_str()
                .context("controller socket path must be UTF-8")?;
            ensure!(
                path.len() < 104,
                "controller socket path too long: {} bytes (maximum 103)",
                path.len()
            );
            ("external-controller-unix", path.to_owned())
        };
        let mut sockets = vec![];
        for l in &p.listeners {
            sockets.push(std::net::SocketAddr::new(
                l["listen"].as_str().unwrap().parse()?,
                l["port"].as_u64().unwrap() as u16,
            ));
        }
        let mut config = json!({(key):endpoint,"secret":secret,"mode":"rule","profile":{"store-selected":false},"unified-delay":false,"listeners":p.listeners,"proxy-groups":p.groups,"proxies":p.nodes,"rules":p.rules,"find-process-mode":"off","geo-auto-update":false});
        config["skip-auth-prefixes"] = json!([]);
        let has_rule_providers = id == "default" && p.rules.iter().any(|r| r.starts_with("RULE-SET,"));
        if has_rule_providers {
            config["rule-providers"] =
                rules::providers(self.rule_dir.as_deref().context("missing rule directory")?)?;
        }
        if self.topology == Topology::SingleInstance {
            // Restrict implicit GLOBAL group so bare transit nodes or DIRECT cannot be selected.
            let mut groups = p.groups;
            groups.push(json!({"name": "GLOBAL", "type": "select", "proxies": ["REJECT"]}));
            config["proxy-groups"] = json!(groups);
            // VpnService owns routes. Go injects its duplicate of the established fd.
            config["ipv6"] = json!(true);
            config["tun"] = json!({
                "enable": true, "stack": "gvisor", "mtu": 1500,
                "auto-route": false, "auto-detect-interface": false,
                "disable-icmp-forwarding": true,
                "dns-hijack": ["any:53"], "inet6-address": ["fd19:19::1/126"]
            });
            let domestic_doh = json!([
                "https://223.5.5.5/dns-query",
                "https://doh.pub/dns-query"
            ]);
            let mut dns = json!({
                "enable": true,
                "ipv6": true,
                "enhanced-mode": "redir-host",
                "default-nameserver": ["223.5.5.5", "119.29.29.29"],
                "proxy-server-nameserver": domestic_doh
            });
            match &p.dns_policy {
                DnsPolicy::DefaultSmart => {
                    dns["direct-nameserver"] = domestic_doh.clone();
                    dns["nameserver"] = json!([
                        "https://1.1.1.1/dns-query#default",
                        "https://dns.google/dns-query#default"
                    ]);
                    if has_rule_providers {
                        dns["nameserver-policy"] = json!({
                            "rule-set:geosite-private,geosite-cn": domestic_doh
                        });
                    }
                }
                DnsPolicy::DefaultGlobal => {
                    dns["direct-nameserver"] = domestic_doh;
                    dns["nameserver"] = json!([
                        "https://1.1.1.1/dns-query#default",
                        "https://dns.google/dns-query#default"
                    ]);
                }
                DnsPolicy::DirectDomestic => {
                    dns["direct-nameserver"] = domestic_doh.clone();
                    dns["nameserver"] = domestic_doh;
                }
                DnsPolicy::ResidentialExclusive(group_name) => {
                    // IP-literal DoH bound strictly to the residential data group:
                    // avoids circular DNS bootstrap and guarantees zero domestic/direct DNS leaks.
                    dns["nameserver"] = json!([
                        format!("https://1.1.1.1/dns-query#{group_name}"),
                        format!("https://8.8.8.8/dns-query#{group_name}")
                    ]);
                }
            }
            config["dns"] = dns;
            config["sniffer"] = json!({
                "enable": true, "force-dns-mapping": true, "parse-pure-ip": true,
                "override-destination": false,
                "sniff": {"HTTP":{"ports":[80,8080]}, "TLS":{"ports":[443,8443]}, "QUIC":{"ports":[443]}}
            });
        }
        if let Some((mut ips, auth)) = p.access {
            config["allow-lan"] = json!(true);
            if !ips.is_empty() {
                ips.extend(["127.0.0.0/8".into(), "::1/128".into()]);
                config["lan-allowed-ips"] = json!(ips);
            }
            if let Some(a) = auth {
                config["authentication"] = json!([format!("{}:{}", a.username, a.password)]);
            }
        }
        Ok(ChannelUnit {
            id: id.into(),
            yaml: serde_yaml_ng::to_string(&config)?,
            endpoint,
            secret,
            probes: p.probes,
            sockets,
        })
    }
    pub fn compile(
        &self,
        c: &CoreConfig,
        nodes: &[ProxyNode],
        samples: &Samples,
    ) -> Result<Vec<ChannelUnit>> {
        let single = self.topology == Topology::SingleInstance;
        let d = &c.default_channel;
        let mut ports = BTreeSet::new();
        check(
            &mut ports,
            &d.listen_host,
            d.port,
            d.allow_lan,
            d.auth.as_ref(),
            &d.allowed_ips,
        )?;
        let mut ids = BTreeSet::new();
        for ch in &c.residential_channels {
            ensure!(
                ch.android_app_packages.is_empty(),
                "per-app routing is not supported yet"
            );
            ensure!(
                !ch.id.is_empty()
                    && ch.id != "default"
                    && ch
                        .id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
                    && ids.insert(&ch.id),
                "invalid channel id"
            );
            check(
                &mut ports,
                &ch.listen_host,
                ch.port,
                ch.allow_lan,
                ch.auth.as_ref(),
                &ch.allowed_ips,
            )?;
            ensure!(
                (1..=16).contains(&ch.top_k_candidates) && ch.ip_check_interval_secs > 0,
                "invalid probe policy"
            );
        }
        ensure!(
            !c.policy.latency_thresholds_ms.is_empty(),
            "latency tiers must not be empty"
        );
        ensure!(
            c.policy
                .latency_thresholds_ms
                .windows(2)
                .all(|w| w[0] < w[1]),
            "latency tiers must be strictly increasing"
        );
        ensure!(
            c.policy.sample_interval_secs >= 10 && c.policy.sample_interval_secs <= 3600,
            "invalid sample interval"
        );
        ensure!(
            c.policy.degrade_confirm_count >= 1,
            "invalid degrade confirmation count"
        );
        ensure!(
            c.policy.circuit_breaker_base_secs >= 10,
            "invalid circuit breaker base"
        );
        ensure!(
            c.policy.max_multiplier.is_finite() && c.policy.max_multiplier > 0.0,
            "invalid max multiplier"
        );
        let enabled_residential: Vec<_> = c
            .residential_channels
            .iter()
            .filter(|ch| ch.enabled)
            .collect();
        if single {
            ensure!(
                usize::from(d.enabled) + enabled_residential.len() <= 1,
                "single-instance VPN allows at most one active exit"
            );
        }
        let dns_policy = if d.enabled {
            match d.mode {
                Mode::Smart => DnsPolicy::DefaultSmart,
                Mode::Global => DnsPolicy::DefaultGlobal,
                Mode::Direct => DnsPolicy::DirectDomestic,
            }
        } else if single && enabled_residential.len() == 1 {
            DnsPolicy::ResidentialExclusive(rules::data(&enabled_residential[0].id))
        } else {
            DnsPolicy::DirectDomestic
        };
        let mut main = Parts {
            rules: rules::table(c, single, d.enabled && self.rule_dir.is_some())?,
            dns_policy,
            ..Default::default()
        };
        let mut units = vec![];
        if d.enabled {
            if !d.listen_host.parse::<IpAddr>()?.is_loopback() {
                main.access = Some((d.allowed_ips.clone(), d.auth.clone()));
            }
            // No forced proxy in rule mode: it would bypass the custom routing table.
            main.listeners.push(listener(
                "main",
                &d.listen_host,
                d.port,
                if main.access.is_some() {
                    None
                } else {
                    d.auth.as_ref()
                },
                if single {
                    None
                } else {
                    match d.mode {
                        Mode::Smart => None,
                        Mode::Global => Some("default"),
                        Mode::Direct => Some("DIRECT"),
                    }
                },
            ));
        }
        let mut shared: BTreeMap<_, _> = if !single || d.enabled {
            pool(c, nodes, None, false)
                .into_iter()
                .map(|n| (&n.id, n))
                .collect()
        } else {
            BTreeMap::new()
        };
        // Keep the executable group region-agnostic; Rust enforces selected_regions and StrictLock.
        // In single-instance residential-exclusive mode, do not emit a default proxy group at all.
        if !single || d.enabled {
            main.groups.push(group(
                "default",
                pool(c, nodes, None, false).iter().map(|n| n.id.clone()),
            ));
        }
        for ch in c.residential_channels.iter().filter(|ch| ch.enabled) {
            let exit = c
                .exits
                .iter()
                .find(|e| e.id == ch.exit_id)
                .context("missing residential exit")?;
            ensure!(!exit.server.is_empty() && exit.port > 0, "invalid exit");
            let id = &ch.id;
            let data = rules::data(id);
            let probe = format!("probe-{id}");
            // Stable assignment prevents toggling a sibling from moving this listener.
            let digest = Sha256::digest(id.as_bytes());
            let base = 20000 + u16::from_be_bytes([digest[0], digest[1]]) % 45000;
            let port = (base..=65535)
                .chain(20000..base)
                .find(|port| ports.insert(*port))
                .context("no free probe ports")?;
            let auth = Auth {
                username: "probe".into(),
                password: self.token(&probe),
            };
            let mut part = Parts {
                rules: vec![format!("MATCH,{data}")],
                ..Default::default()
            };
            // v1.19.35 only filters sources when mixed inherits the global auth store.
            if !ch.listen_host.parse::<IpAddr>()?.is_loopback() {
                part.access = Some((ch.allowed_ips.clone(), ch.auth.clone()));
            }
            part.listeners.push(listener(
                &data,
                &ch.listen_host,
                ch.port,
                if part.access.is_some() {
                    None
                } else {
                    ch.auth.as_ref()
                },
                Some(&data),
            ));
            part.listeners.push(listener(
                &probe,
                "127.0.0.1",
                port,
                Some(&auth),
                Some(&probe),
            ));
            let candidates = pool(c, nodes, Some(&ch.transit), true);
            shared.extend(candidates.iter().map(|n| (&n.id, *n)));
            let mut hops: Vec<_> = Selector::default()
                .rank(candidates, samples, &c.policy, 0)
                .into_iter()
                .take(ch.top_k_candidates)
                .map(Some)
                .collect();
            if ch.transit == Transit::Direct {
                hops.push(None);
            }
            hops.sort_by_key(|n| n.map(|n| &n.id));
            let mut chains = BTreeMap::new();
            for hop in hops {
                let name = format!("chain-{id}-{}", hop.map_or("exit", |n| &n.id));
                let mut v = json!(exit.params);
                v.as_object_mut().unwrap().remove("dialer-proxy");
                v["name"] = json!(name);
                v["server"] = json!(exit.server);
                v["port"] = json!(exit.port);
                v["type"] = json!(exit.protocol);
                if exit.protocol == Protocol::Https {
                    v["type"] = json!("http");
                    v["tls"] = json!(true);
                }
                if let Some(a) = &exit.auth {
                    match exit.protocol {
                        Protocol::Vless => v["uuid"] = json!(a.username),
                        Protocol::Http | Protocol::Https | Protocol::Socks5 => {
                            v["username"] = json!(a.username);
                            v["password"] = json!(a.password)
                        }
                        _ => v["password"] = json!(a.password),
                    }
                }
                if let Some(n) = hop {
                    let alias = format!("via-{id}-{}", n.id);
                    part.nodes.push(node(n, &alias)?);
                    v["dialer-proxy"] = json!(alias);
                }
                part.nodes.push(v);
                chains.insert(name, hop.map(|n| n.id.clone()));
            }
            for g in [&data, &probe] {
                part.groups.push(group(g, chains.keys().cloned()));
            }
            part.probes.push(Probe {
                id: id.clone(),
                port,
                auth,
                chains,
                expected: exit.expected_ip,
                interval: ch.ip_check_interval_secs,
            });
            if single {
                // Single-instance Android has one process-wide ACL and authentication store.
                if let Some(access) = part.access {
                    ensure!(
                        main.access.as_ref().is_none_or(|a| a == &access),
                        "single instance requires identical LAN policies"
                    );
                    main.access = Some(access);
                }
                main.listeners.extend(part.listeners);
                main.groups.extend(part.groups);
                main.nodes.extend(part.nodes);
                main.probes.extend(part.probes);
            } else {
                if c.rules
                    .iter()
                    .any(|r| r.enabled && r.target == RuleTarget::Residential(id.clone()))
                {
                    let host = local_host(&ch.listen_host);
                    let mut bridge = json!({"type":"socks5","name":format!("bridge-{id}"),"server":host,"port":ch.port});
                    if let Some(a) = &ch.auth {
                        bridge["username"] = json!(a.username);
                        bridge["password"] = json!(a.password);
                    }
                    main.nodes.push(bridge);
                }
                units.push(self.render(id, part)?);
            }
        }
        let sampler = c
            .residential_channels
            .iter()
            .any(|ch| ch.enabled && ch.transit != Transit::Direct);
        if d.enabled || sampler || single && !main.probes.is_empty() {
            for n in shared.values() {
                main.nodes.push(node(n, &n.id)?);
            }
            if main.access.as_ref().is_some_and(|(_, a)| a.is_some()) {
                for l in &mut main.listeners {
                    if l["listen"]
                        .as_str()
                        .unwrap()
                        .parse::<IpAddr>()?
                        .is_loopback()
                        && l["users"].is_null()
                    {
                        l["users"] = json!([]);
                    }
                }
            }
            units.insert(0, self.render("default", main)?);
        }
        Ok(units)
    }
}
pub fn local_host(host: &str) -> &str {
    match host {
        "0.0.0.0" => "127.0.0.1",
        "::" => "::1",
        h => h,
    }
}
