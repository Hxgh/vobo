use crate::store::{Store, atomic};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};
use vobo_proto::*;
pub fn data(id: &str) -> String {
    format!("data-{id}")
}
/// Future package rules must precede the default table, including in Direct mode.
pub fn android_app_rule(c: &CoreConfig, route: &AndroidAppRoute) -> Result<Vec<String>> {
    ensure!(
        route
            .package
            .split('.')
            .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')),
        "invalid package"
    );
    let prefix = format!("PROCESS-NAME,{}", route.package);
    let mut rules = vec![];
    if let Some(ch) = c
        .residential_channels
        .iter()
        .find(|ch| ch.enabled && ch.id == route.residential_id)
    {
        ensure!(
            !ch.id.is_empty()
                && ch
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "invalid channel"
        );
        rules.push(format!("{prefix},{}", data(&ch.id)));
    }
    rules.push(format!("{prefix},REJECT"));
    Ok(rules)
}
pub fn compile(c: &CoreConfig, single: bool) -> Result<Vec<String>> {
    table(c, single, true)
}
pub(crate) fn table(c: &CoreConfig, single: bool, baseline: bool) -> Result<Vec<String>> {
    if single && !c.default_channel.enabled {
        let enabled_res: Vec<_> = c
            .residential_channels
            .iter()
            .filter(|ch| ch.enabled)
            .collect();
        if enabled_res.len() == 1 {
            let active = enabled_res[0];
            let mut out = vec![];
            for r in c.rules.iter().filter(|r| r.enabled) {
                let keep_reject = match &r.target {
                    RuleTarget::Reject => true,
                    RuleTarget::Residential(id) if id != &active.id => true,
                    _ => false,
                };
                if !keep_reject {
                    continue;
                }
                ensure!(
                    !r.pattern.trim().is_empty() && !r.pattern.contains([',', '\n', '\r']),
                    "invalid rule pattern"
                );
                let kind = match r.match_type {
                    MatchType::Domain => "DOMAIN",
                    MatchType::DomainSuffix => "DOMAIN-SUFFIX",
                    MatchType::DomainKeyword => "DOMAIN-KEYWORD",
                    MatchType::IpCidr => match r.pattern.parse::<ipnet::IpNet>()? {
                        ipnet::IpNet::V4(_) => "IP-CIDR",
                        _ => "IP-CIDR6",
                    },
                };
                let suffix = if kind.starts_with("IP-") {
                    ",no-resolve"
                } else {
                    ""
                };
                out.push(format!("{kind},{},REJECT{suffix}", r.pattern));
            }
            // Exclusive residential VPN: route all phone traffic through data-<id>,
            // followed immediately by MATCH,REJECT so unsupported UDP never falls back to DIRECT.
            out.push(format!("MATCH,{}", data(&active.id)));
            out.push("MATCH,REJECT".into());
            return Ok(out);
        }
        return Ok(vec!["MATCH,REJECT".into()]);
    }
    let mut out = vec![];
    for r in c.rules.iter().filter(|r| r.enabled) {
        let target = match &r.target {
            RuleTarget::Reject => "REJECT".into(),
            RuleTarget::DefaultProxy => "default".into(),
            RuleTarget::Direct => "DIRECT".into(),
            RuleTarget::Residential(id) => {
                let ch = c
                    .residential_channels
                    .iter()
                    .find(|ch| &ch.id == id)
                    .context("dangling residential rule")?;
                if !ch.enabled {
                    "REJECT".into()
                } else if single {
                    data(id)
                } else {
                    format!("bridge-{id}")
                }
            }
        };
        ensure!(
            !r.pattern.trim().is_empty() && !r.pattern.contains([',', '\n', '\r']),
            "invalid rule pattern"
        );
        let kind = match r.match_type {
            MatchType::Domain => "DOMAIN",
            MatchType::DomainSuffix => "DOMAIN-SUFFIX",
            MatchType::DomainKeyword => "DOMAIN-KEYWORD",
            MatchType::IpCidr => match r.pattern.parse::<ipnet::IpNet>()? {
                ipnet::IpNet::V4(_) => "IP-CIDR",
                _ => "IP-CIDR6",
            },
        };
        let residential = matches!(r.target, RuleTarget::Residential(_));
        if single
            && !residential
            && (!c.default_channel.enabled || c.default_channel.mode != Mode::Smart)
        {
            continue;
        }
        let suffix = if kind.starts_with("IP-") {
            ",no-resolve"
        } else {
            ""
        };
        out.push(format!("{kind},{},{target}{suffix}", r.pattern));
        // mihomo skips unsupported UDP adapters and continues matching.
        if single && residential && target != "REJECT" {
            out.push(format!("{kind},{},REJECT{suffix}", r.pattern));
        }
    }
    if single {
        if !c.default_channel.enabled {
            return Ok(vec!["MATCH,REJECT".into()]);
        }
        match c.default_channel.mode {
            Mode::Smart => (),
            Mode::Global => out.push("MATCH,default".into()),
            Mode::Direct => out.push("MATCH,DIRECT".into()),
        }
        if c.default_channel.mode != Mode::Smart {
            out.push("MATCH,REJECT".into());
            return Ok(out);
        }
    }
    match c.default_channel.mode {
        Mode::Global => return Ok(vec!["MATCH,default".into()]),
        Mode::Direct => return Ok(vec!["MATCH,DIRECT".into()]),
        _ => (),
    }
    let fallback_target = match c.default_channel.fallback_policy {
        FallbackPolicy::DefaultProxy => "default",
        FallbackPolicy::Direct => "DIRECT",
    };
    if baseline {
        out.extend(
            [
                "RULE-SET,geosite-private,DIRECT",
                "RULE-SET,geoip-private,DIRECT,no-resolve",
                "RULE-SET,geosite-cn,DIRECT",
                "RULE-SET,geosite-geolocation-!cn,default",
            ]
            .map(String::from),
        );
        if c.default_channel.fallback_policy == FallbackPolicy::DefaultProxy {
            // Known overseas domains already matched above without local DNS.
            // Resolve remaining unknown domains once so unlisted intranet and
            // domestic sites route DIRECT instead of falling through to proxy.
            out.push("RULE-SET,geoip-private,DIRECT".into());
            out.push("RULE-SET,geoip-cn,DIRECT".into());
        } else {
            out.push("RULE-SET,geoip-cn,DIRECT,no-resolve".into());
        }
    } else {
        // Legacy hosts without a baseline keep local destinations reachable.
        out.extend(
            [
                "DOMAIN-SUFFIX,localhost,DIRECT",
                "DOMAIN-SUFFIX,local,DIRECT",
                "IP-CIDR,127.0.0.0/8,DIRECT,no-resolve",
                "IP-CIDR6,::1/128,DIRECT,no-resolve",
                "IP-CIDR6,fc00::/7,DIRECT,no-resolve",
                "IP-CIDR6,fe80::/10,DIRECT,no-resolve",
            ]
            .map(String::from),
        );
        for (a, b, bits) in [(10, 0, 8), (172, 16, 12), (192, 168, 16)] {
            out.push(format!("IP-CIDR,{a}.{b}.0.0/{bits},DIRECT,no-resolve"));
        }
    }
    out.push(format!("MATCH,{fallback_target}"));
    if single {
        out.push("MATCH,REJECT".into());
    }
    Ok(out)
}

pub(crate) const SETS: [&str; 5] = [
    "geosite-private",
    "geosite-cn",
    "geosite-geolocation-!cn",
    "geoip-private",
    "geoip-cn",
];
pub(crate) const CURRENT: &str = "rule-version.json";
pub(crate) fn providers(dir: &Path) -> Result<Value> {
    let mut providers = json!({});
    for name in SETS {
        let path = dir.join(format!("{name}.mrs"));
        ensure!(path.is_file(), "missing rule set: {name}");
        let behavior = if name.starts_with("geoip") {
            "ipcidr"
        } else {
            "domain"
        };
        providers[name] = json!({"type":"file","format":"mrs","behavior":behavior,"path":path});
    }
    Ok(providers)
}
fn validate(name: &str, bytes: &[u8]) -> Result<()> {
    let mut decoder = ruzstd::decoding::StreamingDecoder::new(bytes)
        .map_err(|_| anyhow::anyhow!("invalid MRS compression"))?;
    let mut header = [0; 13];
    decoder.read_exact(&mut header)?;
    ensure!(
        &header[..4] == b"MRS\x01"
            && header[4] == u8::from(name.starts_with("geoip"))
            && i64::from_be_bytes(header[5..].try_into()?) > 0,
        "invalid MRS header: {name}"
    );
    let size = std::io::copy(&mut decoder.by_ref().take(64 << 20), &mut std::io::sink())?;
    ensure!(size > 16 && size < 64 << 20, "invalid MRS size");
    Ok(())
}
pub(crate) fn baseline(store: &Store, src: &Path) -> Result<PathBuf> {
    let current: Option<uuid::Uuid> = store.load(CURRENT)?;
    let dir = store
        .0
        .join("rules")
        .join(current.map_or_else(|| "baseline".into(), |id| id.to_string()));
    fs::create_dir_all(&dir)?;
    for name in SETS {
        let file = format!("{name}.mrs");
        let target = dir.join(&file);
        if fs::read(&target).is_ok_and(|b| validate(name, &b).is_ok()) {
            continue;
        }
        let bytes =
            fs::read(src.join(file)).with_context(|| format!("missing rule baseline: {name}"))?;
        validate(name, &bytes)?;
        atomic(&target, &bytes)?;
    }
    Ok(std::path::absolute(dir)?)
}
pub(crate) async fn download(
    root: &Path,
    proxy: Option<&str>,
    proxy_first: bool,
) -> Result<tempfile::TempDir> {
    let dir = tempfile::Builder::new()
        .prefix("candidate-")
        .tempdir_in(root)?;
    let mut routes = vec![None];
    if proxy.is_some() {
        routes.push(proxy);
    }
    if proxy_first {
        routes.reverse();
    }
    for route in routes {
        let mut client = crate::client()
            .https_only(true)
            .timeout(std::time::Duration::from_secs(60));
        if let Some(url) = route {
            client = client.proxy(reqwest::Proxy::all(url)?);
        }
        let client = client.build()?;
        let result: Result<()> = async {
            let sha_response = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                client
                    .get("https://api.github.com/repos/MetaCubeX/meta-rules-dat/commits/meta")
                    .header(reqwest::header::ACCEPT, "application/vnd.github.sha")
                    .header(reqwest::header::USER_AGENT, "vobo")
                    .send(),
            )
            .await
            .ok()
            .and_then(|r| r.ok());
            let sha = match sha_response {
                Some(r) if r.status().is_success() => r.text().await.ok().map(|s| s.trim().to_owned()),
                _ => None,
            }
            .filter(|s| s.len() >= 40 && s.bytes().all(|b| b.is_ascii_hexdigit()));
            for name in SETS {
                let path = name.replacen('-', "/", 1);
                let base = sha.as_deref().unwrap_or("meta");
                let mut r = client
                    .get(format!("https://raw.githubusercontent.com/MetaCubeX/meta-rules-dat/{base}/geo/{path}.mrs"))
                    .send()
                    .await?
                    .error_for_status()?;
                let mut bytes = vec![];
                while let Some(chunk) = r.chunk().await? {
                    ensure!(bytes.len() + chunk.len() <= 8 << 20, "oversize rule set");
                    bytes.extend(chunk);
                }
                validate(name, &bytes)?;
                atomic(&dir.path().join(format!("{name}.mrs")), &bytes)?;
            }
            Ok(())
        }
        .await;
        if result.is_ok() {
            return Ok(dir);
        }
    }
    anyhow::bail!("rule update download or validation failed")
}
