use anyhow::Result;
use regex::Regex;
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::LazyLock,
};
#[derive(Clone)]
pub struct Store(pub PathBuf);
pub const CONFIG: &str = "config.json";
pub const CACHE: &str = "subscriptions.json";
pub const SELECTED: &str = "selected.json";
pub const LKG: &str = "lkg.json";
pub const SYSTEM: &str = "system.json";
impl Store {
    pub fn new(path: impl Into<PathBuf>) -> Result<Self> {
        let root = path.into();
        fs::create_dir_all(&root)?;
        Ok(Self(root))
    }
    pub fn load<T: DeserializeOwned + Default>(&self, key: &str) -> Result<T> {
        match fs::read(self.0.join(key)) {
            Ok(b) => Ok(serde_json::from_slice(&b)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
            Err(e) => Err(e.into()),
        }
    }
    pub fn save(&self, key: &str, value: &impl Serialize) -> Result<()> {
        atomic(&self.0.join(key), &serde_json::to_vec(value)?)
    }
}
pub fn atomic(path: &Path, data: &[u8]) -> Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        tmp.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)?;
    #[cfg(unix)]
    fs::File::open(dir)?.sync_all()?;
    Ok(())
}
pub fn redact(input: &str) -> String {
    static SECRET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?i)[a-z][a-z0-9+.-]*://[^\s"']+|(?:bearer|basic)\s+\S+|(?:password|passwd|pwd|token|secret|authorization|uuid|username|api[-_]key)["']?\s*[:=]\s*(?:(?:bearer|basic)\s+\S+|"(?:\\.|[^"\\])*"|'[^']*'|[^\s,;]+)"#).unwrap()
    });
    SECRET.replace_all(input, "[redacted]").into_owned()
}
