use crate::{compiler::ChannelUnit, controller::Controller, store::atomic};
use anyhow::{Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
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
    fn command(&self, dir: &Path, u: &ChannelUnit) -> Result<Command> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("config.yaml");
        atomic(&path, u.yaml.as_bytes())?;
        let mut cmd = Command::new(&self.binary);
        cmd.arg("-d")
            .arg(dir)
            .arg("-f")
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        Ok(cmd)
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
        let mut process = self.command(tmp.path(), u)?.arg("-t").spawn()?;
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
        let child = self.command(&self.home.join(&u.id), u)?.spawn()?;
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
