use crate::{compiler::ChannelUnit, controller::Controller};
use anyhow::{Context, Result, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    io::Write,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

#[cfg(not(windows))]
const MIHOMO_ENV_ALLOWLIST: &[&str] = &["HOME", "TMPDIR"];

#[cfg(windows)]
const MIHOMO_ENV_ALLOWLIST: &[&str] = &[
    "SystemRoot",
    "WINDIR",
    "USERPROFILE",
    "TEMP",
    "TMP",
    "APPDATA",
    "LOCALAPPDATA",
    "PROGRAMDATA",
];

fn safe_paths_from_config(cfg: &serde_json::Value) -> Result<Option<OsString>> {
    let Some(providers) = cfg.get("rule-providers").and_then(|v| v.as_object()) else {
        return Ok(None);
    };
    let mut dirs = BTreeSet::new();
    for provider in providers.values() {
        if provider.get("type").and_then(|v| v.as_str()) != Some("file") {
            continue;
        }
        if let Some(parent) = provider
            .get("path")
            .and_then(|v| v.as_str())
            .and_then(|p| Path::new(p).parent())
            .filter(|p| !p.as_os_str().is_empty())
        {
            dirs.insert(std::path::absolute(parent)?);
        }
    }
    if dirs.is_empty() {
        return Ok(None);
    }
    Ok(Some(
        std::env::join_paths(&dirs).context("encode SAFE_PATHS")?,
    ))
}

/// Default-deny subprocess environment for mihomo: clear inherited host/agent/proxy/CLASH_*
/// variables and restore only the minimal platform allowlist plus Vobo-owned controls.
fn apply_mihomo_env(cmd: &mut Command, safe_paths: Option<&OsStr>) -> Result<()> {
    cmd.env_clear();
    for key in MIHOMO_ENV_ALLOWLIST {
        if let Some(val) = std::env::var_os(key)
            && !val.is_empty()
        {
            cmd.env(key, val);
        }
    }
    #[cfg(windows)]
    {
        ensure!(
            std::env::var_os("SystemRoot").is_some_and(|v| !v.is_empty()),
            "missing SystemRoot environment variable"
        );
        // Local pipes bypass bearer authentication. Never fall back to mihomo's BU ACL.
        cmd.env("LISTEN_NAMEDPIPE_SDDL", pipe_sddl()?);
    }
    if let Some(paths) = safe_paths {
        cmd.env("SAFE_PATHS", paths);
    }
    Ok(())
}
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
        let dir = std::path::absolute(dir)?;
        std::fs::create_dir_all(&dir)?;
        let binary = std::path::absolute(&self.binary)?;
        // Never persist rendered credentials or expose them in the command line.
        let cfg: serde_json::Value = serde_yaml_ng::from_str(&u.yaml)?;
        let safe_paths = safe_paths_from_config(&cfg)?;
        let mut cmd = Command::new(&binary);
        apply_mihomo_env(&mut cmd, safe_paths.as_deref())?;
        // Hide the console subsystem window so Windows 11 does not pop up an empty terminal.
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        if validate {
            cmd.arg("-t");
        }
        cmd.current_dir(&dir)
            .arg("-d")
            .arg(&dir)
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
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const DIRTY_ENV: &[(&str, &str)] = &[
        ("T3CODE_THREAD_ID", "thread-dirty-test"),
        ("T3CODE_DESKTOP_HOST_SCOPE", "scope-dirty-test"),
        ("ANTIGRAVITY_AGENT", "1"),
        ("VOBO_TEST_SECRET", "super-secret-token"),
        ("HTTP_PROXY", "http://127.0.0.1:7898"),
        ("HTTPS_PROXY", "http://127.0.0.1:7898"),
        ("ALL_PROXY", "socks5://127.0.0.1:7898"),
        ("CLASH_CONFIG_STRING", "ZmFrZQ=="),
        ("CLASH_OVERRIDE_SECRET", "evil"),
        ("SKIP_SAFE_PATH_CHECK", "true"),
        ("SAFE_PATHS", "/evil/injected"),
        ("LISTEN_NAMEDPIPE_SDDL", "D:P(A;;GA;;;WD)"),
        ("SSL_CERT_FILE", "/evil/ca.pem"),
    ];

    fn is_allowed_key(key: &str) -> bool {
        #[cfg(windows)]
        {
            MIHOMO_ENV_ALLOWLIST
                .iter()
                .any(|allowed| allowed.eq_ignore_ascii_case(key))
        }
        #[cfg(not(windows))]
        {
            MIHOMO_ENV_ALLOWLIST.contains(&key)
        }
    }

    #[test]
    fn safe_paths_absent_without_file_rule_providers() -> Result<()> {
        assert_eq!(safe_paths_from_config(&json!({"mode": "rule"}))?, None);
        assert_eq!(
            safe_paths_from_config(&json!({
                "rule-providers": {
                    "remote": {"type": "http", "path": "/tmp/remote.mrs"}
                }
            }))?,
            None
        );
        Ok(())
    }

    #[test]
    fn safe_paths_handles_spaces_and_unicode() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let rule_dir = tmp.path().join("规则 目录 with spaces");
        std::fs::create_dir_all(&rule_dir)?;
        let cfg = json!({
            "rule-providers": {
                "geosite-cn": {
                    "type": "file",
                    "path": rule_dir.join("geosite-cn.mrs"),
                },
                "geoip-cn": {
                    "type": "file",
                    "path": rule_dir.join("geoip-cn.mrs"),
                }
            }
        });
        let encoded = safe_paths_from_config(&cfg)?.expect("SAFE_PATHS should be set");
        let expected = std::env::join_paths([std::path::absolute(&rule_dir)?])?;
        assert_eq!(encoded, expected);
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn safe_paths_rejects_list_separator_in_dir() {
        let cfg = json!({
            "rule-providers": {
                "geosite-cn": {
                    "type": "file",
                    "path": "/tmp/bad:dir/geosite-cn.mrs",
                }
            }
        });
        assert!(safe_paths_from_config(&cfg).is_err());
    }

    #[test]
    fn mihomo_env_isolation_strips_inherited_vars() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let exe = std::env::current_exe()?;
        let mut cmd = Command::new(exe);
        cmd.args([
            "--ignored",
            "--exact",
            "engine::tests::mihomo_env_isolation_stage_parent",
            "--nocapture",
        ])
        .env("VOBO_ENV_TEST_ROOT", tmp.path());
        for (k, v) in DIRTY_ENV {
            cmd.env(k, v);
        }
        let out = cmd.output()?;
        ensure!(
            out.status.success(),
            "stage_parent failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        Ok(())
    }

    #[test]
    #[ignore]
    fn mihomo_env_isolation_stage_parent() -> Result<()> {
        let root = PathBuf::from(
            std::env::var_os("VOBO_ENV_TEST_ROOT").context("missing VOBO_ENV_TEST_ROOT")?,
        );
        let exe = std::path::absolute(std::env::current_exe()?)?;

        let case_a = std::path::absolute(root.join("residential"))?;
        let case_b = std::path::absolute(root.join("default"))?;
        let rule_dir = std::path::absolute(root.join("规则 目录"))?;
        std::fs::create_dir_all(&case_a)?;
        std::fs::create_dir_all(&case_b)?;
        std::fs::create_dir_all(&rule_dir)?;
        let expected_safe_paths = std::env::join_paths([&rule_dir])?;

        for (case_dir, safe_paths) in [
            (&case_a, None),
            (&case_b, Some(expected_safe_paths.as_os_str())),
        ] {
            let mut cmd = Command::new(&exe);
            apply_mihomo_env(&mut cmd, safe_paths)?;
            cmd.current_dir(case_dir).args([
                "--ignored",
                "--exact",
                "engine::tests::mihomo_env_isolation_stage_dump",
                "--nocapture",
            ]);
            let out = cmd.output()?;
            ensure!(
                out.status.success(),
                "stage_dump failed:\nstdout:\n{}\nstderr:\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
            let stdout = String::from_utf8(out.stdout)?;
            let payload = stdout
                .lines()
                .find_map(|line| line.strip_prefix("VOBO_ENV_DUMP:"))
                .context("missing VOBO_ENV_DUMP marker")?;
            let dump: serde_json::Value = serde_json::from_str(payload)?;
            let actual_cwd = PathBuf::from(dump["cwd"].as_str().context("missing cwd")?);
            assert_eq!(
                std::fs::canonicalize(&actual_cwd)?,
                std::fs::canonicalize(case_dir)?
            );
            let env_map = dump["env"].as_object().context("missing env object")?;
            for (k, _) in DIRTY_ENV {
                if *k == "SAFE_PATHS" && safe_paths.is_some() {
                    continue;
                }
                #[cfg(windows)]
                if *k == "LISTEN_NAMEDPIPE_SDDL" {
                    continue;
                }
                assert!(
                    !env_map.keys().any(|ek| ek.eq_ignore_ascii_case(k)),
                    "dirty env var leaked into child: {k}"
                );
            }
            assert!(
                !env_map
                    .keys()
                    .any(|ek| ek.eq_ignore_ascii_case("VOBO_ENV_TEST_ROOT")),
                "test harness env var leaked into child"
            );
            for k in env_map.keys() {
                // On macOS, CoreFoundation linked into the test binary synthesizes
                // __CF_USER_TEXT_ENCODING during dyld init even when execve receives empty envp.
                let cf_synthesized =
                    cfg!(target_os = "macos") && k == "__CF_USER_TEXT_ENCODING";
                let expected_extra = (safe_paths.is_some() && k == "SAFE_PATHS")
                    || (cfg!(windows) && k.eq_ignore_ascii_case("LISTEN_NAMEDPIPE_SDDL"));
                assert!(
                    is_allowed_key(k) || expected_extra || cf_synthesized,
                    "unexpected env var inherited by child: {k}"
                );
            }
            if let Some(expected) = safe_paths {
                assert_eq!(
                    env_map.get("SAFE_PATHS").and_then(|v| v.as_str()),
                    Some(expected.to_string_lossy().as_ref())
                );
            } else {
                assert!(!env_map.contains_key("SAFE_PATHS"));
            }
            #[cfg(windows)]
            {
                let sddl = env_map
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("LISTEN_NAMEDPIPE_SDDL"))
                    .and_then(|(_, v)| v.as_str())
                    .context("missing LISTEN_NAMEDPIPE_SDDL")?;
                assert!(
                    sddl.starts_with("D:P(A;;GA;;;S-") && sddl.ends_with(")(A;;GA;;;SY)"),
                    "unexpected SDDL: {sddl}"
                );
            }
        }
        Ok(())
    }

    #[test]
    #[ignore]
    fn mihomo_env_isolation_stage_dump() -> Result<()> {
        let cwd = std::env::current_dir()?.to_string_lossy().into_owned();
        let env: BTreeMap<String, String> = std::env::vars_os()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.to_string_lossy().into_owned(),
                )
            })
            .collect();
        println!("VOBO_ENV_DUMP:{}", json!({"cwd": cwd, "env": env}));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn subprocess_engine_validate_isolates_env_and_cwd() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let exe = std::env::current_exe()?;
        let mut cmd = Command::new(exe);
        cmd.args([
            "--ignored",
            "--exact",
            "engine::tests::subprocess_engine_validate_stage_parent",
            "--nocapture",
        ])
        .env("VOBO_ENV_TEST_ROOT", tmp.path());
        for (k, v) in DIRTY_ENV {
            cmd.env(k, v);
        }
        let out = cmd.output()?;
        ensure!(
            out.status.success(),
            "validate stage_parent failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr),
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    #[ignore]
    fn subprocess_engine_validate_stage_parent() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let root = PathBuf::from(
            std::env::var_os("VOBO_ENV_TEST_ROOT").context("missing VOBO_ENV_TEST_ROOT")?,
        );
        let report_a = root.join("report-a.txt");
        let report_b = root.join("report-b.txt");
        let rule_dir = std::path::absolute(root.join("规则 目录"))?;
        std::fs::create_dir_all(&rule_dir)?;
        let make_fake = |name: &str, report: &Path| -> Result<PathBuf> {
            let script_path = root.join(name);
            let script = format!(
                "#!/bin/sh\n\
                 set -eu\n\
                 stdin_has_mode=no\n\
                 while IFS= read -r line || [ -n \"$line\" ]; do\n\
                   case \"$line\" in *mode:*) stdin_has_mode=yes ;; esac\n\
                 done\n\
                 {{\n\
                   printf 'ARGS=%s\\n' \"$*\"\n\
                   printf 'PWD=%s\\n' \"$(pwd)\"\n\
                   printf 'STDIN=%s\\n' \"$stdin_has_mode\"\n\
                   printf 'T3CODE_THREAD_ID=%s\\n' \"${{T3CODE_THREAD_ID-__UNSET__}}\"\n\
                   printf 'HTTP_PROXY=%s\\n' \"${{HTTP_PROXY-__UNSET__}}\"\n\
                   printf 'CLASH_CONFIG_STRING=%s\\n' \"${{CLASH_CONFIG_STRING-__UNSET__}}\"\n\
                   printf 'SKIP_SAFE_PATH_CHECK=%s\\n' \"${{SKIP_SAFE_PATH_CHECK-__UNSET__}}\"\n\
                   printf 'VOBO_TEST_SECRET=%s\\n' \"${{VOBO_TEST_SECRET-__UNSET__}}\"\n\
                   printf 'SAFE_PATHS=%s\\n' \"${{SAFE_PATHS-__UNSET__}}\"\n\
                 }} > '{}'\n",
                report.display()
            );
            std::fs::write(&script_path, script)?;
            let mut perms = std::fs::metadata(&script_path)?.permissions();
            perms.set_mode(0o755);
            std::fs::set_permissions(&script_path, perms)?;
            Ok(script_path)
        };

        let unit_a = ChannelUnit {
            id: "r1".into(),
            yaml: "mode: rule\n".into(),
            endpoint: String::new(),
            secret: String::new(),
            probes: vec![],
            sockets: vec![],
        };
        let fake_a = make_fake("fake-a.sh", &report_a)?;
        SubprocessEngine::new(&fake_a, root.join("home")).validate(&unit_a)?;
        let text_a = std::fs::read_to_string(&report_a)?;
        assert!(text_a.contains("STDIN=yes\n"), "{text_a}");
        assert!(text_a.contains("T3CODE_THREAD_ID=__UNSET__\n"), "{text_a}");
        assert!(text_a.contains("HTTP_PROXY=__UNSET__\n"), "{text_a}");
        assert!(
            text_a.contains("CLASH_CONFIG_STRING=__UNSET__\n"),
            "{text_a}"
        );
        assert!(
            text_a.contains("SKIP_SAFE_PATH_CHECK=__UNSET__\n"),
            "{text_a}"
        );
        assert!(text_a.contains("VOBO_TEST_SECRET=__UNSET__\n"), "{text_a}");
        assert!(text_a.contains("SAFE_PATHS=__UNSET__\n"), "{text_a}");
        let args_a = text_a
            .lines()
            .find_map(|l| l.strip_prefix("ARGS="))
            .context("missing ARGS")?;
        let pwd_a = text_a
            .lines()
            .find_map(|l| l.strip_prefix("PWD="))
            .context("missing PWD")?;
        assert!(
            args_a.starts_with("-t -d ") && args_a.ends_with(" -f -"),
            "{args_a}"
        );
        let d_arg_a = args_a
            .strip_prefix("-t -d ")
            .and_then(|s| s.strip_suffix(" -f -"))
            .context("unexpected -d arg")?;
        assert!(Path::new(d_arg_a).is_absolute());
        assert_eq!(
            Path::new(pwd_a).file_name(),
            Path::new(d_arg_a).file_name()
        );

        let yaml_b = serde_yaml_ng::to_string(&json!({
            "mode": "rule",
            "rule-providers": {
                "geosite-cn": {
                    "type": "file",
                    "path": rule_dir.join("geosite-cn.mrs"),
                }
            }
        }))?;
        let unit_b = ChannelUnit {
            id: "default".into(),
            yaml: yaml_b,
            endpoint: String::new(),
            secret: String::new(),
            probes: vec![],
            sockets: vec![],
        };
        let fake_b = make_fake("fake-b.sh", &report_b)?;
        SubprocessEngine::new(&fake_b, root.join("home")).validate(&unit_b)?;
        let text_b = std::fs::read_to_string(&report_b)?;
        assert!(text_b.contains("STDIN=yes\n"), "{text_b}");
        assert!(text_b.contains("T3CODE_THREAD_ID=__UNSET__\n"), "{text_b}");
        assert!(
            text_b.contains(&format!("SAFE_PATHS={}\n", rule_dir.display())),
            "{text_b}"
        );
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn job_object_kills_child_on_drop() -> Result<()> {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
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
