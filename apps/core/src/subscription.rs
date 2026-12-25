use crate::store::{CACHE, Store};
use anyhow::{Context, Result, bail, ensure};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD_NO_PAD, URL_SAFE_NO_PAD},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use url::Url;
use vobo_proto::*;

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct CacheEntry {
    pub nodes: Vec<ProxyNode>,
    pub userinfo: Option<SubscriptionUserinfo>,
    pub refreshed: u64,
    #[serde(default)]
    pub url_hash: Option<String>,
}
pub type Cache = BTreeMap<String, CacheEntry>;
pub fn userinfo(s: &str) -> Option<SubscriptionUserinfo> {
    let mut h = SubscriptionUserinfo::default();
    let mut found = false;
    for item in s.split(';') {
        if let Some((key, v)) = item.trim().split_once('=')
            && let Ok(n) = v.trim().parse()
        {
            match key.trim() {
                "upload" => h.upload = n,
                "download" => h.download = n,
                "total" => h.total = n,
                "expire" => h.expire = Some(n),
                _ => continue,
            }
            found = true;
        }
    }
    found.then_some(h)
}
fn decode(s: &str) -> Result<String> {
    let s = s.trim_end_matches('=');
    Ok(String::from_utf8(
        STANDARD_NO_PAD
            .decode(s)
            .or_else(|_| URL_SAFE_NO_PAD.decode(s))?,
    )?)
}
fn unquote(s: &str) -> String {
    percent_encoding::percent_decode_str(s)
        .decode_utf8_lossy()
        .into_owned()
}
fn uri(line: &str) -> Result<Value> {
    if let Some(raw) = line.strip_prefix("vmess://") {
        let v: Value = serde_json::from_str(&decode(raw)?)?;
        let mut out = json!({"name":v["ps"],"type":"vmess","server":v["add"],"port":v["port"],"uuid":v["id"],"cipher":v["scy"].as_str().unwrap_or("auto"),"alterId":v["aid"].as_str().and_then(|s|s.parse::<u32>().ok()).or(v["aid"].as_u64().map(|x|x as u32)).unwrap_or_default(),"tls":v["tls"]=="tls","network":v["net"].as_str().unwrap_or("tcp")});
        if v["net"] == "ws" {
            out["ws-opts"] = json!({"path":v["path"],"headers":{"Host":v["host"]}});
        }
        if v["sni"].is_string() {
            out["servername"] = v["sni"].clone();
        }
        return Ok(out);
    }
    let mut line = line.to_string();
    if let Some(raw) = line.strip_prefix("ss://")
        && !raw.split('#').next().unwrap_or("").contains('@')
    {
        let (b64, name) = raw.split_once('#').unwrap_or((raw, "ss"));
        line = format!("ss://{}#{name}", decode(b64)?);
    }
    let u = Url::parse(&line)?;
    let mut v = json!({"type":u.scheme(),"server":u.host_str().map(|s|s.trim_matches(['[',']'])),"port":u.port(),"name":unquote(u.fragment().or(u.host_str()).unwrap_or(""))});
    let user = unquote(u.username());
    let pass = u.password().map(unquote);
    match u.scheme() {
        "ss" => {
            let pair = if let Some(pass) = pass {
                format!("{user}:{pass}")
            } else {
                decode(&user)?
            };
            let (cipher, password) = pair.split_once(':').context("invalid ss")?;
            v["cipher"] = json!(cipher);
            v["password"] = json!(password);
        }
        "socks5" => {
            if !user.is_empty() {
                v["username"] = json!(user);
                v["password"] = json!(pass.unwrap_or_default());
            }
        }
        "trojan" | "hysteria2" => v["password"] = json!(user),
        "vless" => v["uuid"] = json!(user),
        _ => bail!("unsupported URI"),
    }
    let q: BTreeMap<_, _> = u.query_pairs().collect();
    for (k, val) in &q {
        match k.as_ref() {
            "type" => v["network"] = json!(val),
            "security" => v["tls"] = json!(matches!(val.as_ref(), "tls" | "reality")),
            "sni" => {
                v[if u.scheme() == "vless" {
                    "servername"
                } else {
                    "sni"
                }] = json!(val)
            }
            "fp" => v["client-fingerprint"] = json!(val),
            "flow" | "obfs" | "obfs-password" => v[k.as_ref()] = json!(val),
            _ => (),
        }
    }
    if v["network"] == "ws" {
        v["ws-opts"] = json!({"path":q.get("path"),"headers":{"Host":q.get("host")}});
    }
    if let Some(key) = q.get("pbk") {
        v["reality-opts"] = json!({"public-key":key,"short-id":q.get("sid")});
    }
    Ok(v)
}
pub fn parse(id: &str, body: &str) -> Result<Vec<ProxyNode>> {
    #[derive(Deserialize)]
    struct Clash {
        proxies: Vec<Value>,
    }
    let values = if let Ok(c) = serde_yaml_ng::from_str::<Clash>(body) {
        c.proxies
    } else {
        let text = if body.contains("://") {
            body.into()
        } else {
            decode(&body.split_whitespace().collect::<String>())?
        };
        text.lines().filter_map(|l| uri(l.trim()).ok()).collect()
    };
    let mut nodes = BTreeMap::new();
    for mut v in values {
        if let Some(port) = v["port"].as_str().and_then(|p| p.parse::<u16>().ok()) {
            v["port"] = json!(port);
        }
        let valid = |k: &str| v[k].as_str().is_some_and(|s| !s.trim().is_empty());
        if !valid("server") || !valid("name") || !matches!(v["port"].as_u64(), Some(1..=65535)) {
            continue;
        }
        let protocol = v["type"].as_str().unwrap_or("");
        if !match protocol {
            "ss" => valid("cipher") && valid("password"),
            "vmess" | "vless" => valid("uuid"),
            "hysteria2" | "trojan" => valid("password"),
            "socks5" | "http" => true,
            _ => false,
        } {
            continue;
        }
        let mut n = ProxyNode {
            id: format!("n{:x}", Sha256::digest(serde_json::to_vec(&(id, &v))?)),
            subscription_id: id.into(),
            protocol: protocol.into(),
            name: v["name"].as_str().unwrap().into(),
            transport: v["network"].as_str().unwrap_or("tcp").into(),
            params: serde_json::from_value(v)?,
            ..Default::default()
        };
        crate::region::classify(&mut n);
        nodes.insert(n.id.clone(), n);
    }
    ensure!(!nodes.is_empty(), "no valid subscription nodes");
    Ok(nodes.into_values().collect())
}
async fn fetch(source: &SubscriptionSource, proxy: Option<&str>) -> Result<CacheEntry> {
    let mut client = crate::client();
    if let Some(p) = proxy {
        client = client.proxy(reqwest::Proxy::all(p)?);
    }
    let mut response = client
        .build()?
        .get(&source.url)
        .send()
        .await?
        .error_for_status()?;
    let userinfo = response
        .headers()
        .get("subscription-userinfo")
        .and_then(|h| userinfo(h.to_str().ok()?));
    let mut bytes = Vec::new();
    while let Some(c) = response.chunk().await? {
        ensure!(
            bytes.len() + c.len() <= 16 * 1024 * 1024,
            "subscription too large"
        );
        bytes.extend(c);
    }
    Ok(CacheEntry {
        nodes: parse(&source.id, std::str::from_utf8(&bytes)?)?,
        userinfo,
        refreshed: crate::now(),
        url_hash: Some(format!("{:x}", Sha256::digest(source.url.as_bytes()))),
    })
}
pub async fn refresh(
    store: &Store,
    source: &SubscriptionSource,
    healthy_proxy: Option<&str>,
    proxy_first: bool,
) -> Result<Cache> {
    let entry = download(source, healthy_proxy, proxy_first).await?;
    let mut cache: Cache = store.load(CACHE)?;
    cache.insert(source.id.clone(), entry);
    store.save(CACHE, &cache)?;
    Ok(cache)
}
pub(crate) async fn download(
    source: &SubscriptionSource,
    healthy_proxy: Option<&str>,
    proxy_first: bool,
) -> Result<CacheEntry> {
    let mut routes = vec![None];
    if healthy_proxy.is_some() {
        routes.push(healthy_proxy);
    }
    if proxy_first {
        routes.reverse();
    }
    for route in routes {
        if let Ok(entry) = fetch(source, route).await {
            return Ok(entry);
        }
    }
    bail!("subscription fetch or validation failed")
}
