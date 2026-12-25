use regex::Regex;
use std::{collections::BTreeMap, sync::LazyLock};
use vobo_proto::*;
const REGIONS: &[(&str, &str, &str)] = &[
    ("HK", "香港", "🇭🇰|香港|hong ?kong|hk|hkg|九龙"),
    (
        "TW",
        "台湾",
        "🇹🇼|台灣|台湾|台北|臺灣|臺北|高雄|taiwan|taipei|tw|tpe",
    ),
    (
        "JP",
        "日本",
        "🇯🇵|日本|东京|東京|大阪|japan|tokyo|osaka|jp|nrt",
    ),
    ("SG", "新加坡", "🇸🇬|新加坡|狮城|新国|singapore|sg|sin"),
    (
        "US",
        "美国",
        "🇺🇸|美国|美國|洛杉矶|西雅图|纽约|硅谷|旧金山|united states|america|usa?|los angeles|seattle|new york|san francisco|lax|sjc",
    ),
    (
        "UK",
        "英国",
        "🇬🇧|英国|英國|伦敦|united kingdom|britain|london|uk|gb",
    ),
    ("DE", "德国", "🇩🇪|德国|法兰克福|germany|frankfurt|de"),
    ("KR", "韩国", "🇰🇷|韩国|首尔|韓國|korea|seoul|kr"),
    (
        "CA",
        "加拿大",
        "🇨🇦|加拿大|多伦多|温哥华|canada|toronto|vancouver|ca",
    ),
    (
        "AU",
        "澳大利亚",
        "🇦🇺|澳洲|澳大利亚|悉尼|墨尔本|australia|sydney|melbourne|au",
    ),
    ("FR", "法国", "🇫🇷|法国|巴黎|france|paris|fr"),
    ("NL", "荷兰", "🇳🇱|荷兰|阿姆斯特丹|netherlands|amsterdam|nl"),
];
pub fn identify(name: &str) -> (&'static str, &'static str) {
    static DICT: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        REGIONS
            .iter()
            .map(|(_, _, words)| {
                Regex::new(&format!(
                    "(?i){}",
                    words
                        .split('|')
                        .map(|w| if w.is_ascii() {
                            format!("(?:^|[^a-z]){w}(?:$|[^a-z])")
                        } else {
                            w.to_owned()
                        })
                        .collect::<Vec<_>>()
                        .join("|")
                ))
                .unwrap()
            })
            .collect()
    });
    DICT.iter()
        .position(|r| r.is_match(name))
        .map(|i| (REGIONS[i].0, REGIONS[i].1))
        .unwrap_or(("OTHER", "其他"))
}
pub fn classify(n: &mut ProxyNode) {
    static INFO: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new("(?i)到期|流量|官网|群|重置|剩余|过期|套餐|expire|traffic|reset|官网|公告")
            .unwrap()
    });
    static RATE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)(\d+(?:\.\d+)?)\s*(?:x|倍|×)").unwrap());
    let (code, label) = identify(&n.name);
    n.region = code.into();
    n.region_name = label.into();
    n.info = INFO.is_match(&n.name);
    n.multiplier = RATE
        .captures(&n.name)
        .and_then(|c| c[1].parse().ok())
        .unwrap_or(1.);
}
pub fn eligible(n: &ProxyNode, p: &SelectionPolicy, transit: bool) -> bool {
    (!p.exclude_info_nodes || !n.info)
        && n.multiplier <= p.max_multiplier
        && (p.allowed_protocols.is_empty() || p.allowed_protocols.contains(&n.protocol))
        && !p.excluded_protocols.contains(&n.protocol)
        && !(transit
            && p.excluded_transit_transports
                .iter()
                .any(|t| t.eq_ignore_ascii_case(&n.transport)))
}
pub fn counts<'a>(nodes: impl IntoIterator<Item = &'a ProxyNode>) -> Vec<RegionCount> {
    counts_with_samples(nodes, &BTreeMap::new())
}
pub fn counts_with_samples<'a>(
    nodes: impl IntoIterator<Item = &'a ProxyNode>,
    samples: &BTreeMap<String, u32>,
) -> Vec<RegionCount> {
    let mut m: BTreeMap<&String, RegionCount> = BTreeMap::new();
    for n in nodes {
        let entry = m.entry(&n.region).or_insert_with(|| RegionCount {
            code: n.region.clone(),
            name: n.region_name.clone(),
            count: 0,
            best_latency_ms: None,
        });
        entry.count += 1;
        if let Some(&ms) = samples.get(&n.id).filter(|&&ms| ms > 0) {
            entry.best_latency_ms = Some(entry.best_latency_ms.map_or(ms, |best| best.min(ms)));
        }
    }
    m.into_values().collect()
}
