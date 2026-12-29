use anyhow::{Context, Result, anyhow};
use chacha20poly1305::{
    AeadCore, KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, OsRng, Payload},
};
use regex::Regex;
use serde::{Serialize, de::DeserializeOwned};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::LazyLock,
};
const HEADER: &[u8] = b"VOBO\x01";
#[derive(Clone, Copy, PartialEq, Eq)]
enum WriteMode {
    Plain,
    Encrypted,
}
#[derive(Clone)]
pub struct Store(pub PathBuf, Option<XChaCha20Poly1305>, WriteMode);
pub const CONFIG: &str = "config.json";
pub const CACHE: &str = "subscriptions.json";
pub const SELECTED: &str = "selected.json";
pub const LKG: &str = "lkg.json";
pub const SYSTEM: &str = "system.json";
pub const PREFERENCES: &str = "preferences.json";
pub const MOBILE: &str = "mobile.json";
const KNOWN_FILES: &[&str] = &[CONFIG, CACHE, SELECTED, LKG, SYSTEM, PREFERENCES, MOBILE];
impl Store {
    pub fn new(path: impl Into<PathBuf>) -> Result<Self> {
        let root = path.into();
        fs::create_dir_all(&root)?;
        Ok(Self(root, None, WriteMode::Plain))
    }
    /// Opens a plain `0600` JSON store that can transparently read and migrate
    /// any existing legacy `VOBO\x01` encrypted files on first access.
    pub fn plain_with_legacy(path: impl Into<PathBuf>, legacy_key: Option<[u8; 32]>) -> Result<Self> {
        let mut store = Self::new(path)?;
        store.1 = legacy_key.map(|key| XChaCha20Poly1305::new(&key.into()));
        store.2 = WriteMode::Plain;
        Ok(store)
    }
    pub fn encrypted(path: impl Into<PathBuf>, key: [u8; 32]) -> Result<Self> {
        let mut store = Self::new(path)?;
        store.1 = Some(XChaCha20Poly1305::new(&key.into()));
        store.2 = WriteMode::Encrypted;
        Ok(store)
    }
    /// Returns true if any known store file in `dir` still uses the legacy `VOBO\x01` header.
    pub fn has_legacy_files(dir: &Path) -> bool {
        KNOWN_FILES.iter().any(|name| {
            let mut prefix = [0; HEADER.len()];
            fs::File::open(dir.join(name))
                .and_then(|mut file| file.read_exact(&mut prefix))
                .is_ok()
                && prefix == HEADER
        })
    }
    /// Eagerly migrates all legacy `VOBO\x01` files in this directory to plain `0600` JSON.
    pub fn migrate_all_legacy(&self) -> Result<usize> {
        if self.2 != WriteMode::Plain {
            return Ok(0);
        }
        let mut count = 0;
        for name in KNOWN_FILES {
            let path = self.0.join(name);
            let Ok(bytes) = fs::read(&path) else {
                continue;
            };
            let Some(data) = bytes.strip_prefix(HEADER) else {
                continue;
            };
            let cipher = self
                .1
                .as_ref()
                .context("legacy encrypted store requires a key")?;
            let (nonce, msg) = data.split_at_checked(24).context("truncated store")?;
            let plain = cipher
                .decrypt(
                    XNonce::from_slice(nonce),
                    Payload {
                        msg,
                        aad: name.as_bytes(),
                    },
                )
                .map_err(|_| anyhow!("store authentication failed"))?;
            // Confirm valid JSON before rewriting in plain 0600 format.
            let _: serde_json::Value = serde_json::from_slice(&plain)?;
            atomic(&path, &plain)?;
            count += 1;
        }
        Ok(count)
    }
    pub fn load<T: DeserializeOwned + Default>(&self, key: &str) -> Result<T> {
        self.load_inner(key, true)
    }
    pub fn load_readonly<T: DeserializeOwned + Default>(&self, key: &str) -> Result<T> {
        self.load_inner(key, false)
    }
    fn load_inner<T: DeserializeOwned + Default>(&self, key: &str, migrate: bool) -> Result<T> {
        match fs::read(self.0.join(key)) {
            Ok(b) => {
                if let Some(data) = b.strip_prefix(HEADER) {
                    let cipher = self
                        .1
                        .as_ref()
                        .context("encrypted store requires a key")?;
                    let (nonce, msg) = data.split_at_checked(24).context("truncated store")?;
                    let plain = cipher
                        .decrypt(
                            XNonce::from_slice(nonce),
                            Payload {
                                msg,
                                aad: key.as_bytes(),
                            },
                        )
                        .map_err(|_| anyhow!("store authentication failed"))?;
                    let value = serde_json::from_slice(&plain)?;
                    if migrate && self.2 == WriteMode::Plain {
                        atomic(&self.0.join(key), &plain)?;
                    }
                    return Ok(value);
                }
                let value = serde_json::from_slice(&b)?;
                if migrate && self.2 == WriteMode::Encrypted && self.1.is_some() {
                    self.write(key, &b)?;
                }
                Ok(value)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
            Err(e) => Err(e.into()),
        }
    }
    pub fn save(&self, key: &str, value: &impl Serialize) -> Result<()> {
        self.write(key, &serde_json::to_vec(value)?)
    }
    fn write(&self, key: &str, msg: &[u8]) -> Result<()> {
        let path = self.0.join(key);
        if self.2 == WriteMode::Plain {
            return atomic(&path, msg);
        }
        let Some(cipher) = &self.1 else {
            return atomic(&path, msg);
        };
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let sealed = cipher
            .encrypt(
                &nonce,
                Payload {
                    msg,
                    aad: key.as_bytes(),
                },
            )
            .map_err(|_| anyhow!("store encryption failed"))?;
        atomic(&path, &[HEADER, &nonce, &sealed].concat())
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
