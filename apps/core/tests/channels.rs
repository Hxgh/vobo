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
    for unit in &multi {
        let cfg: Value = serde_yaml_ng::from_str(&unit.yaml)?;
        for key in ["tun", "dns", "sniffer", "ipv6"] {
            assert!(cfg.get(key).is_none());
        }
    }
    assert!(compiler.compile(&c, &n, &s)? == multi);

    // SingleInstance enforces mutually exclusive single exit (default OR one residential).
    compiler.topology = Topology::SingleInstance;
    assert!(compiler.compile(&c, &n, &s).is_err());

    let mut default_only = c.clone();
    default_only.residential_channels[0].enabled = false;
    let units = compiler.compile(&default_only, &n, &s)?;
    assert_eq!(units.len(), 1);
    let v: Value = serde_yaml_ng::from_str(&units[0].yaml)?;
    assert_eq!(v["rules"][0], "DOMAIN-SUFFIX,example.com,REJECT");
    assert_eq!(v["tun"]["mtu"], 1500);
    assert_eq!(v["tun"]["auto-route"], false);
    assert_eq!(v["tun"]["auto-detect-interface"], false);
    assert_eq!(v["tun"]["disable-icmp-forwarding"], true);
    assert_eq!(v["dns"]["enhanced-mode"], "redir-host");
    assert_eq!(v["sniffer"]["enable"], true);

    let mut res_only = c.clone();
    res_only.default_channel.enabled = false;
    let res_units = compiler.compile(&res_only, &n, &s)?;
    assert_eq!(res_units.len(), 1);
    let rv: Value = serde_yaml_ng::from_str(&res_units[0].yaml)?;
    assert_eq!(rv["listeners"][0]["proxy"], "data-r");
    assert_eq!(rv["listeners"][1]["proxy"], "probe-r");
    assert_eq!(rv["proxy-groups"][0]["proxies"][0], "REJECT");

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
fn android_residential_exclusive_locks_all_traffic() -> Result<()> {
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
        target: RuleTarget::Reject,
        ..Default::default()
    });
    c.rules.push(CustomRule {
        pattern: "direct.example.com".into(),
        match_type: MatchType::DomainSuffix,
        target: RuleTarget::Direct,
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
            "DOMAIN-SUFFIX,blocked.example.com,REJECT",
            "MATCH,data-r",
            "MATCH,REJECT",
        ]
    );
    assert!(!units[0].yaml.contains("DIRECT"));
    let groups = cfg["proxy-groups"].as_array().unwrap();
    assert!(!groups.iter().any(|g| g["name"] == "default"));
    assert!(groups.iter().any(|g| g["name"] == "GLOBAL" && g["proxies"] == json!(["REJECT"])));
    assert_eq!(
        cfg["dns"]["nameserver"],
        json!([
            "https://1.1.1.1/dns-query#data-r",
            "https://8.8.8.8/dns-query#data-r"
        ])
    );
    assert!(cfg["dns"].get("nameserver-policy").is_none());
    assert_eq!(cfg["tun"]["disable-icmp-forwarding"], true);
    Ok(())
}
#[test]
fn android_main_listener_and_exclusive_modes() -> Result<()> {
    let (mut c, n, s) = fixture();
    c.residential_channels[0].enabled = false;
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
        assert!(!cfg["listeners"].as_array().unwrap().iter().any(|l| l["name"] == "data-r"));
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
async fn android_single_vpn_exclusive_connect_and_mobile_state() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path())?;
    let mut core = VoboCore::new(store.clone(), MockEngine::default(), Topology::SingleInstance)?;
    let (mut c, _, _) = fixture();
    c.default_channel.mode = Mode::Direct;
    c.residential_channels[0].transit = Transit::Direct;
    // Desktop-synced config has BOTH default and residential enabled.
    core.apply(c.clone()).await?;
    assert_eq!(core.status().state, RunState::Stopped);
    assert_eq!(core.status().vpn.as_ref().unwrap().phase, VpnPhase::Disconnected);

    // Connect default exit -> mobile.json stores Default, raw config keeps desktop flags intact.
    core.connect_vpn(VpnExit::Default).await?;
    assert_eq!(core.status().state, RunState::Running);
    assert_eq!(
        core.status().vpn.as_ref().unwrap().target,
        Some(VpnExit::Default)
    );
    assert!(core.config().residential_channels[0].enabled);

    // Atomically switch to residential exit -> default stops, residential runs (locked until probe).
    core.connect_vpn(VpnExit::Residential("r".into())).await?;
    let vpn = core.status().vpn.unwrap();
    assert_eq!(vpn.target, Some(VpnExit::Residential("r".into())));
    assert_eq!(vpn.phase, VpnPhase::Verifying);
    assert!(!core.status().default_channel.running);
    assert_eq!(core.status().residential_channels.len(), 1);
    assert!(core.status().residential_channels[0].locked);

    // Stop preserves mobile_target across restart & config edits.
    core.stop()?;
    assert_eq!(core.status().state, RunState::Stopped);
    assert!(VoboCore::<MockEngine>::can_resume(&store));
    c.default_channel.mode = Mode::Smart;
    core.apply(c.clone()).await?;
    assert_eq!(core.mobile_target(), Some(&VpnExit::Residential("r".into())));
    assert!(VoboCore::<MockEngine>::can_resume(&store));

    // Deleting the active residential channel stops cleanly and clears mobile_target.
    core.connect_vpn(VpnExit::Residential("r".into())).await?;
    c.residential_channels.clear();
    core.apply(c).await?;
    assert_eq!(core.status().state, RunState::Stopped);
    assert_eq!(core.mobile_target(), None);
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
    let (mut c, n, s) = fixture();
    c.residential_channels[0].enabled = false;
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
#[cfg(unix)]
#[tokio::test]
async fn slow_sample_does_not_postpone_due_residential_probe() -> Result<()> {
    use tokio::{
        io::{AsyncBufReadExt, BufReader},
        net::UnixListener,
        time::{sleep, timeout},
    };
    use vobo_core::subscription::{Cache, CacheEntry};
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path())?;
    let (mut c, mut nodes, _) = fixture();
    c.subscriptions[0].update_interval_secs = 0;
    c.residential_channels[0].transit = Transit::Direct;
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
    core.apply(c).await?;
    core.start().await?;
    let mut controller = |id: &str| -> Result<UnixListener> {
        let yaml: Value = serde_yaml_ng::from_str(&core.engine_mut().active[id])?;
        Ok(UnixListener::bind(
            yaml["external-controller-unix"].as_str().unwrap(),
        )?)
    };
    let default = controller("default")?;
    let residential = controller("r")?;
    let observe = async {
        let (mut delay, _) = default.accept().await?;
        let mut line = String::new();
        BufReader::new(&mut delay).read_line(&mut line).await?;
        assert!(line.starts_with("GET /proxies/n1/delay?"));
        sleep(Duration::from_secs(1)).await;
        // Keep both requests unanswered: the sample is still pending and
        // the private probe group must not advance to a real HTTPS request.
        let (mut probe, _) = residential.accept().await?;
        line.clear();
        BufReader::new(&mut probe).read_line(&mut line).await?;
        assert!(line.starts_with("PUT /proxies/probe%2Dr "));
        Ok::<_, anyhow::Error>(())
    };
    tokio::select! {
        result = core.tick(false) => {
            result?;
            bail!("sample completed without a controller response");
        }
        result = timeout(Duration::from_secs(4), observe) => result??,
    }
    assert!(core.status().residential_channels[0].locked);
    core.stop()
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
    c.residential_channels[0].enabled = false;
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
    c.residential_channels[0].enabled = false;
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

    // Residential-exclusive: DNS via #data-r IP-literal DoH only, never #default or domestic fallback.
    c.default_channel.enabled = false;
    c.residential_channels[0].enabled = true;
    c.default_channel.mode = Mode::Smart;
    let res_only: Value = serde_yaml_ng::from_str(&comp.compile(&c, &n, &s)?[0].yaml)?;
    assert_eq!(
        res_only["dns"]["nameserver"],
        serde_json::json!([
            "https://1.1.1.1/dns-query#data-r",
            "https://8.8.8.8/dns-query#data-r"
        ])
    );
    assert!(res_only["dns"].get("nameserver-policy").is_none());
    Ok(())
}

#[test]
fn desktop_smart_geoip_dns_and_fallback_policy() -> Result<()> {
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
    let mut comp = Compiler::new(tmp.path(), Topology::MultiProcess);
    comp.set_rule_dir(tmp.path().to_path_buf());

    // DefaultProxy fallback: resolves unknown domains via internal cached system DNS
    // after known !cn domains already matched without local DNS. Residential stays isolated.
    c.default_channel.mode = Mode::Smart;
    c.default_channel.fallback_policy = FallbackPolicy::DefaultProxy;
    let units = comp.compile(&c, &n, &s)?;
    assert_eq!(units.len(), 2);
    let def: Value = serde_yaml_ng::from_str(&units[0].yaml)?;
    let rules: Vec<&str> = def["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        rules,
        vec![
            "RULE-SET,geosite-private,DIRECT",
            "RULE-SET,geoip-private,DIRECT,no-resolve",
            "RULE-SET,geosite-cn,DIRECT",
            "RULE-SET,geosite-geolocation-!cn,default",
            "RULE-SET,geoip-private,DIRECT",
            "RULE-SET,geoip-cn,DIRECT",
            "MATCH,default",
        ]
    );
    assert_eq!(def["dns"]["enable"], true);
    assert_eq!(def["dns"]["enhanced-mode"], "normal");
    assert_eq!(def["dns"]["use-system-hosts"], true);
    assert_eq!(def["dns"]["nameserver"], json!(["system"]));
    assert!(def["dns"].get("listen").is_none());
    assert!(def.get("tun").is_none());
    assert!(def.get("sniffer").is_none());

    let res: Value = serde_yaml_ng::from_str(&units[1].yaml)?;
    for key in ["dns", "tun", "sniffer", "rule-providers"] {
        assert!(res.get(key).is_none(), "residential must not contain {key}");
    }

    // Direct fallback: unlisted domains go DIRECT with zero extra DNS overhead.
    c.default_channel.fallback_policy = FallbackPolicy::Direct;
    let direct_fb = comp.compile(&c, &n, &s)?;
    let def_direct: Value = serde_yaml_ng::from_str(&direct_fb[0].yaml)?;
    let direct_rules: Vec<&str> = def_direct["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        direct_rules,
        vec![
            "RULE-SET,geosite-private,DIRECT",
            "RULE-SET,geoip-private,DIRECT,no-resolve",
            "RULE-SET,geosite-cn,DIRECT",
            "RULE-SET,geosite-geolocation-!cn,default",
            "RULE-SET,geoip-cn,DIRECT,no-resolve",
            "MATCH,DIRECT",
        ]
    );
    assert!(def_direct.get("dns").is_none());

    // Global and Direct modes never attach desktop DNS.
    c.default_channel.fallback_policy = FallbackPolicy::DefaultProxy;
    for mode in [Mode::Global, Mode::Direct] {
        c.default_channel.mode = mode;
        let u = comp.compile(&c, &n, &s)?;
        let cfg: Value = serde_yaml_ng::from_str(&u[0].yaml)?;
        assert!(cfg.get("dns").is_none());
    }
    Ok(())
}

#[tokio::test]
async fn desktop_state_stops_when_all_channels_disabled() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let store = Store::new(dir.path())?;
    let mut core = VoboCore::new(store, MockEngine::default(), Topology::MultiProcess)?;
    let mut c = CoreConfig::default();
    c.default_channel.enabled = true;
    c.default_channel.mode = Mode::Direct;
    core.apply(c.clone()).await?;
    core.start().await?;
    assert_eq!(core.status().state, RunState::Running);

    c.default_channel.enabled = false;
    core.apply(c.clone()).await?;
    assert_eq!(core.status().state, RunState::Stopped);
    assert!(!core.status().default_channel.running);

    c.default_channel.enabled = true;
    core.apply(c).await?;
    assert_eq!(core.status().state, RunState::Running);
    assert!(core.status().default_channel.running);
    core.stop()?;
    Ok(())
}
