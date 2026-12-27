use crate::{compiler::ChannelUnit, controller::Controller};
use anyhow::{Context, Result, ensure};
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
    fn reload(&mut self, old: &ChannelUnit, new: &ChannelUnit) -> Result<()> {
        self.stop(&old.id)?;
        self.start(new)
    }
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
    #[cfg(windows)]
    job: Option<std::os::windows::io::OwnedHandle>,
}
impl SubprocessEngine {
    pub fn new(binary: impl Into<PathBuf>, home: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
            home: home.into(),
            children: BTreeMap::new(),
            #[cfg(windows)]
            job: None,
        }
    }
    #[cfg(windows)]
    fn ensure_job(&mut self) -> Result<()> {
        if self.job.is_none() {
            self.job = Some(create_job()?);
        }
        Ok(())
    }
    fn spawn(&mut self, dir: &Path, u: &ChannelUnit, validate: bool) -> Result<Child> {
        #[cfg(windows)]
        self.ensure_job()?;
        std::fs::create_dir_all(dir)?;
        // Never persist rendered credentials or expose them in the command line.
        let cfg: serde_json::Value = serde_yaml_ng::from_str(&u.yaml)?;
        let mut cmd = Command::new(&self.binary);
        // Strip mihomo env overrides so CLASH_CONFIG_STRING or controller overrides cannot bypass stdin config.
        for key in [
            "CLASH_HOME_DIR",
            "CLASH_CONFIG_FILE",
            "CLASH_CONFIG_STRING",
            "CLASH_AGE_SECRET_KEY",
            "CLASH_OVERRIDE_EXTERNAL_UI_DIR",
            "CLASH_OVERRIDE_EXTERNAL_CONTROLLER",
            "CLASH_OVERRIDE_EXTERNAL_CONTROLLER_TLS",
            "CLASH_OVERRIDE_EXTERNAL_CONTROLLER_UNIX",
            "CLASH_OVERRIDE_EXTERNAL_CONTROLLER_PIPE",
            "CLASH_OVERRIDE_EXTERNAL_CONTROLLER_ROUTING_MARK",
            "CLASH_OVERRIDE_SECRET",
            "CLASH_POST_UP",
            "CLASH_POST_DOWN",
        ] {
            cmd.env_remove(key);
        }
        // Local pipes bypass bearer authentication. Never fall back to mihomo's BU ACL.
        // Hide the console subsystem window so Windows 11 does not pop up an empty terminal.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
            cmd.creation_flags(CREATE_NO_WINDOW);
            cmd.env("LISTEN_NAMEDPIPE_SDDL", pipe_sddl()?);
        }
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
        let mut child = cmd
            .spawn()
            .with_context(|| format!("spawn mihomo (channel={})", u.id))?;
        #[cfg(windows)]
        if let Some(job) = self.job.as_ref()
            && let Err(e) = assign_job(job, &child)
        {
            let _ = terminate(&mut child);
            return Err(e.context(format!("channel={}", u.id)));
        }
        let Some(mut stdin) = child.stdin.take() else {
            let _ = terminate(&mut child);
            anyhow::bail!("missing mihomo stdin (channel={})", u.id);
        };
        if let Err(e) = stdin.write_all(u.yaml.as_bytes()) {
            let _ = terminate(&mut child);
            return Err(anyhow::Error::new(e)
                .context(format!("write mihomo stdin config (channel={})", u.id)));
        }
        Ok(child)
    }
}
#[cfg(windows)]
fn create_job() -> Result<std::os::windows::io::OwnedHandle> {
    use std::{
        io::Error,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        ptr::{from_ref, null},
    };
    use windows_sys::Win32::System::JobObjects::{
        CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    // SAFETY: null attributes/name create an anonymous non-inheritable job owned by OwnedHandle.
    // JOBOBJECT_EXTENDED_LIMIT_INFORMATION is a plain C struct; zero-initialization is valid.
    unsafe {
        let raw = CreateJobObjectW(null(), null());
        if raw.is_null() {
            return Err(Error::last_os_error()).context("create windows job object");
        }
        let job = OwnedHandle::from_raw_handle(raw);
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(
            job.as_raw_handle(),
            JobObjectExtendedLimitInformation,
            from_ref(&info).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ) == 0
        {
            return Err(Error::last_os_error())
                .context("configure windows job object kill-on-close");
        }
        Ok(job)
    }
}
#[cfg(windows)]
fn assign_job(job: &std::os::windows::io::OwnedHandle, child: &Child) -> Result<()> {
    use std::{io::Error, os::windows::io::AsRawHandle};
    use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
    // SAFETY: both handles remain open and valid for the duration of this call.
    if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0 {
        return Err(Error::last_os_error()).context("assign mihomo to windows job object");
    }
    Ok(())
}
#[cfg(windows)]
fn pipe_sddl() -> Result<String> {
    use std::{
        io::Error,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        ptr::null_mut,
    };
    use windows_sys::Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, LocalFree},
        Security::{
            Authorization::ConvertSidToStringSidW, GetTokenInformation, TOKEN_QUERY, TOKEN_USER,
            TokenUser,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    // SAFETY: the owned token and pointer-aligned buffer outlive all SID uses.
    // ConvertSidToStringSidW returns a NUL-terminated allocation owned by LocalFree.
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(Error::last_os_error().into());
        }
        let token = OwnedHandle::from_raw_handle(token);
        let mut len = 0;
        GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut len);
        let err = Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER as i32) {
            return Err(err.into());
        }
        let mut buf = vec![0usize; (len as usize).div_ceil(size_of::<usize>())];
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buf.as_mut_ptr().cast(),
            len,
            &mut len,
        ) == 0
        {
            return Err(Error::last_os_error().into());
        }
        let user = &*buf.as_ptr().cast::<TOKEN_USER>();
        let mut sid = null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut sid) == 0 {
            return Err(Error::last_os_error().into());
        }
        let mut n = 0;
        while *sid.add(n) != 0 {
            n += 1;
        }
        let value = String::from_utf16(std::slice::from_raw_parts(sid, n));
        LocalFree(sid.cast());
        Ok(format!("D:P(A;;GA;;;{})(A;;GA;;;SY)", value?))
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
    if let Err(e) = child.kill()
        && child.try_wait()?.is_none()
    {
        return Err(e.into());
    }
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
                ensure!(
                    status.success(),
                    "mihomo rejected configuration (channel={}, exit={:?})",
                    u.id,
                    status.code()
                );
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        terminate(&mut process)?;
        anyhow::bail!("validation timeout (channel={})", u.id)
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
        if let Some(child) = self.children.get_mut(id) {
            terminate(child)?;
            self.children.remove(id);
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
    fn reload(&mut self, old: &ChannelUnit, new: &ChannelUnit) -> Result<()> {
        self.events.push(format!("reload:{}", old.id));
        self.stop(&old.id)?;
        self.start(new)
    }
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
#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

    #[test]
    fn job_object_kills_child_on_drop() -> Result<()> {
        let job = create_job()?;
        let mut child = Command::new("cmd.exe")
            .args(["/C", "ping", "-n", "30", "127.0.0.1"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        if let Err(e) = assign_job(&job, &child) {
            let _ = terminate(&mut child);
            return Err(e);
        }
        assert!(child.try_wait()?.is_none(), "child should still be running");
        drop(job);
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if child.try_wait()?.is_some() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let _ = terminate(&mut child);
        anyhow::bail!("child survived job handle drop")
    }
}
