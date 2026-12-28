use anyhow::Result;
use std::sync::{Arc, Mutex};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use vobo_core::{diagnostics::Diagnostics, proto::*, store::*, subscription::refresh, sysproxy::*};
#[derive(Clone, Default)]
struct Fake(Arc<Mutex<Snapshot>>);
impl SystemSettings for Fake {
    fn read(&self, _: Option<&str>) -> Result<Snapshot> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn write(&self, s: &Snapshot) -> Result<()> {
        *self.0.lock().unwrap() = s.clone();
        Ok(())
    }
}
#[test]
fn proxy_parse_restore_and_drop() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let store = Store::new(tmp.path())?;
    let old = Snapshot {
        web: parse(
            "Enabled: Yes\nServer: example.com\nPort: 8080\nAuthenticated Proxy Enabled: 0",
        )?,
        bypass: vec!["example.com".into()],
        ..Default::default()
    };
    assert_eq!(old.web.port, 8080);
    assert!(old.web.enabled);
    let fake = Fake::default();
    fake.write(&old)?;
    let mut guard = Guard::new(store.clone(), fake.clone())?;
    guard.enable(7890)?;
    assert!(fake.read(None)?.owns(7890));
    assert!(fake.read(None)?.bypass.len() > 20);
    drop(guard);
    assert_eq!(fake.read(None)?, old);
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    drop(listener);
    store.save(SYSTEM, &serde_json::json!({"original":old,"port":port}))?;
    fake.write(&old.routed(port))?;
    let _restored = Guard::new(store, fake.clone())?;
    assert_eq!(fake.read(None)?, old);
    Ok(())
}
#[test]
fn atomic_permissions_and_logs() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let store = Store::new(tmp.path())?;
    store.save(CONFIG, &1)?;
    store.save(CONFIG, &2)?;
    assert_eq!(store.load::<u32>(CONFIG)?, 2);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(tmp.path().join(CONFIG))?
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    let dir = tmp.path().join("logs");
    std::fs::create_dir(&dir)?;
    std::fs::write(dir.join("1.log"), b"expired")?;
    let mut logs = Diagnostics::open(dir.clone())?;
    assert!(!dir.join("1.log").exists());
    logs.log("warn",r#"https://u:private@example.com/path?token=private password=private Authorization: Bearer private {"password":"private key"}"#)?;
    assert!(!logs.logs()[0].message.contains("private"));
    let file = std::fs::read_dir(dir)?.next().unwrap()?.path();
    assert!(!std::fs::read_to_string(file)?.contains("private"));
    for i in 0..350 {
        logs.record(TrafficSnapshot {
            up: i,
            ..Default::default()
        })
    }
    assert_eq!(logs.history()[0].up, 50);
    Ok(())
}
async fn serve(body: &'static str) -> Result<(String, tokio::task::JoinHandle<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let task = tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let mut buf = [0; 2048];
        let _ = s.read(&mut buf).await.unwrap();
        let response = format!(
            "HTTP/1.1 200 OK\r\nSubscription-Userinfo: total=42\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        s.write_all(response.as_bytes()).await.unwrap();
    });
    Ok((format!("http://{addr}"), task))
}
#[tokio::test]
async fn fallback_then_preserve_cache() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let store = Store::new(tmp.path())?;
    let c = CoreConfig {
        exits: vec![ResidentialExit::default()],
        rules: vec![CustomRule::default()],
        ..Default::default()
    };
    store.save(CONFIG, &c)?;
    let (url, first) = serve("proxies: []").await?;
    let (proxy, second) =
        serve("proxies:\n - {name: HK, type: socks5, server: example.com, port: 80}").await?;
    let source = SubscriptionSource {
        id: "s".into(),
        url,
        ..Default::default()
    };
    let cache = refresh(&store, &source, Some(&proxy), false).await?;
    first.await?;
    second.await?;
    assert_eq!(cache["s"].userinfo.as_ref().unwrap().total, 42);
    let bytes = std::fs::read(tmp.path().join(CACHE))?;
    assert!(refresh(&store, &source, Some(&proxy), true).await.is_err());
    assert_eq!(std::fs::read(tmp.path().join(CACHE))?, bytes);
    assert_eq!(store.load::<CoreConfig>(CONFIG)?, c);
    Ok(())
}
#[test]
fn encrypted_migration_and_authentication() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let plain = Store::new(dir.path())?;
    let sealed = Store::encrypted(dir.path(), [1; 32])?;
    for key in [CONFIG, CACHE, LKG, SELECTED, SYSTEM] {
        plain.save(key, &"sensitive")?;
        assert_eq!(sealed.load::<String>(key)?, "sensitive");
        let path = dir.path().join(key);
        let first = std::fs::read(&path)?;
        assert!(!String::from_utf8_lossy(&first).contains("sensitive"));
        assert!(plain.load::<String>(key).is_err());
        assert!(
            Store::encrypted(dir.path(), [2; 32])?
                .load::<String>(key)
                .is_err()
        );
        sealed.save(key, &"sensitive")?;
        let mut bytes = std::fs::read(&path)?;
        assert_ne!(bytes, first);
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(path, bytes)?;
        assert!(sealed.load::<String>(key).is_err());
    }
    Ok(())
}
#[test]
fn legacy_encrypted_migrates_to_plain_json() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let sealed = Store::encrypted(dir.path(), [9; 32])?;
    sealed.save(CONFIG, &CoreConfig::default())?;
    sealed.save(SYSTEM, &"snap")?;
    assert!(Store::has_legacy_files(dir.path()));
    // Wrong key fails without corrupting files.
    assert!(
        Store::plain_with_legacy(dir.path(), Some([1; 32]))?
            .migrate_all_legacy()
            .is_err()
    );
    assert!(Store::has_legacy_files(dir.path()));
    // Valid legacy key migrates all files to plain 0600 JSON.
    let migrated = Store::plain_with_legacy(dir.path(), Some([9; 32]))?;
    assert_eq!(migrated.migrate_all_legacy()?, 2);
    assert!(!Store::has_legacy_files(dir.path()));
    // Subsequent opens need no key at all.
    let plain = Store::new(dir.path())?;
    assert_eq!(plain.load::<CoreConfig>(CONFIG)?, CoreConfig::default());
    assert_eq!(plain.load::<String>(SYSTEM)?, "snap");
    Ok(())
}
