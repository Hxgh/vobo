use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{net::IpAddr, sync::Mutex, time::Duration};
use vobo_core::{
    VoboCore, compiler::*, engine::*, healer::*, prober::*, proto::*, selector::Samples, store::*,
};
fn fixture() -> (CoreConfig, Vec<ProxyNode>, Samples) {
    let mut c = CoreConfig::default();
    c.default_channel.enabled = true;
    c.subscriptions.push(SubscriptionSource {
        id: "s".into(),
        ..Default::default()
    });
    c.exits.push(ResidentialExit {
        id: "x".into(),
        server: "192.0.2.1".into(),
        port: 443,
        expected_ip: Some("203.0.113.1".parse().unwrap()),
        ..Default::default()
    });
    c.residential_channels.push(ResidentialChannelConfig {
        enabled: true,
        id: "r".into(),
        exit_id: "x".into(),
        ..Default::default()
    });
    let mut n = vec![];
    let mut s = Samples::new();
    for i in 1..=8 {
        let id = format!("n{i}");
        s.insert(id.clone(), i * 10);
        n.push(ProxyNode {
            id,
            protocol: "socks5".into(),
            params: serde_json::from_value(json!({"server":"example.com","port":443})).unwrap(),
            subscription_id: "s".into(),
            ..Default::default()
        })
    }
    (c, n, s)
}
fn compiler() -> Compiler {
    Compiler::new(std::path::Path::new("."), Topology::MultiProcess)
}
#[test]
fn structural_isolation_and_top_k() -> Result<()> {
    let (c, n, s) = fixture();
    let compiler = compiler();
    let units = compiler.compile(&c, &n, &s)?;
    assert_eq!(units.len(), 2);
    assert!(units == compiler.compile(&c, &n, &s)?);
    let res = &units[1];
    assert!(
        !res.yaml.contains("DIRECT") && !res.yaml.contains("default") && !res.yaml.contains("n5")
    );
    let v: Value = serde_yaml_ng::from_str(&res.yaml)?;
    assert_eq!(v["rules"], json!(["MATCH,data-r"]));
    assert_eq!(v["profile"]["store-selected"], false);
    assert_eq!(v["proxies"].as_array().unwrap().len(), 8);
    for g in v["proxy-groups"].as_array().unwrap() {
        assert_eq!(g["type"], "select");
        assert_eq!(g["proxies"][0], "REJECT");
        assert_eq!(g["proxies"].as_array().unwrap().len(), 5);
    }
    assert_eq!(v["listeners"][1]["listen"], "127.0.0.1");
    assert_eq!(
        v["listeners"][1]["users"][0]["password"],
        res.probes[0].auth.password
    );
    assert_ne!(res.secret, units[0].secret);
    assert!(v["external-controller"].is_null());
    let cold = compiler.compile(&c, &n, &Samples::new())?;
    assert!(cold[1].probes[0].chains.is_empty());
    Ok(())
}
#[test]
fn single_and_bridge_rules() -> Result<()> {
    let (mut c, n, s) = fixture();
    c.rules.push(CustomRule {
        pattern: "example.com".into(),
        target: RuleTarget::Residential("r".into()),
        ..Default::default()
    });
    let mut compiler = compiler();
    let multi = compiler.compile(&c, &n, &s)?;
    assert!(multi[0].yaml.contains("DOMAIN-SUFFIX,example.com,bridge-r"));
    compiler.topology = Topology::SingleInstance;
    let units = compiler.compile(&c, &n, &s)?;
    assert_eq!(units.len(), 1);
    let v: Value = serde_yaml_ng::from_str(&units[0].yaml)?;
    assert_eq!(v["rules"][0], "DOMAIN-SUFFIX,example.com,data-r");
    assert_eq!(v["rules"][1], "DOMAIN-SUFFIX,example.com,REJECT");
    assert_eq!(v["tun"]["mtu"], 1500);
    assert_eq!(v["tun"]["auto-route"], false);
    assert_eq!(v["tun"]["auto-detect-interface"], false);
    assert_eq!(v["dns"]["enhanced-mode"], "redir-host");
    assert_eq!(v["sniffer"]["enable"], true);
    assert_eq!(v["proxy-groups"][1]["proxies"][0], "REJECT");
    for unit in &multi {
        let cfg: Value = serde_yaml_ng::from_str(&unit.yaml)?;
        for key in ["tun", "dns", "sniffer", "ipv6"] {
            assert!(cfg.get(key).is_none());
        }
    }
    compiler.topology = Topology::MultiProcess;
    assert!(compiler.compile(&c, &n, &s)? == multi);
    compiler.topology = Topology::SingleInstance;
    assert_eq!(v["listeners"][1]["proxy"], "data-r");
    assert_eq!(v["listeners"][2]["proxy"], "probe-r");
    c.residential_channels.clear();
    assert!(compiler.compile(&c, &n, &s).is_err());
    Ok(())
}
#[test]
fn android_residential_never_falls_through() -> Result<()> {
    let (mut c, _, _) = fixture();
    c.rules.push(CustomRule {
        pattern: "192.0.2.0/24".into(),
        match_type: MatchType::IpCidr,
        target: RuleTarget::Residential("r".into()),
        ..Default::default()
    });
    let route = AndroidAppRoute {
        package: "com.example.client".into(),
        residential_id: "r".into(),
    };
    for mode in [Mode::Smart, Mode::Direct, Mode::Global] {
        c.default_channel.mode = mode;
        let table = vobo_core::rules::compile(&c, true)?;
        assert_eq!(table[0], "IP-CIDR,192.0.2.0/24,data-r,no-resolve");
        assert_eq!(table[1], "IP-CIDR,192.0.2.0/24,REJECT,no-resolve");
        assert_eq!(table.last().unwrap(), "MATCH,REJECT");
    }
    assert_eq!(
        vobo_core::rules::android_app_rule(&c, &route)?,
        [
            "PROCESS-NAME,com.example.client,data-r",
            "PROCESS-NAME,com.example.client,REJECT"
        ]
    );
    c.residential_channels[0].enabled = false;
    assert_eq!(
        vobo_core::rules::compile(&c, true)?[0],
        "IP-CIDR,192.0.2.0/24,REJECT,no-resolve"
    );
    assert_eq!(
        vobo_core::rules::android_app_rule(&c, &route)?,
        ["PROCESS-NAME,com.example.client,REJECT"]
    );
    c.default_channel.enabled = false;
    assert_eq!(vobo_core::rules::compile(&c, true)?, ["MATCH,REJECT"]);
    Ok(())
}
#[test]
fn android_residential_only_preserves_system_traffic() -> Result<()> {
    let (mut c, n, s) = fixture();
    c.default_channel.enabled = false;
    c.rules.push(CustomRule {
        pattern: "example.com".into(),
        match_type: MatchType::DomainSuffix,
        target: RuleTarget::Residential("r".into()),
        ..Default::default()
    });
    c.rules.push(CustomRule {
        pattern: "blocked.example.com".into(),
        match_type: MatchType::DomainSuffix,
        target: RuleTarget::DefaultProxy,
        ..Default::default()
    });
    let compiler = Compiler::new(std::path::Path::new("."), Topology::SingleInstance);
    let units = compiler.compile(&c, &n, &s)?;
    assert_eq!(units.len(), 1);
    let cfg: Value = serde_yaml_ng::from_str(&units[0].yaml)?;
    let listeners = cfg["listeners"].as_array().unwrap();
    assert!(!listeners.iter().any(|l| l["name"] == "main"));
    assert!(listeners.iter().any(|l| l["name"] == "data-r" && l["proxy"] == "data-r"));
    assert!(listeners.iter().any(|l| l["name"] == "probe-r" && l["proxy"] == "probe-r"));
    let rules = cfg["rules"].as_array().unwrap();
    assert_eq!(
        rules.iter().map(|r| r.as_str().unwrap()).collect::<Vec<_>>(),
        vec![
            "DOMAIN-SUFFIX,example.com,data-r",
            "DOMAIN-SUFFIX,example.com,REJECT",
            "MATCH,DIRECT",
        ]
    );
    Ok(())
}
#[test]
fn android_main_listener_obeys_residential_rules_in_all_modes() -> Result<()> {
    let (mut c, n, s) = fixture();
    let compiler = Compiler::new(std::path::Path::new("."), Topology::SingleInstance);
    for mode in [Mode::Smart, Mode::Global, Mode::Direct] {
        c.default_channel.mode = mode;
        let units = compiler.compile(&c, &n, &s)?;
        let cfg: Value = serde_yaml_ng::from_str(&units[0].yaml)?;
        let main = cfg["listeners"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["name"] == "main")
            .unwrap();
        assert!(main.get("proxy").is_none());
        let data = cfg["listeners"]
            .as_array()
            .unwrap()
            .iter()
            .find(|l| l["name"] == "data-r")
            .unwrap();
        assert_eq!(data["proxy"], "data-r");
    }
    Ok(())
}
#[test]
fn android_direct_exit_without_subscriptions() -> Result<()> {
    let (mut c, _, s) = fixture();
    c.subscriptions.clear();
    c.default_channel.enabled = false;
    c.residential_channels[0].transit = Transit::Direct;
    let compiler = Compiler::new(std::path::Path::new("."), Topology::SingleInstance);
    let units = compiler.compile(&c, &[], &s)?;
    let cfg: Value = serde_yaml_ng::from_str(&units[0].yaml)?;
    let data_group = cfg["proxy-groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["name"] == "data-r")
        .unwrap();
    let proxies = data_group["proxies"].as_array().unwrap();
    assert_eq!(proxies[0], "REJECT");
    assert_eq!(proxies[1], "chain-r-exit");
    assert!(!proxies.iter().any(|p| p == "DIRECT" || p == "default"));

    c.residential_channels[0].transit = Transit::FollowDefault;
    let units = compiler.compile(&c, &[], &s)?;
    let cfg: Value = serde_yaml_ng::from_str(&units[0].yaml)?;
    let data_group = cfg["proxy-groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["name"] == "data-r")
        .unwrap();
    assert_eq!(data_group["proxies"], json!(["REJECT"]));
    Ok(())
}
#[test]
fn android_can_resume_matrix() -> Result<()> {
    let save_cfg = |c: &CoreConfig| -> Result<bool> {
        let dir = tempfile::tempdir()?;
        let store = Store::encrypted(dir.path(), [7u8; 32])?;
        store.save(CONFIG, c)?;
        Ok(VoboCore::<MockEngine>::can_resume(&store))
    };
    let dir = tempfile::tempdir()?;
    let empty_store = Store::encrypted(dir.path(), [7u8; 32])?;
    assert!(!VoboCore::<MockEngine>::can_resume(&empty_store));
    std::fs::write(dir.path().join(LKG), b"corrupt")?;
    assert!(!VoboCore::<MockEngine>::can_resume(&empty_store));

    let mut c = CoreConfig::default();
    assert!(!save_cfg(&c)?);

    c.default_channel.enabled = true;
    assert!(!save_cfg(&c)?);
    c.default_channel.mode = Mode::Direct;
    assert!(save_cfg(&c)?);

    c.default_channel.mode = Mode::Smart;
    c.subscriptions.push(SubscriptionSource {
        id: "s".into(),
        enabled: false,
        ..Default::default()
    });
    assert!(!save_cfg(&c)?);
    c.subscriptions[0].enabled = true;
    assert!(save_cfg(&c)?);

    let mut res_only = CoreConfig::default();
    res_only.exits.push(ResidentialExit {
        id: "x".into(),
        server: "192.0.2.1".into(),
        port: 443,
        ..Default::default()
    });
    res_only.residential_channels.push(ResidentialChannelConfig {
        id: "r".into(),
        exit_id: "x".into(),
        enabled: true,
        transit: Transit::FollowDefault,
        ..Default::default()
    });
    assert!(!save_cfg(&res_only)?);
    res_only.residential_channels[0].transit = Transit::Direct;
    assert!(save_cfg(&res_only)?);
    Ok(())
}
#[tokio::test]
async fn android_disable_last_channel_stops_runtime() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path())?;
    let mut core = VoboCore::new(store, MockEngine::default(), Topology::SingleInstance)?;
    let (mut c, _, _) = fixture();
    c.residential_channels.clear();
    c.default_channel.mode = Mode::Direct;
    core.apply(c.clone()).await?;
    core.start().await?;
    assert_eq!(core.status().state, RunState::Running);

    c.default_channel.enabled = false;
    core.apply(c).await?;
    assert_eq!(core.status().state, RunState::Stopped);
    assert!(!core.has_enabled_channels());
    Ok(())
}
#[test]
fn ports_and_lan() {
    let (mut c, n, s) = fixture();
    let build = |c: &CoreConfig| compiler().compile(c, &n, &s).is_ok();
    c.default_channel.port = 7898;
    assert!(!build(&c));
    c.default_channel.port = 7890;
    c.default_channel.listen_host = "0.0.0.0".into();
    assert!(!build(&c));
    c.default_channel.allow_lan = true;
    assert!(!build(&c));
    c.default_channel.auth = Some(Auth {
        username: "u".into(),
        password: "p".into(),
    });
    assert!(build(&c));
}
struct Path {
    mode: u8,
    events: Mutex<Vec<String>>,
}
impl ProbePath for Path {
    async fn select(&self, g: &str, n: &str) -> Result<()> {
        self.events.lock().unwrap().push(format!("{g}:{n}"));
        Ok(())
    }
    async fn measure(&self, _: &Probe) -> Result<(u32, IpAddr, IpAddr)> {
        let a = "203.0.113.1".parse()?;
        let b = "203.0.113.2".parse()?;
        match self.mode {
            0 => Ok((40, a, a)),
            1 => Ok((40, a, b)),
            2 => Ok((40, b, b)),
            _ => bail!("auth"),
        }
    }
}
#[tokio::test]
async fn dual_path_promotion_drift_and_auth() -> Result<()> {
    let (c, n, s) = fixture();
    let units = compiler().compile(&c, &n, &s)?;
    let p = &units[1].probes[0];
    for mode in 0..4 {
        let path = Path {
            mode,
            events: Mutex::default(),
        };
        let (status, issue, _) = verify(&path, p, None).await?;
        let events = path.events.lock().unwrap();
        assert!(events[0].starts_with("probe-r:chain-r-"));
        if mode == 0 {
            assert!(!status.locked);
            assert!(events[4].starts_with("data-r:chain-r-"));
        } else {
            assert!(status.locked);
            assert_eq!(events.last().unwrap(), "data-r:REJECT");
            assert_eq!(
                issue,
                Some(if mode == 3 {
                    DiagnosticLayer::Residential
                } else {
                    DiagnosticLayer::IpDrift
                })
            );
        }
    }
    Ok(())
}
#[tokio::test]
async fn rollback_keeps_sibling_alive() -> Result<()> {
    let (mut c, n, s) = fixture();
    let compiler = compiler();
    let old = compiler.compile(&c, &n, &s)?;
    let mut engine = MockEngine::default();
    let window = Duration::from_millis(50);
    publish(&mut engine, &[], &old, window, || Ok(())).await?;
    engine.events.clear();
    c.residential_channels[0].port += 1;
    let next = compiler.compile(&c, &n, &s)?;
    engine.fail_next_start.insert("r".into());
    assert!(
        publish(&mut engine, &old, &next, window, || Ok(()))
            .await
            .is_err()
    );
    assert_eq!(engine.active["r"], old[1].yaml);
    assert_eq!(engine.events.iter().filter(|e| *e == "reload:r").count(), 2);
    engine.events.clear();
    assert!(
        publish(&mut engine, &old, &next, window, || bail!("disk"))
            .await
            .is_err()
    );
    assert_eq!(engine.active["r"], old[1].yaml);
    assert!(!engine.events.iter().any(|e| e.ends_with("default")));
    assert_eq!(engine.events.iter().filter(|e| *e == "reload:r").count(), 2);
    engine.events.clear();
    publish(&mut engine, &old, &next, window, || Ok(())).await?;
    assert_eq!(
        engine.events,
        ["validate:r", "reload:r", "stop:r", "start:r"]
    );
    engine.events.clear();
    publish(&mut engine, &next, &next[..1], window, || Ok(())).await?;
    publish(&mut engine, &next[..1], &next, window, || Ok(())).await?;
    assert_eq!(engine.events, ["stop:r", "validate:r", "start:r"]);
    Ok(())
}
#[cfg(unix)]
#[test]
fn private_runtime_and_unix_path_limit() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir()?;
    let runtime = tmp.path().join("run");
    for existing in [false, true] {
        if existing {
            std::fs::set_permissions(&runtime, std::fs::Permissions::from_mode(0o755))?;
        }
        let _core = VoboCore::new_with_runtime(
            Store::new(tmp.path())?,
            MockEngine::default(),
            Topology::SingleInstance,
            &runtime,
        )?;
        assert_eq!(runtime.metadata()?.permissions().mode() & 0o777, 0o700);
    }
    let (c, n, s) = fixture();
    let path = std::path::Path::new("/").join("界".repeat(28) + "x");
    let compiler = Compiler::new(&path, Topology::SingleInstance);
    let error = compiler.compile(&c, &n, &s).err().unwrap();
    assert!(error.to_string().contains("104 bytes"));
    Ok(())
}
#[tokio::test]
async fn timeout_restores_healthy_lkg() -> Result<()> {
    let (mut c, n, s) = fixture();
    let compiler = compiler();
    let old = compiler.compile(&c, &n, &s)?;
    c.residential_channels[0].port += 1;
    let next = compiler.compile(&c, &n, &s)?;
    let mut engine = MockEngine::default();
    let window = Duration::from_millis(15);
    publish(&mut engine, &[], &old, window, || Ok(())).await?;
    engine.unhealthy_next_start.insert("r".into());
    assert!(
        publish(&mut engine, &old, &next, window, || panic!(
            "must not commit"
        ))
        .await
        .is_err()
    );
    assert!(engine.healthy(&old[1]).await);
    assert_eq!(engine.active["r"], old[1].yaml);
    Ok(())
}
#[tokio::test]
async fn runtime_lkg_and_events() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let store = Store::new(tmp.path())?;
    let mut core = VoboCore::new(store.clone(), MockEngine::default(), Topology::MultiProcess)?;
    let mut rx = core.subscribe();
    let (mut c, _, _) = fixture();
    core.apply(c.clone()).await?;
    core.start().await?;
    rx.changed().await?;
    assert!(rx.borrow().residential_channels[0].locked);
    let before: Value = store.load(LKG)?;
    c.residential_channels[0].port += 1;
    core.engine_mut().fail_next_start.insert("r".into());
    assert!(core.apply(c).await.is_err());
    assert_eq!(before, store.load::<Value>(LKG)?);
    core.stop()?;
    core.stop()?;
    assert!(core.engine_mut().active.is_empty());
    Ok(())
}
#[test]
fn ordered_diagnostics() {
    use DiagnosticLayer::*;
    let all = [
        Network,
        Dns,
        Subscription,
        Transit,
        Residential,
        IpDrift,
        Engine,
    ];
    for i in 0..7 {
        assert_eq!(
            diagnose(all[i..].iter().rev().cloned()).unwrap().layer,
            all[i]
        );
    }
    let mut b = Backoff::default();
    b.fail(1);
    assert_eq!(b.next, 2);
    b.fail(2);
    assert_eq!(b.next, 4);
}
#[cfg(unix)]
#[tokio::test]
async fn slow_sample_does_not_block_commands_or_commit_stale_results() -> Result<()> {
    use tokio::{io::AsyncReadExt, net::UnixListener, time::timeout};
    use vobo_core::subscription::{Cache, CacheEntry};
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path())?;
    let (mut c, mut nodes, _) = fixture();
    c.residential_channels.clear();
    nodes.truncate(1);
    store.save(
        CACHE,
        &Cache::from([(
            "s".into(),
            CacheEntry {
                nodes,
                ..Default::default()
            },
        )]),
    )?;
    let mut core = VoboCore::new(store, MockEngine::default(), Topology::MultiProcess)?;
    let mut config = core.subscribe_config();
    core.apply(c.clone()).await?;
    core.start().await?;
    config.changed().await?;
    assert_eq!(&*config.borrow(), core.config());
    let yaml: Value = serde_yaml_ng::from_str(&core.engine_mut().active["default"])?;
    let socket = UnixListener::bind(yaml["external-controller-unix"].as_str().unwrap())?;
    let shared = std::sync::Arc::new(tokio::sync::Mutex::new(core));
    let job = VoboCore::schedule(&shared);
    let (mut stream, _) = timeout(Duration::from_secs(2), socket.accept()).await??;
    let mut buf = [0; 1024];
    let n = stream.read(&mut buf).await?;
    assert!(String::from_utf8_lossy(&buf[..n]).contains("/delay?"));
    let stalled = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        drop(stream)
    });
    for command in [
        CoreCommand::Status,
        CoreCommand::GetConfig,
        CoreCommand::Check,
    ] {
        timeout(Duration::from_millis(100), async {
            shared.lock().await.execute(command).await
        })
        .await??;
    }
    c.default_channel.enabled = false;
    shared.lock().await.apply(c).await?;
    stalled.await?;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!shared.lock().await.status().default_channel.running);
    assert!(!dir.path().join(SELECTED).exists());
    job.abort();
    Ok(())
}
#[test]
fn acl_is_per_process_and_validated() -> Result<()> {
    let (mut c, n, s) = fixture();
    let mut compiler = compiler();
    c.default_channel.listen_host = "0.0.0.0".into();
    c.default_channel.allow_lan = true;
    c.default_channel.allowed_ips = vec!["192.0.2.0/24".into()];
    let ch = &mut c.residential_channels[0];
    ch.listen_host = "0.0.0.0".into();
    ch.allow_lan = true;
    ch.allowed_ips = vec!["203.0.113.0/24".into()];
    let units = compiler.compile(&c, &n, &s)?;
    assert!(units[0].yaml.contains("192.0.2.0/24"));
    assert!(units[1].yaml.contains("203.0.113.0/24"));
    compiler.topology = Topology::SingleInstance;
    assert!(compiler.compile(&c, &n, &s).is_err());
    c.default_channel.allowed_ips = c.residential_channels[0].allowed_ips.clone();
    assert!(compiler.compile(&c, &n, &s).is_ok());
    c.default_channel.allowed_ips = vec!["invalid".into()];
    assert!(compiler.compile(&c, &n, &s).is_err());
    Ok(())
}
#[tokio::test]
async fn verify_falls_back_to_sibling_chain_on_transport_error() -> Result<()> {
    struct FlakyOld {
        events: Mutex<Vec<String>>,
    }
    impl ProbePath for FlakyOld {
        async fn select(&self, g: &str, n: &str) -> Result<()> {
            self.events.lock().unwrap().push(format!("{g}:{n}"));
            Ok(())
        }
        async fn measure(&self, p: &Probe) -> Result<(u32, std::net::IpAddr, std::net::IpAddr)> {
            let calls = self.events.lock().unwrap().len();
            if calls == 1 {
                anyhow::bail!("transient reset on old chain");
            }
            let ip = p.expected.unwrap();
            Ok((42, ip, ip))
        }
    }
    let (c, n, s) = fixture();
    let units = compiler().compile(&c, &n, &s)?;
    let p = &units[1].probes[0];
    let mut keys = p.chains.keys();
    let first = keys.next().unwrap().clone();
    let second = keys.next().unwrap().clone();
    let path = FlakyOld {
        events: Mutex::default(),
    };
    let (status, issue, selected) = verify(&path, p, Some(&first)).await?;
    assert!(!status.locked);
    assert!(issue.is_none());
    assert_eq!(selected.as_deref(), Some(second.as_str()));
    assert_eq!(
        path.events.lock().unwrap().last().map(String::as_str),
        Some(format!("data-r:{second}").as_str())
    );
    Ok(())
}
#[test]
fn android_split_dns_avoids_domestic_overseas_race() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    for name in [
        "geosite-private.mrs",
        "geosite-cn.mrs",
        "geosite-geolocation-!cn.mrs",
        "geoip-private.mrs",
        "geoip-cn.mrs",
    ] {
        std::fs::write(tmp.path().join(name), b"placeholder")?;
    }
    let (mut c, n, s) = fixture();
    let mut comp = Compiler::new(tmp.path(), Topology::SingleInstance);
    comp.set_rule_dir(tmp.path().to_path_buf());

    // Smart mode with built-in MRS: overseas via #default, domestic/private via domestic DoH.
    c.default_channel.enabled = true;
    c.default_channel.mode = Mode::Smart;
    let smart: Value = serde_yaml_ng::from_str(&comp.compile(&c, &n, &s)?[0].yaml)?;
    assert_eq!(
        smart["dns"]["nameserver"],
        serde_json::json!([
            "https://1.1.1.1/dns-query#default",
            "https://dns.google/dns-query#default"
        ])
    );
    assert!(
        smart["dns"]["nameserver-policy"]["rule-set:geosite-private,geosite-cn"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    );
    assert!(smart["dns"]["proxy-server-nameserver"].is_array());
    assert!(smart["dns"]["default-nameserver"].is_array());

    // Global mode: all DNS via #default, no dangling rule-set reference.
    c.default_channel.mode = Mode::Global;
    let global: Value = serde_yaml_ng::from_str(&comp.compile(&c, &n, &s)?[0].yaml)?;
    assert_eq!(
        global["dns"]["nameserver"],
        serde_json::json!([
            "https://1.1.1.1/dns-query#default",
            "https://dns.google/dns-query#default"
        ])
    );
    assert!(global["dns"].get("nameserver-policy").is_none());

    // Direct mode: domestic DoH directly, never via #default.
    c.default_channel.mode = Mode::Direct;
    let direct: Value = serde_yaml_ng::from_str(&comp.compile(&c, &n, &s)?[0].yaml)?;
    assert!(
        !direct["dns"]["nameserver"]
            .to_string()
            .contains("#default")
    );

    // Residential-only (default disabled): never reference #default.
    c.default_channel.enabled = false;
    c.default_channel.mode = Mode::Smart;
    let res_only: Value = serde_yaml_ng::from_str(&comp.compile(&c, &n, &s)?[0].yaml)?;
    assert!(
        !res_only["dns"]["nameserver"]
            .to_string()
            .contains("#default")
    );
    Ok(())
}
