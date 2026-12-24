use anyhow::{Context, Result, ensure};
use zelu_proto::*;
pub fn data(id: &str) -> String {
    format!("data-{id}")
}
pub fn compile(c: &CoreConfig, single: bool) -> Result<Vec<String>> {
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
        out.push(format!(
            "{kind},{},{target}{}",
            r.pattern,
            if kind.starts_with("IP-") {
                ",no-resolve"
            } else {
                ""
            }
        ));
    }
    match c.default_channel.mode {
        Mode::Global => return Ok(vec!["MATCH,default".into()]),
        Mode::Direct => return Ok(vec!["MATCH,DIRECT".into()]),
        _ => (),
    }
    for net in [
        "127.0.0.0/8",
        "169.254.0.0/16",
        "100.64.0.0/10",
        "1.0.1.0/24",
        "1.0.2.0/23",
        "114.114.114.0/24",
        "223.5.5.0/24",
    ] {
        out.push(format!("IP-CIDR,{net},DIRECT,no-resolve"))
    }
    for (a, b, bits) in [(10, 0, 8), (172, 16, 12), (192, 168, 16)] {
        out.push(format!("IP-CIDR,{a}.{b}.0.0/{bits},DIRECT,no-resolve"))
    }
    for net in ["::1/128", "fc00::/7", "fe80::/10"] {
        out.push(format!("IP-CIDR6,{net},DIRECT,no-resolve"))
    }
    for domain in [
        "localhost",
        "local",
        "cn",
        "baidu.com",
        "qq.com",
        "taobao.com",
        "bilibili.com",
        "jd.com",
        "aliyun.com",
    ] {
        out.push(format!("DOMAIN-SUFFIX,{domain},DIRECT"))
    }
    for domain in [
        "google.com",
        "github.com",
        "githubusercontent.com",
        "openai.com",
        "chatgpt.com",
        "anthropic.com",
        "youtube.com",
        "npmjs.org",
    ] {
        out.push(format!("DOMAIN-SUFFIX,{domain},default"))
    }
    out.push("MATCH,default".into());
    Ok(out)
}
