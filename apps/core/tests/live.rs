//! Set MIHOMO_BIN to run against a verified upstream binary. Never contacts a real exit.
use anyhow::Result;
use std::{net::TcpListener, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use zelu_core::{compiler::*, controller::Controller, engine::*, healer::confirm, proto::*};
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
    for t in [Topology::SingleInstance, Topology::MultiProcess] {
        let units = Compiler::new(tmp.path(), t).compile(&c, &[], &Default::default())?;
        for u in &units {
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
