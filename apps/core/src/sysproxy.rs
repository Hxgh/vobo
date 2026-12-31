use crate::store::{SYSTEM, Store};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
#[derive(Default, Serialize, Deserialize, PartialEq, Clone, Debug)]
pub struct Proxy {
    pub enabled: bool,
    pub server: String,
    pub port: u16,
    pub authenticated: bool,
}
#[derive(Default, Serialize, Deserialize, PartialEq, Clone, Debug)]
pub struct Snapshot {
    pub service: String,
    pub web: Proxy,
    pub secure: Proxy,
    pub bypass: Vec<String>,
    pub win_enabled: Option<u32>,
    pub win_server: Option<String>,
    pub win_bypass: Option<String>,
}
#[derive(Serialize, Deserialize)]
struct Backup {
    original: Snapshot,
    port: u16,
}
pub fn parse(s: &str) -> Result<Proxy> {
    let mut p = Proxy::default();
    ensure!(s.contains("Enabled:"), "unknown networksetup response");
    for line in s.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let v = v.trim();
            match k.trim() {
                "Enabled" => p.enabled = v == "Yes",
                "Server" => p.server = v.into(),
                "Port" => p.port = v.parse()?,
                "Authenticated Proxy Enabled" => p.authenticated = matches!(v, "1" | "Yes"),
                _ => (),
            }
        }
    }
    Ok(p)
}
pub fn bypass() -> Vec<String> {
    let mut list = [
        "localhost",
        "*.local",
        "127.*",
        "10.*",
        "192.168.*",
        "169.254.*",
        "::1",
        "fc00::/7",
        "fe80::/10",
    ]
    .map(str::to_string)
    .to_vec();
    list.extend((16..=31).map(|n| format!("172.{n}.*")));
    list
}
impl Snapshot {
    pub fn routed(&self, port: u16) -> Self {
        let proxy = Proxy {
            enabled: true,
            server: "127.0.0.1".into(),
            port,
            authenticated: false,
        };
        let mut list: Vec<String> = self
            .bypass
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("<local>"))
            .map(str::to_string)
            .collect();
        list.extend(bypass());
        list.sort();
        list.dedup();
        Self {
            service: self.service.clone(),
            web: proxy.clone(),
            secure: proxy,
            bypass: list.clone(),
            win_enabled: Some(1),
            win_server: Some(format!("127.0.0.1:{port}")),
            win_bypass: Some(format!("<local>;{}", list.join(";"))),
        }
    }
    pub fn owns(&self, port: u16) -> bool {
        [&self.web, &self.secure]
            .iter()
            .any(|p| p.enabled && p.server == "127.0.0.1" && p.port == port)
            || self.win_enabled == Some(1) && self.win_server == Some(format!("127.0.0.1:{port}"))
    }
}
pub trait SystemSettings: Send {
    fn read(&self, service: Option<&str>) -> Result<Snapshot>;
    fn write(&self, s: &Snapshot) -> Result<()>;
}
pub struct Native;
#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use anyhow::Context;
    pub(super) fn command(program: &str) -> std::process::Command {
        let mut cmd = std::process::Command::new(program);
        cmd.env_clear()
            .env("LANG", "C")
            .env("LC_ALL", "C")
            .current_dir("/");
        cmd
    }
    fn run(args: &[&str]) -> Result<String> {
        let o = command("/usr/sbin/networksetup").args(args).output()?;
        ensure!(o.status.success(), "networksetup failed");
        Ok(String::from_utf8(o.stdout)?)
    }
    fn active() -> Result<String> {
        let route = command("/sbin/route")
            .args(["-n", "get", "default"])
            .output()?;
        let text = String::from_utf8(route.stdout)?;
        let dev = text
            .lines()
            .find_map(|s| s.trim().strip_prefix("interface: "))
            .context("no default interface")?;
        let list = run(&["-listnetworkserviceorder"])?;
        let mut name = None;
        for l in list.lines() {
            if l.contains(&format!("Device: {dev})")) {
                return name.context("missing service");
            }
            if let Some((_, s)) = l.split_once(") ") {
                name = Some(s.to_string());
            }
        }
        anyhow::bail!("no active service")
    }
    impl SystemSettings for Native {
        fn read(&self, service: Option<&str>) -> Result<Snapshot> {
            let service = match service {
                Some(s) => s.to_owned(),
                None => active()?,
            };
            let web = parse(&run(&["-getwebproxy", &service])?)?;
            let secure = parse(&run(&["-getsecurewebproxy", &service])?)?;
            let bypass = run(&["-getproxybypassdomains", &service])?
                .lines()
                .filter(|s| !s.starts_with("There aren't"))
                .map(str::to_string)
                .collect();
            Ok(Snapshot {
                service,
                web,
                secure,
                bypass,
                ..Default::default()
            })
        }
        fn write(&self, s: &Snapshot) -> Result<()> {
            for (name, p) in [("webproxy", &s.web), ("securewebproxy", &s.secure)] {
                let set = format!("-set{name}");
                run(&[&set, &s.service, &p.server, &p.port.to_string(), "off"])?;
                run(&[
                    &format!("{set}state"),
                    &s.service,
                    if p.enabled { "on" } else { "off" },
                ])?;
            }
            let mut args = vec!["-setproxybypassdomains", &s.service];
            args.extend(s.bypass.iter().map(String::as_str));
            if args.len() == 2 {
                args.push("Empty");
            }
            run(&args)?;
            Ok(())
        }
    }
}
#[cfg(windows)]
mod windows {
    use super::*;
    use winreg::{RegKey, enums::*};
    #[link(name = "wininet")]
    unsafe extern "system" {
        fn InternetSetOptionW(
            handle: usize,
            option: u32,
            buffer: *mut std::ffi::c_void,
            len: u32,
        ) -> i32;
    }
    fn key() -> Result<RegKey> {
        Ok(RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(
            r"Software\Microsoft\Windows\CurrentVersion\Internet Settings",
            KEY_READ | KEY_WRITE,
        )?)
    }
    impl SystemSettings for Native {
        fn read(&self, _: Option<&str>) -> Result<Snapshot> {
            let k = key()?;
            let win_bypass: Option<String> = k.get_value("ProxyOverride").ok();
            Ok(Snapshot {
                win_enabled: k.get_value("ProxyEnable").ok(),
                win_server: k.get_value("ProxyServer").ok(),
                bypass: win_bypass
                    .as_deref()
                    .unwrap_or("")
                    .split(';')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from)
                    .collect(),
                win_bypass,
                ..Default::default()
            })
        }
        fn write(&self, s: &Snapshot) -> Result<()> {
            let k = key()?;
            macro_rules! put {
                ($name:literal,$val:expr) => {
                    if let Some(v) = &$val {
                        k.set_value($name, v)?;
                    } else if let Err(e) = k.delete_value($name)
                        && e.kind() != std::io::ErrorKind::NotFound
                    {
                        return Err(e.into());
                    }
                };
            }
            put!("ProxyServer", s.win_server);
            put!("ProxyOverride", s.win_bypass);
            put!("ProxyEnable", s.win_enabled);
            for opt in [39, 37] {
                // SAFETY: both notification options require a null handle and no input buffer.
                ensure!(
                    unsafe { InternetSetOptionW(0, opt, std::ptr::null_mut(), 0) } != 0,
                    "WinINet update failed"
                );
            }
            Ok(())
        }
    }
}
#[cfg(not(any(target_os = "macos", windows)))]
impl SystemSettings for Native {
    fn read(&self, _: Option<&str>) -> Result<Snapshot> {
        anyhow::bail!("unsupported platform")
    }
    fn write(&self, _: &Snapshot) -> Result<()> {
        anyhow::bail!("unsupported platform")
    }
}
pub struct Guard<S: SystemSettings = Native> {
    store: Store,
    settings: S,
    backup: Option<Backup>,
}
impl<S: SystemSettings> Guard<S> {
    pub fn new(store: Store, settings: S) -> Result<Self> {
        if let Some(b) = store.load::<Option<Backup>>(SYSTEM)? {
            let current = settings.read(Some(&b.original.service))?;
            if current.owns(b.port) {
                ensure!(
                    std::net::TcpStream::connect(("127.0.0.1", b.port)).is_err(),
                    "another proxy is active"
                );
                settings.write(&b.original)?;
            }
            store.save(SYSTEM, &())?;
        }
        Ok(Self {
            store,
            settings,
            backup: None,
        })
    }
    pub fn port(&self) -> Option<u16> {
        self.backup.as_ref().map(|b| b.port)
    }
    pub fn enable(&mut self, port: u16) -> Result<()> {
        if self.port() == Some(port) {
            if let Some(b) = &self.backup {
                let current = self.settings.read(Some(&b.original.service))?;
                if current.owns(port) {
                    return Ok(());
                }
            }
            self.backup = None;
        }
        self.restore()?;
        let original = self.settings.read(None)?;
        ensure!(
            !original.web.authenticated && !original.secure.authenticated,
            "cannot safely restore authenticated proxy"
        );
        let next = original.routed(port);
        let b = Backup { original, port };
        self.store.save(SYSTEM, &b)?;
        self.backup = Some(b);
        if let Err(e) = self.settings.write(&next) {
            if let Some(b) = &self.backup
                && self.settings.write(&b.original).is_ok()
            {
                let _ = self.store.save(SYSTEM, &());
                self.backup = None;
            }
            return Err(e);
        }
        Ok(())
    }
    pub fn restore(&mut self) -> Result<()> {
        if let Some(b) = &self.backup {
            let current = self.settings.read(Some(&b.original.service))?;
            if current.owns(b.port) {
                self.settings.write(&b.original)?;
            }
            self.store.save(SYSTEM, &())?;
            self.backup = None;
        }
        Ok(())
    }
}
impl<S: SystemSettings> Drop for Guard<S> {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    struct PartialFail {
        state: Arc<Mutex<(Snapshot, bool)>>,
    }
    impl SystemSettings for PartialFail {
        fn read(&self, _: Option<&str>) -> Result<Snapshot> {
            Ok(self.state.lock().unwrap().0.clone())
        }
        fn write(&self, s: &Snapshot) -> Result<()> {
            let mut g = self.state.lock().unwrap();
            if g.1 {
                g.1 = false;
                // Simulate partial Windows registry update before ProxyEnable=1.
                g.0.win_server = s.win_server.clone();
                g.0.win_bypass = s.win_bypass.clone();
                anyhow::bail!("partial write failure");
            }
            g.0 = s.clone();
            Ok(())
        }
    }

    #[test]
    fn enable_restores_original_on_partial_write_failure() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let store = Store::new(tmp.path())?;
        let original = Snapshot {
            service: "Wi-Fi".into(),
            win_enabled: Some(0),
            win_server: Some("192.0.2.10:8080".into()),
            ..Default::default()
        };
        let state = Arc::new(Mutex::new((original.clone(), true)));
        let mut guard = Guard::new(
            store.clone(),
            PartialFail {
                state: state.clone(),
            },
        )?;
        assert!(guard.enable(17890).is_err());
        assert_eq!(state.lock().unwrap().0, original);
        assert!(guard.port().is_none());
        assert!(store.load::<Option<Backup>>(SYSTEM)?.is_none());
        Ok(())
    }

    #[test]
    fn routed_bypass_dedups_local_and_drops_empty_entries() {
        let base = Snapshot {
            bypass: vec![
                "".into(),
                "  ".into(),
                "<local>".into(),
                "example.com".into(),
                "localhost".into(),
            ],
            ..Default::default()
        };
        let routed = base.routed(7890);
        assert!(!routed.bypass.iter().any(|s| s.is_empty() || s.eq_ignore_ascii_case("<local>")));
        assert!(routed.bypass.iter().any(|s| s == "example.com"));
        let win = routed.win_bypass.unwrap();
        assert!(win.starts_with("<local>;"));
        assert!(!win.contains(";;"));
        assert_eq!(win.matches("<local>").count(), 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_sysproxy_command_isolates_env_and_cwd() -> Result<()> {
        let exe = std::env::current_exe()?;
        let out = std::process::Command::new(exe)
            .args([
                "--ignored",
                "--exact",
                "sysproxy::tests::macos_sysproxy_command_stage_parent",
                "--nocapture",
            ])
            .env("T3CODE_THREAD_ID", "thread-dirty-test")
            .env("ANTIGRAVITY_AGENT", "1")
            .env("HTTP_PROXY", "http://127.0.0.1:7898")
            .env("VOBO_TEST_SECRET", "secret-token")
            .output()?;
        ensure!(
            out.status.success(),
            "sysproxy stage_parent failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn macos_sysproxy_command_stage_parent() -> Result<()> {
        let exe = std::path::absolute(std::env::current_exe()?)?;
        let exe = exe.to_str().expect("UTF-8 test binary path");
        let out = mac::command(exe)
            .args([
                "--ignored",
                "--exact",
                "sysproxy::tests::macos_sysproxy_command_stage_dump",
                "--nocapture",
            ])
            .output()?;
        ensure!(
            out.status.success(),
            "sysproxy stage_dump failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        let stdout = String::from_utf8(out.stdout)?;
        let payload = stdout
            .lines()
            .find_map(|line| line.strip_prefix("VOBO_SYSPROXY_DUMP:"))
            .expect("missing VOBO_SYSPROXY_DUMP marker");
        let dump: serde_json::Value = serde_json::from_str(payload)?;
        assert_eq!(dump["cwd"].as_str(), Some("/"));
        let env_map = dump["env"].as_object().expect("missing env object");
        assert_eq!(env_map.get("LANG").and_then(|v| v.as_str()), Some("C"));
        assert_eq!(env_map.get("LC_ALL").and_then(|v| v.as_str()), Some("C"));
        for k in env_map.keys() {
            // CoreFoundation linked into the test binary synthesizes __CF_USER_TEXT_ENCODING
            // during dyld init even when execve receives a cleared environment.
            assert!(
                matches!(k.as_str(), "LANG" | "LC_ALL" | "__CF_USER_TEXT_ENCODING"),
                "unexpected env var inherited by child: {k} (all: {env_map:?})"
            );
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn macos_sysproxy_command_stage_dump() -> Result<()> {
        let cwd = std::env::current_dir()?.to_string_lossy().into_owned();
        let env: std::collections::BTreeMap<String, String> = std::env::vars_os()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
            .collect();
        println!(
            "VOBO_SYSPROXY_DUMP:{}",
            serde_json::json!({"cwd": cwd, "env": env})
        );
        Ok(())
    }
}
