//! Set MIHOMO_BIN to run against a verified upstream binary. Never contacts a real exit.
use anyhow::Result;
use std::{net::TcpListener, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use vobo_core::{compiler::*, controller::Controller, engine::*, healer::confirm, proto::*};
#[cfg(unix)]
#[tokio::test]
async fn private_runtime_controller() -> Result<()> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    use vobo_core::{VoboCore, controller::Endpoint, store::Store};
    let Some(binary) = std::env::var_os("MIHOMO_BIN") else {
        return Ok(());
    };
    let tmp = tempfile::tempdir()?;
    let runtime = tmp.path().join("run");
    let mut core = VoboCore::new_with_runtime(
        Store::new(tmp.path())?,
        SubprocessEngine::new(binary, &runtime),
        Topology::MultiProcess,
        &runtime,
    )?;
    let mut c = CoreConfig::default();
    c.default_channel.enabled = true;
    c.default_channel.port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    core.apply(c).await?;
    core.start().await?;
    assert_eq!(runtime.metadata()?.permissions().mode() & 0o777, 0o700);
    let socket = std::fs::read_dir(&runtime)?
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "sock"))
        .unwrap();
    assert!(socket.is_absolute() && socket.metadata()?.file_type().is_socket());
    // This upstream version accepts even an unrelated token on a local socket.
    let ctrl = Controller {
        endpoint: Endpoint::Local(socket.to_string_lossy().into_owned()),
        secret: "unused".into(),
    };
    assert!(ctrl.version().await?["version"].is_string());
    core.stop()?;
    Ok(())
}
#[tokio::test]
async fn upstream_cold_start() -> Result<()> {
    let Some(binary) = std::env::var_os("MIHOMO_BIN") else {
        return Ok(());
    };
    let tmp = tempfile::tempdir()?;
    let mut engine = SubprocessEngine::new(binary, tmp.path());
    let a = TcpListener::bind("127.0.0.1:0")?;
    let b = TcpListener::bind("127.0.0.1:0")?;
    let mut c = CoreConfig::default();
    c.default_channel.enabled = true;
    c.default_channel.port = a.local_addr()?.port();
    c.residential_channels.push(ResidentialChannelConfig {
        id: "r".into(),
        exit_id: "x".into(),
        enabled: true,
        port: b.local_addr()?.port(),
        transit: Transit::Direct,
        ..Default::default()
    });
    c.exits.push(ResidentialExit {
        id: "x".into(),
        server: "192.0.2.1".into(),
        port: 443,
        ..Default::default()
    });
    let blocked =
        Compiler::new(tmp.path(), Topology::MultiProcess).compile(&c, &[], &Default::default())?;
    assert!(engine.start(&blocked[0]).is_err());
    drop((a, b));
    let mut single_res = c.clone();
    single_res.default_channel.enabled = false;
    for (t, cfg_ref) in [
        (Topology::SingleInstance, &single_res),
        (Topology::MultiProcess, &c),
    ] {
        let mut units = Compiler::new(tmp.path(), t).compile(cfg_ref, &[], &Default::default())?;
        for u in &mut units {
            // Validate the actual Android configuration but never establish a
            // device-wide tunnel on the desktop running the listener tests.
            if t == Topology::SingleInstance {
                engine.validate(u)?;
                let mut config: serde_json::Value = serde_yaml_ng::from_str(&u.yaml)?;
                config["tun"]["enable"] = false.into();
                u.yaml = serde_yaml_ng::to_string(&config)?;
            }
            let u = &*u;
            if u.id != "default" {
                assert!(!u.yaml.contains("rule-providers"));
                assert!(u.yaml.contains("MATCH,data-r"));
            }
            engine.validate(u)?;
            engine.start(u)?;
            confirm(&mut engine, u, Duration::from_secs(4)).await?;
            let ctrl = Controller::from(u);
            let proxies = ctrl.proxies().await?;
            for p in &u.probes {
                assert_eq!(proxies["proxies"]["data-r"]["now"], "REJECT");
                ctrl.select("probe-r", "chain-r-exit").await?;
                assert_eq!(ctrl.proxies().await?["proxies"]["data-r"]["now"], "REJECT");
                let mut sock = tokio::net::TcpStream::connect(("127.0.0.1", p.port)).await?;
                sock.write_all(
                    b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n",
                )
                .await?;
                let mut resp = [0; 128];
                let count =
                    tokio::time::timeout(Duration::from_secs(2), sock.read(&mut resp)).await??;
                assert!(String::from_utf8_lossy(&resp[..count]).contains("407"));
                drop(sock);
                // Simulate the selection left by a previous successful check, without sending data.
                ctrl.select("data-r", "chain-r-exit").await?;
                engine.stop(&u.id)?;
                engine.start(u)?;
                confirm(&mut engine, u, Duration::from_secs(4)).await?;
                assert_eq!(ctrl.proxies().await?["proxies"]["data-r"]["now"], "REJECT");
            }
            ctrl.connections().await?;
            ctrl.traffic().await?;
        }
        for u in units {
            engine.stop(&u.id)?;
        }
    }
    Ok(())
}
#[tokio::test]
async fn source_acl_and_authentication() -> Result<()> {
    let Some(binary) = std::env::var_os("MIHOMO_BIN") else {
        return Ok(());
    };
    let tmp = tempfile::tempdir()?;
    let mut engine = SubprocessEngine::new(binary, tmp.path());
    let port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    let mut c = CoreConfig::default();
    c.default_channel.enabled = true;
    c.default_channel.listen_host = "0.0.0.0".into();
    c.default_channel.port = port;
    c.default_channel.allow_lan = true;
    c.default_channel.auth = Some(Auth {
        username: "u".into(),
        password: "p".into(),
    });
    c.default_channel.allowed_ips = vec!["192.0.2.0/24".into()];
    let mut unit = Compiler::new(tmp.path(), Topology::MultiProcess)
        .compile(&c, &[], &Default::default())?
        .remove(0);
    let mut cfg: serde_json::Value = serde_yaml_ng::from_str(&unit.yaml)?;
    assert_eq!(cfg["skip-auth-prefixes"], serde_json::json!([]));
    // Bind only loopback; remove its exemption in the second run to exercise rejection.
    cfg["listeners"][0]["listen"] = serde_json::json!("127.0.0.1");
    unit.sockets[0].set_ip("127.0.0.1".parse()?);
    for allow in [true, false] {
        if !allow {
            cfg["lan-allowed-ips"] = serde_json::json!(["192.0.2.0/24"]);
        }
        unit.yaml = serde_yaml_ng::to_string(&cfg)?;
        engine.validate(&unit)?;
        engine.start(&unit)?;
        confirm(&mut engine, &unit, Duration::from_secs(4)).await?;
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
        let _ = stream
            .write_all(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n")
            .await;
        let mut buf = [0; 128];
        let n = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf))
            .await?
            .unwrap_or(0);
        if allow {
            assert!(String::from_utf8_lossy(&buf[..n]).contains("407"));
        } else {
            assert_eq!(n, 0);
        }
        engine.stop("default")?;
    }
    Ok(())
}

#[tokio::test]
async fn offline_mrs_providers() -> Result<()> {
    use vobo_core::{VoboCore, store::Store};
    let Some(binary) = std::env::var_os("MIHOMO_BIN") else {
        return Ok(());
    };
    let tmp = tempfile::tempdir()?;
    let state = tmp.path().join("state");
    let baseline = if let Some(dir) = std::env::var_os("VOBO_TEST_RULES") {
        dir.into()
    } else {
        let dir = tmp.path().join("fixture");
        std::fs::create_dir(&dir)?;
        for (name, behavior, pattern) in [
            ("geosite-private", "domain", "example.com"),
            ("geoip-private", "ipcidr", "127.0.0.0/8"),
        ] {
            let input = dir.join("input");
            std::fs::write(&input, format!("{pattern}\n"))?;
            let file = dir.join(format!("{name}.mrs"));
            let mut cmd = std::process::Command::new(std::path::absolute(&binary)?);
            cmd.env_clear().current_dir(&dir);
            #[cfg(not(windows))]
            for key in ["HOME", "TMPDIR"] {
                if let Some(val) = std::env::var_os(key)
                    && !val.is_empty()
                {
                    cmd.env(key, val);
                }
            }
            #[cfg(windows)]
            for key in ["SystemRoot", "WINDIR", "USERPROFILE", "TEMP", "TMP"] {
                if let Some(val) = std::env::var_os(key)
                    && !val.is_empty()
                {
                    cmd.env(key, val);
                }
            }
            assert!(
                cmd.args(["convert-ruleset", behavior, "text"])
                    .arg(&input)
                    .arg(&file)
                    .status()?
                    .success()
            );
            std::fs::copy(&file, dir.join(name.replace("private", "cn") + ".mrs"))?;
            if behavior == "domain" {
                std::fs::copy(&file, dir.join("geosite-geolocation-!cn.mrs"))?;
            }
        }
        dir
    };
    let runtime = tmp.path().join("run");
    let engine = SubprocessEngine::new(binary, &runtime);
    let mut core = VoboCore::new_with_runtime(
        Store::new(&state)?,
        engine,
        Topology::MultiProcess,
        &runtime,
    )?;
    assert!(core.set_rule_baseline(tmp.path().join("missing")).is_err());
    core.set_rule_baseline(&baseline)?;
    let mut c = CoreConfig::default();
    c.default_channel.enabled = true;
    c.default_channel.port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    core.apply(c.clone()).await?;
    core.start().await?;
    assert!(!runtime.join("default/config.yaml").exists());
    let target = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = target.local_addr()?;
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", c.default_channel.port)).await?;
    stream
        .write_all(format!("CONNECT {addr} HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes())
        .await?;
    tokio::time::timeout(Duration::from_secs(3), target.accept()).await??;
    core.stop()?;
    Ok(())
}
/// Local subscription -> restored selection -> downstream -> upstream -> target.
/// No system proxy, external speed test or real subscription is involved.
#[tokio::test]
async fn local_two_kernel_forwarding() -> Result<()> {
    use vobo_core::{
        VoboCore,
        selector::Selector,
        store::{SELECTED, Store},
    };
    let Some(binary) = std::env::var_os("MIHOMO_BIN") else {
        return Ok(());
    };
    let tmp = tempfile::tempdir()?;
    let mut upstream = SubprocessEngine::new(&binary, tmp.path().join("up"));
    let mut c = CoreConfig::default();
    c.default_channel.enabled = true;
    c.default_channel.mode = Mode::Direct;
    c.default_channel.port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    let up = Compiler::new(tmp.path(), Topology::MultiProcess)
        .compile(&c, &[], &Default::default())?
        .remove(0);
    upstream.start(&up)?;
    confirm(&mut upstream, &up, Duration::from_secs(4)).await?;
    let body = format!(
        "proxies:\n - {{name: HK, type: socks5, server: 127.0.0.1, port: {}}}\n",
        c.default_channel.port
    );
    let source = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    c.subscriptions.push(SubscriptionSource {
        id: "local".into(),
        url: format!("http://{}/", source.local_addr()?),
        ..Default::default()
    });
    let feed = tokio::spawn(async move {
        let (mut s, _) = source.accept().await?;
        assert!(s.read(&mut [0; 2048]).await? > 0);
        s.write_all(
            format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .as_bytes(),
        )
        .await
    });
    c.default_channel.mode = Mode::Global;
    c.default_channel.port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    let store = Store::encrypted(tmp.path().join("state"), [3; 32])?;
    let open = || {
        VoboCore::new_with_runtime(
            store.clone(),
            SubprocessEngine::new(&binary, tmp.path().join("down")),
            Topology::MultiProcess,
            tmp.path(),
        )
    };
    let mut core = open()?;
    core.apply(c.clone()).await?;
    core.refresh("local").await?;
    feed.await??;
    let node = core.nodes()[0].id.clone();
    let mut selector = Selector::default();
    selector.current = Some(node.clone());
    store.save(SELECTED, &selector)?;
    core.stop()?;
    let mut core = open()?;
    core.start().await?;
    assert_eq!(core.status().default_channel.current_node, Some(node));
    let target = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = target.local_addr()?;
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", c.default_channel.port)).await?;
    stream
        .write_all(format!("CONNECT {addr} HTTP/1.1\r\nHost: {addr}\r\n\r\n").as_bytes())
        .await?;
    tokio::time::timeout(Duration::from_secs(4), async {
        let (mut peer, _) = target.accept().await?;
        stream.write_all(b"hello").await?;
        let mut data = [0; 5];
        peer.read_exact(&mut data).await?;
        assert_eq!(&data, b"hello");
        // mihomo registers the tracker only after its outbound dial returns,
        // so the target can accept before the connection is listed.
        while Controller::from(&up).connections().await?.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    core.stop()?;
    upstream.stop("default")?;
    Ok(())
}

/// Real mihomo smart routing verification (offline, RFC 5737 only):
/// - known !cn domain bypasses local DNS and reaches upstream proxy by domain name
/// - unknown domain resolving to private/domestic IP routes DIRECT via geoip rules
/// - unknown domain resolving to overseas IP falls through to MATCH,default by domain name
/// - /connections exposes rule and rule_payload on FlowEntry
#[tokio::test]
async fn smart_unknown_domain_geoip_and_rule_reporting() -> Result<()> {
    use std::sync::{Arc, Mutex};
    let Some(binary) = std::env::var_os("MIHOMO_BIN") else {
        return Ok(());
    };
    let tmp = tempfile::tempdir()?;
    let rules_dir = tmp.path().join("rules");
    std::fs::create_dir(&rules_dir)?;
    let make_mrs = |name: &str, behavior: &str, lines: &[&str]| -> Result<()> {
        let input = rules_dir.join(format!("{name}.txt"));
        std::fs::write(&input, format!("{}\n", lines.join("\n")))?;
        let file = rules_dir.join(format!("{name}.mrs"));
        let mut cmd = std::process::Command::new(std::path::absolute(&binary)?);
        cmd.env_clear().current_dir(&rules_dir);
        #[cfg(not(windows))]
        for key in ["HOME", "TMPDIR"] {
            if let Some(val) = std::env::var_os(key)
                && !val.is_empty()
            {
                cmd.env(key, val);
            }
        }
        #[cfg(windows)]
        for key in ["SystemRoot", "WINDIR", "USERPROFILE", "TEMP", "TMP"] {
            if let Some(val) = std::env::var_os(key)
                && !val.is_empty()
            {
                cmd.env(key, val);
            }
        }
        anyhow::ensure!(
            cmd.args(["convert-ruleset", behavior, "text"])
                .arg(&input)
                .arg(&file)
                .status()?
                .success(),
            "convert-ruleset failed for {name}"
        );
        Ok(())
    };
    make_mrs("geosite-private", "domain", &["localhost"])?;
    make_mrs("geoip-private", "ipcidr", &["192.0.2.0/24"])?;
    make_mrs("geosite-cn", "domain", &["known-cn.example"])?;
    make_mrs("geosite-geolocation-!cn", "domain", &["known-overseas.example"])?;
    make_mrs("geoip-cn", "ipcidr", &["127.0.0.0/8"])?;

    // Tiny local UDP DNS responder returning RFC 5737 / loopback A records.
    let dns_sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await?;
    let dns_port = dns_sock.local_addr()?.port();
    let dns_queries: Arc<Mutex<Vec<String>>> = Arc::default();
    let dns_log = dns_queries.clone();
    let dns_task = tokio::spawn(async move {
        let mut buf = [0u8; 512];
        while let Ok((n, peer)) = dns_sock.recv_from(&mut buf).await {
            if n < 17 {
                continue;
            }
            let mut idx = 12usize;
            let mut labels = vec![];
            while idx < n && buf[idx] != 0 {
                let len = buf[idx] as usize;
                idx += 1;
                if idx + len > n {
                    break;
                }
                labels.push(String::from_utf8_lossy(&buf[idx..idx + len]).to_ascii_lowercase());
                idx += len;
            }
            if idx + 5 > n {
                continue;
            }
            let qname = labels.join(".");
            let qtype = u16::from_be_bytes([buf[idx + 1], buf[idx + 2]]);
            let qend = idx + 5;
            dns_log.lock().unwrap().push(qname.clone());
            let ip: Option<[u8; 4]> = match qname.as_str() {
                "domestic.example" => Some([127, 0, 0, 1]),
                "overseas.example" => Some([203, 0, 113, 10]),
                "known-overseas.example" => Some([203, 0, 113, 20]),
                _ => None,
            };
            let mut resp = Vec::with_capacity(n + 16);
            resp.extend_from_slice(&buf[..2]);
            if qtype == 1
                && let Some(octets) = ip
            {
                resp.extend_from_slice(&[0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0]);
                resp.extend_from_slice(&buf[12..qend]);
                resp.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4]);
                resp.extend_from_slice(&octets);
            } else {
                resp.extend_from_slice(&[0x81, 0x80, 0, 1, 0, 0, 0, 0, 0, 0]);
                resp.extend_from_slice(&buf[12..qend]);
            }
            let _ = dns_sock.send_to(&resp, peer).await;
        }
    });

    // Tiny mock SOCKS5 upstream recording requested ATYP + target host.
    let socks_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let socks_port = socks_listener.local_addr()?.port();
    let proxied: Arc<Mutex<Vec<(u8, String)>>> = Arc::default();
    let proxied_log = proxied.clone();
    let socks_task = tokio::spawn(async move {
        while let Ok((mut s, _)) = socks_listener.accept().await {
            let log = proxied_log.clone();
            tokio::spawn(async move {
                let mut hdr = [0u8; 2];
                if s.read_exact(&mut hdr).await.is_err() || hdr[0] != 5 {
                    return;
                }
                let mut methods = vec![0u8; hdr[1] as usize];
                if s.read_exact(&mut methods).await.is_err() {
                    return;
                }
                let _ = s.write_all(&[5, 0]).await;
                let mut req = [0u8; 4];
                if s.read_exact(&mut req).await.is_err() {
                    return;
                }
                let atyp = req[3];
                let host = match atyp {
                    3 => {
                        let mut len = [0u8; 1];
                        if s.read_exact(&mut len).await.is_err() {
                            return;
                        }
                        let mut name = vec![0u8; len[0] as usize];
                        if s.read_exact(&mut name).await.is_err() {
                            return;
                        }
                        String::from_utf8_lossy(&name).into_owned()
                    }
                    1 => {
                        let mut addr = [0u8; 4];
                        if s.read_exact(&mut addr).await.is_err() {
                            return;
                        }
                        std::net::Ipv4Addr::from(addr).to_string()
                    }
                    _ => return,
                };
                let mut port_buf = [0u8; 2];
                if s.read_exact(&mut port_buf).await.is_err() {
                    return;
                }
                log.lock().unwrap().push((atyp, host));
                let _ = s
                    .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, port_buf[0], port_buf[1]])
                    .await;
                let mut hold = [0u8; 16];
                let _ = tokio::time::timeout(Duration::from_secs(3), s.read(&mut hold)).await;
            });
        }
    });

    // Local TCP target so DIRECT connection to domestic.example (matched via geoip-cn) succeeds and stays tracked.
    let direct_target = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let direct_port = direct_target.local_addr()?.port();
    let direct_task = tokio::spawn(async move {
        let mut accepted = vec![];
        while let Ok((s, _)) = direct_target.accept().await {
            accepted.push(s);
        }
    });

    let mix_port = TcpListener::bind("127.0.0.1:0")?.local_addr()?.port();
    let mut c = CoreConfig::default();
    c.default_channel.enabled = true;
    c.default_channel.mode = Mode::Smart;
    c.default_channel.fallback_policy = FallbackPolicy::DefaultProxy;
    c.default_channel.port = mix_port;
    c.subscriptions.push(SubscriptionSource {
        id: "s".into(),
        ..Default::default()
    });
    let node = ProxyNode {
        id: "n1".into(),
        subscription_id: "s".into(),
        protocol: "socks5".into(),
        name: "LocalProxy".into(),
        params: serde_json::from_value(serde_json::json!({
            "server": "127.0.0.1",
            "port": socks_port
        }))?,
        ..Default::default()
    };

    let mut comp = Compiler::new(tmp.path(), Topology::MultiProcess);
    comp.set_rule_dir(rules_dir.clone());
    let mut unit = comp
        .compile(&c, std::slice::from_ref(&node), &Default::default())?
        .remove(0);
    // Validate the real desktop config first, then point dns.nameserver at our local mock DNS.
    let mut engine = SubprocessEngine::new(&binary, tmp.path().join("run"));
    engine.validate(&unit)?;
    let mut cfg: serde_json::Value = serde_yaml_ng::from_str(&unit.yaml)?;
    assert_eq!(cfg["dns"]["nameserver"], serde_json::json!(["system"]));
    cfg["dns"]["nameserver"] = serde_json::json!([format!("127.0.0.1:{dns_port}")]);
    unit.yaml = serde_yaml_ng::to_string(&cfg)?;
    engine.validate(&unit)?;
    engine.start(&unit)?;
    confirm(&mut engine, &unit, Duration::from_secs(4)).await?;
    let ctrl = Controller::from(&unit);
    ctrl.select("default", "n1").await?;

    let open_connect = async |host: &str, port: u16| -> Result<tokio::net::TcpStream> {
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", mix_port)).await?;
        s.write_all(format!("CONNECT {host}:{port} HTTP/1.1\r\nHost: {host}:{port}\r\n\r\n").as_bytes())
            .await?;
        let mut resp = [0u8; 128];
        let n = tokio::time::timeout(Duration::from_secs(3), s.read(&mut resp)).await??;
        anyhow::ensure!(String::from_utf8_lossy(&resp[..n]).contains("200"));
        s.write_all(b"ping").await?;
        Ok(s)
    };

    let s1 = open_connect("known-overseas.example", 443).await?;
    let s2 = open_connect("domestic.example", direct_port).await?;
    let s3 = open_connect("overseas.example", 443).await?;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    let flows = loop {
        let list = ctrl.connections().await?;
        if list.len() >= 3 || tokio::time::Instant::now() >= deadline {
            break list;
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    };
    drop((s1, s2, s3));

    let find_flow = |host: &str| {
        flows
            .iter()
            .find(|f| f.metadata.get("host").and_then(|v| v.as_str()) == Some(host))
            .unwrap_or_else(|| panic!("missing flow for {host}: {flows:?}"))
    };
    let f_known = find_flow("known-overseas.example");
    assert_eq!(f_known.rule, "RuleSet");
    assert_eq!(f_known.rule_payload, "geosite-geolocation-!cn");
    assert!(f_known.chains.iter().any(|c| c == "default"));

    let f_cn = find_flow("domestic.example");
    assert_eq!(f_cn.rule, "RuleSet");
    assert_eq!(f_cn.rule_payload, "geoip-cn");
    assert_eq!(f_cn.chains, vec!["DIRECT"]);

    let f_overseas = find_flow("overseas.example");
    assert_eq!(f_overseas.rule, "Match");
    assert!(f_overseas.chains.iter().any(|c| c == "default"));

    // Known !cn domain never triggered local DNS; both proxied domains reached upstream by domain name (ATYP=3).
    assert!(
        !dns_queries.lock().unwrap().iter().any(|q| q == "known-overseas.example"),
        "known !cn domain must not query local DNS"
    );
    let seen_proxied = proxied.lock().unwrap().clone();
    assert!(seen_proxied.contains(&(3, "known-overseas.example".into())));
    assert!(seen_proxied.contains(&(3, "overseas.example".into())));
    assert!(!seen_proxied.iter().any(|(_, h)| h == "domestic.example"));

    engine.stop("default")?;

    // Also validate Direct fallback compiles and passes mihomo -t cleanly.
    c.default_channel.fallback_policy = FallbackPolicy::Direct;
    let direct_unit = comp.compile(&c, &[node], &Default::default())?.remove(0);
    engine.validate(&direct_unit)?;

    dns_task.abort();
    socks_task.abort();
    direct_task.abort();
    Ok(())
}
