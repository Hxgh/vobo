use crate::{compiler::ChannelUnit, controller::Controller};
use anyhow::{Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};
pub trait EngineAdapter: Send {
    fn validate(&mut self, u: &ChannelUnit) -> Result<()>;
    fn start(&mut self, u: &ChannelUnit) -> Result<()>;
    fn stop(&mut self, id: &str) -> Result<()>;
    fn is_alive(&mut self, id: &str) -> bool;
    fn healthy(&mut self, u: &ChannelUnit) -> impl Future<Output = bool> + Send {
        async move {
            if !self.is_alive(&u.id) || Controller::from(u).version().await.is_err() {
                return false;
            }
            // mihomo -t checks configuration syntax, not provider initialization.
            if u.yaml.contains("rule-providers:") {
                let Ok(data) = Controller::from(u).rule_providers().await else {
                    return false;
                };
                if !crate::rules::SETS.iter().all(|name| {
                    data["providers"][name]["ruleCount"]
                        .as_u64()
                        .is_some_and(|n| n > 0)
                }) {
                    return false;
                }
            }
            for addr in &u.sockets {
                if tokio::net::TcpStream::connect(addr).await.is_err() {
                    return false;
                }
            }
            true
        }
    }
}
pub struct SubprocessEngine {
    binary: PathBuf,
    home: PathBuf,
    children: BTreeMap<String, Child>,
}
impl SubprocessEngine {
    pub fn new(binary: impl Into<PathBuf>, home: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
            home: home.into(),
            children: BTreeMap::new(),
        }
    }
    fn spawn(&self, dir: &Path, u: &ChannelUnit, validate: bool) -> Result<Child> {
        std::fs::create_dir_all(dir)?;
        // Never persist rendered credentials or expose them in the command line.
        let cfg: serde_json::Value = serde_yaml_ng::from_str(&u.yaml)?;
        let mut cmd = Command::new(&self.binary);
        if let Some(path) = cfg["rule-providers"]["geosite-cn"]["path"]
            .as_str()
            .and_then(|p| Path::new(p).parent())
        {
            cmd.env("SAFE_PATHS", path);
        }
        if validate {
            cmd.arg("-t");
        }
        cmd.arg("-d")
            .arg(dir)
            .arg("-f")
            .arg("-")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let mut child = cmd.spawn()?;
        if let Err(e) = child.stdin.take().unwrap().write_all(u.yaml.as_bytes()) {
            let _ = terminate(&mut child);
            return Err(e.into());
        }
        Ok(child)
    }
}
fn terminate(child: &mut Child) -> Result<()> {
    if child.try_wait()?.is_some() {
        return Ok(());
    }
    #[cfg(unix)]
    {
        // SAFETY: the unreaped child still owns its PID.
        unsafe {
            libc::kill(child.id() as i32, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if child.try_wait()?.is_some() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    let _ = child.kill();
    child.wait()?;
    Ok(())
}
impl EngineAdapter for SubprocessEngine {
    fn validate(&mut self, u: &ChannelUnit) -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let mut process = self.spawn(tmp.path(), u, true)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if let Some(status) = process.try_wait()? {
                ensure!(status.success(), "mihomo rejected configuration");
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        terminate(&mut process)?;
        anyhow::bail!("validation timeout")
    }
    fn start(&mut self, u: &ChannelUnit) -> Result<()> {
        self.stop(&u.id)?;
        // A successful TCP connect alone can belong to an unrelated listener.
        for addr in &u.sockets {
            drop(std::net::TcpListener::bind(addr)?);
        }
        let child = self.spawn(&self.home.join(&u.id), u, false)?;
        self.children.insert(u.id.clone(), child);
        Ok(())
    }
    fn stop(&mut self, id: &str) -> Result<()> {
        if let Some(mut child) = self.children.remove(id) {
            terminate(&mut child)?;
        }
        Ok(())
    }
    fn is_alive(&mut self, id: &str) -> bool {
        self.children
            .get_mut(id)
            .is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    }
}
impl Drop for SubprocessEngine {
    fn drop(&mut self) {
        for c in self.children.values_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}
#[derive(Default)]
pub struct MockEngine {
    pub active: BTreeMap<String, String>,
    pub events: Vec<String>,
    pub invalid: BTreeSet<String>,
    pub fail_next_start: BTreeSet<String>,
    pub unhealthy: BTreeSet<String>,
    pub unhealthy_next_start: BTreeSet<String>,
    pub stalled: BTreeSet<String>,
}
impl EngineAdapter for MockEngine {
    fn validate(&mut self, u: &ChannelUnit) -> Result<()> {
        self.events.push(format!("validate:{}", u.id));
        ensure!(!self.invalid.contains(&u.id), "invalid");
        Ok(())
    }
    fn start(&mut self, u: &ChannelUnit) -> Result<()> {
        self.events.push(format!("start:{}", u.id));
        ensure!(!self.fail_next_start.remove(&u.id), "start failed");
        if self.unhealthy_next_start.remove(&u.id) {
            self.stalled.insert(u.id.clone());
        }
        self.active.insert(u.id.clone(), u.yaml.clone());
        Ok(())
    }
    fn stop(&mut self, id: &str) -> Result<()> {
        self.events.push(format!("stop:{id}"));
        self.active.remove(id);
        self.stalled.remove(id);
        Ok(())
    }
    fn is_alive(&mut self, id: &str) -> bool {
        self.active.contains_key(id)
    }
    async fn healthy(&mut self, u: &ChannelUnit) -> bool {
        self.is_alive(&u.id) && !self.unhealthy.contains(&u.id) && !self.stalled.contains(&u.id)
    }
}
