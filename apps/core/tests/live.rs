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
