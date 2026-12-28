use anyhow::{Context, Result, anyhow, ensure};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use chacha20poly1305::{
    AeadCore, KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, OsRng, Payload, rand_core::RngCore},
};
use sha2::{Digest, Sha256};
use vobo_proto::CoreConfig;

const PLAIN_PREFIX: &str = "vobo://sync/v1/";
const ENCRYPTED_PREFIX: &str = "vobo-sync:v1:";
const AAD: &[u8] = b"vobo-sync-v1";
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 24;
const PBKDF2_ITERS: u32 = 100_000;
const MIN_PASSPHRASE_LEN: usize = 4;

fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut k_block = [0u8; 64];
    if key.len() > 64 {
        let digest = Sha256::digest(key);
        k_block[..32].copy_from_slice(&digest);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; 64];
    let mut opad = [0x5cu8; 64];
    for i in 0..64 {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(data);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    outer.finalize().into()
}

/// RFC 2898 PBKDF2-HMAC-SHA256 deriving a 32-byte key (single block).
fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut first_input = Vec::with_capacity(salt.len() + 4);
    first_input.extend_from_slice(salt);
    first_input.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac_sha256(password, &first_input);
    let mut out = u;
    for _ in 1..iterations {
        u = hmac_sha256(password, &u);
        for (o, b) in out.iter_mut().zip(u.iter()) {
            *o ^= *b;
        }
    }
    out
}

fn portable_config(config: &CoreConfig) -> CoreConfig {
    let mut clean = config.clone();
    for s in &mut clean.subscriptions {
        s.node_count = 0;
        s.userinfo = None;
        s.last_refresh = None;
    }
    clean
}

/// Exports a CoreConfig into a one-click copyable `vobo://sync/v1/...` share code
/// (or an optional passphrase-encrypted `vobo-sync:v1:...` bundle when passphrase is set).
pub fn export_bundle(config: &CoreConfig, passphrase: Option<&str>) -> Result<String> {
    let plain = serde_json::to_vec(&portable_config(config))?;
    let Some(pass) = passphrase.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(format!("{PLAIN_PREFIX}{}", URL_SAFE_NO_PAD.encode(&plain)));
    };
    ensure!(
        pass.chars().count() >= MIN_PASSPHRASE_LEN,
        "Passphrase must be at least {MIN_PASSPHRASE_LEN} characters"
    );
    let mut salt = [0u8; SALT_LEN];
    OsRng.fill_bytes(&mut salt);
    let key = pbkdf2_hmac_sha256(pass.as_bytes(), &salt, PBKDF2_ITERS);
    let cipher = XChaCha20Poly1305::new(&key.into());
    let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
    let sealed = cipher
        .encrypt(&nonce, Payload { msg: &plain, aad: AAD })
        .map_err(|_| anyhow!("Failed to encrypt sync bundle"))?;
    let mut raw = Vec::with_capacity(SALT_LEN + NONCE_LEN + sealed.len());
    raw.extend_from_slice(&salt);
    raw.extend_from_slice(&nonce);
    raw.extend_from_slice(&sealed);
    Ok(format!("{ENCRYPTED_PREFIX}{}", URL_SAFE_NO_PAD.encode(raw)))
}

/// Imports a `vobo://sync/v1/...` share code, an encrypted `vobo-sync:v1:...` bundle,
/// or a raw Vobo `config.json` document.
pub fn import_bundle(bundle: &str, passphrase: Option<&str>) -> Result<CoreConfig> {
    let trimmed = bundle.trim();
    ensure!(!trimmed.is_empty(), "Empty sync content");
    if trimmed.starts_with('{') {
        let obj: serde_json::Value =
            serde_json::from_str(trimmed).context("Invalid JSON configuration")?;
        let map = obj.as_object().context("Invalid JSON configuration")?;
        ensure!(
            map.contains_key("default_channel")
                || map.contains_key("subscriptions")
                || map.contains_key("exits")
                || map.contains_key("residential_channels")
                || map.contains_key("rules"),
            "Unrecognized Vobo configuration JSON"
        );
        return serde_json::from_value(obj).context("Invalid Vobo configuration JSON");
    }

    let compact: String = trimmed.chars().filter(|c| !c.is_whitespace()).collect();
    if let Some(encoded) = compact.strip_prefix(PLAIN_PREFIX) {
        let plain = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| anyhow!("Invalid sync code encoding"))?;
        return serde_json::from_slice(&plain).context("Invalid configuration inside sync code");
    }

    let encoded = compact
        .strip_prefix(ENCRYPTED_PREFIX)
        .context("Unrecognized sync code format")?;
    let pass = passphrase
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .context("Passphrase required for encrypted sync bundle")?;
    ensure!(
        pass.chars().count() >= MIN_PASSPHRASE_LEN,
        "Passphrase must be at least {MIN_PASSPHRASE_LEN} characters"
    );
    let raw = URL_SAFE_NO_PAD
        .decode(encoded)
        .map_err(|_| anyhow!("Invalid sync bundle encoding"))?;
    ensure!(
        raw.len() > SALT_LEN + NONCE_LEN + 16,
        "Truncated sync bundle"
    );
    let (salt, rest) = raw.split_at(SALT_LEN);
    let (nonce, ciphertext) = rest.split_at(NONCE_LEN);
    let key = pbkdf2_hmac_sha256(pass.as_bytes(), salt, PBKDF2_ITERS);
    let cipher = XChaCha20Poly1305::new(&key.into());
    let plain = cipher
        .decrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg: ciphertext,
                aad: AAD,
            },
        )
        .map_err(|_| anyhow!("Wrong passphrase or corrupted sync bundle"))?;
    serde_json::from_slice(&plain).context("Invalid configuration inside sync bundle")
}

#[cfg(test)]
mod tests {
    use super::*;
    use vobo_proto::{ResidentialExit, SubscriptionSource};

    #[test]
    fn pbkdf2_matches_rfc6070_vector() {
        let derived = pbkdf2_hmac_sha256(b"password", b"salt", 2);
        let hex: String = derived.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(
            hex,
            "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
        );
    }

    #[test]
    fn plain_share_code_and_raw_json_roundtrip() -> Result<()> {
        let mut cfg = CoreConfig::default();
        cfg.subscriptions.push(SubscriptionSource {
            id: "s1".into(),
            name: "Example".into(),
            url: "https://example.com/sub".into(),
            node_count: 66,
            last_refresh: Some(12345),
            ..Default::default()
        });
        cfg.exits.push(ResidentialExit {
            id: "e1".into(),
            name: "Home".into(),
            server: "192.0.2.10".into(),
            port: 443,
            ..Default::default()
        });
        let code = export_bundle(&cfg, None)?;
        assert!(code.starts_with(PLAIN_PREFIX));
        let restored = import_bundle(&format!("  {code}\n "), None)?;
        assert_eq!(restored.subscriptions.len(), 1);
        assert_eq!(restored.subscriptions[0].url, "https://example.com/sub");
        assert_eq!(restored.subscriptions[0].node_count, 0);
        assert_eq!(restored.exits, cfg.exits);

        let raw_json = serde_json::to_string(&cfg)?;
        let from_json = import_bundle(&raw_json, None)?;
        assert_eq!(from_json.subscriptions[0].url, "https://example.com/sub");
        assert!(import_bundle("{\"unrelated\": 1}", None).is_err());
        Ok(())
    }

    #[test]
    fn encrypted_bundle_roundtrip_rejects_wrong_passphrase_and_tampering() -> Result<()> {
        let mut cfg = CoreConfig::default();
        cfg.subscriptions.push(SubscriptionSource {
            id: "s1".into(),
            name: "Example".into(),
            url: "https://example.com/sub".into(),
            ..Default::default()
        });
        let bundle = export_bundle(&cfg, Some("sync-pass-1234"))?;
        assert!(bundle.starts_with(ENCRYPTED_PREFIX));
        assert!(!bundle.contains("example.com"));

        assert!(import_bundle(&bundle, None).is_err());
        assert!(import_bundle(&bundle, Some("wrong-pass")).is_err());
        let restored = import_bundle(&bundle, Some("sync-pass-1234"))?;
        assert_eq!(restored.subscriptions[0].url, "https://example.com/sub");

        let mut tampered = bundle.clone();
        let last = tampered.pop().unwrap();
        tampered.push(if last == 'A' { 'B' } else { 'A' });
        assert!(import_bundle(&tampered, Some("sync-pass-1234")).is_err());
        assert!(export_bundle(&cfg, Some("123")).is_err());
        Ok(())
    }
}
