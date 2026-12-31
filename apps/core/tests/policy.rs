use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::json;
use vobo_core::{proto::*, region::*, selector::*, subscription::*};
#[test]
fn yaml_and_userinfo() {
    let nodes=parse("a","proxies:\n - {name: 香港, type: socks5, server: example.com, port: 8080}\n - {name: broken}").unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].region, "HK");
    assert!(parse("a", "proxies: []").is_err());
    let info = userinfo("upload=4;download=6; total=80; expire=1234").unwrap();
    assert_eq!(
        (info.download, info.total, info.expire),
        (6, 80, Some(1234))
    );
}
#[test]
fn base64_all_schemes() {
    let vm = STANDARD.encode(
        json!({"add":"example.com","port":"443","id":"test","ps":"Seoul","net":"ws"}).to_string(),
    );
    let ss = STANDARD.encode("aes-256-gcm:key");
    let content = format!(
        "ss://{ss}@example.com:443#HK\nvmess://{vm}\nvless://id@example.com:443?type=ws&security=tls#Tokyo\ntrojan://test@example.com:443#US\nhysteria2://key@example.com:443#TW\nsocks5://u:p@example.com:80#SG"
    );
    let nodes = parse("s", &STANDARD.encode(content)).unwrap();
    assert_eq!(nodes.len(), 6);
    assert_eq!(nodes.iter().filter(|n| n.transport == "ws").count(), 2);
    assert_eq!(counts(&nodes).len(), 6);
}
#[test]
fn dictionary_hygiene() {
    for (name, code) in [
        ("🇭🇰", "HK"),
        ("台湾", "TW"),
        ("Tokyo", "JP"),
        ("SG-01", "SG"),
        ("New York", "US"),
        ("London", "UK"),
        ("法兰克福", "DE"),
        ("首尔", "KR"),
        ("Toronto", "CA"),
        ("Sydney", "AU"),
        ("巴黎", "FR"),
        ("Amsterdam", "NL"),
        ("Russia", "OTHER"),
    ] {
        assert_eq!(identify(name).0, code);
    }
    for name in ["HK 2x", "SG 3.5x", "重置", "剩余流量"] {
        let mut n = ProxyNode {
            name: name.into(),
            ..Default::default()
        };
        classify(&mut n);
        assert!(!eligible(&n, &SelectionPolicy::default(), false));
    }
    let n = ProxyNode {
        transport: "ws".into(),
        ..Default::default()
    };
    assert!(!eligible(&n, &SelectionPolicy::default(), true));
}
fn fixture() -> (CoreConfig, Vec<ProxyNode>) {
    let mut c = CoreConfig::default();
    let mut nodes = vec![];
    for (id, region, priority) in [("a", "HK", 1), ("b", "JP", 2)] {
        c.subscriptions.push(SubscriptionSource {
            id: id.into(),
            priority,
            ..Default::default()
        });
        nodes.push(ProxyNode {
            id: id.into(),
            region: region.into(),
            subscription_id: id.into(),
            ..Default::default()
        });
    }
    (c, nodes)
}
#[test]
fn empty_regions_priority_and_lock() {
    let (mut c, n) = fixture();
    c.default_channel.selected_regions = vec!["US".into()];
    assert_eq!(pool(&c, &n, None, true).len(), 2);
    c.default_channel.empty_region_policy = EmptyRegionPolicy::StrictLock;
    assert!(pool(&c, &n, None, true).is_empty());
    c.default_channel.active_subscription_id = Some("b".into());
    c.default_channel.auto_fallback_subscriptions = false;
    assert_eq!(pool(&c, &n, None, false), vec![&n[1]]);
    let t = Transit::SelectedSubscriptions {
        subscription_ids: vec!["a".into()],
        regions: vec!["HK".into()],
    };
    assert_eq!(pool(&c, &n, Some(&t), true), vec![&n[0]]);
}
#[test]
fn sticky_dwell_and_immediate_loss() {
    let (c, n) = fixture();
    let mut s = Selector::default();
    let mut pick = |a, b, now| {
        let samples = Samples::from([("a".into(), a), ("b".into(), b)]);
        let ranked = s.rank(pool(&c, &n, None, true), &samples, &c.policy, now);
        s.choose(&ranked, &samples, &c.policy, now).unwrap()
    };
    assert_eq!(pick(250, 200, 0), "a");
    assert_eq!(pick(299, 180, 301), "a");
    assert_eq!(pick(300, 200, 302), "a");
    assert_eq!(pick(550, 90, 303), "b");
    for t in 304..309 {
        assert_eq!(pick(200, 700, t), "b");
    }
    assert_eq!(pick(200, 0, 309), "a");
}
#[test]
fn cooldown_reset() {
    let mut s = Selector::default();
    let p = SelectionPolicy::default();
    for (t, end) in [(0, 120), (120, 420), (420, 1320), (1320, 2220)] {
        s.record("a", false, t, &p);
        assert!(!s.ready("a", end - 1));
        assert!(s.ready("a", end));
    }
    s.record("a", true, 2220, &p);
    s.record("a", false, 2221, &p);
    assert!(s.ready("a", 2341));
}
#[test]
fn serde_defaults() {
    assert_eq!(
        serde_json::from_str::<SubscriptionSource>("{}")
            .unwrap()
            .update_interval_secs,
        43200
    );
    let c: CoreConfig = serde_json::from_str("{}").unwrap();
    assert_eq!(c.default_channel.listen_host, "127.0.0.1");
    assert_eq!(c.default_channel.port, 7890);
    assert_eq!(c.default_channel.fallback_policy, FallbackPolicy::DefaultProxy);
    let direct_fallback: CoreConfig = serde_json::from_value(json!({
        "default_channel": { "fallback_policy": "direct" }
    }))
    .unwrap();
    assert_eq!(
        direct_fallback.default_channel.fallback_policy,
        FallbackPolicy::Direct
    );
    assert_eq!(ResidentialChannelConfig::at(1).unwrap().port, 7899);
    assert_eq!(c.policy.latency_thresholds_ms, [300, 600, 1200]);
    assert_eq!(c.policy.sample_interval_secs, 60);
    assert_eq!(c.policy.degrade_confirm_count, 2);
    assert_eq!(c.policy.min_dwell_secs, 300);
    assert_eq!(c.policy.circuit_breaker_base_secs, 120);
    assert_eq!(serde_json::from_value::<CoreConfig>(json!(c)).unwrap(), c);
}
#[test]
fn latency_tiers_use_new_boundaries_without_overwriting_saved_values() {
    let defaults = SelectionPolicy::default();
    assert_eq!(
        [299, 300, 599, 600, 1199, 1200].map(|ms| tier(ms, &defaults)),
        [0, 1, 1, 2, 2, 3]
    );
    let saved: CoreConfig = serde_json::from_value(json!({
        "policy": {
            "latency_thresholds_ms": [600, 900, 1500],
            "sample_interval_secs": 180
        }
    }))
    .unwrap();
    assert_eq!(saved.policy.latency_thresholds_ms, [600, 900, 1500]);
    assert_eq!(saved.policy.sample_interval_secs, 180);
    assert_eq!(tier(550, &saved.policy), 0);
}
#[test]
fn pinned_selector_fallback_and_accessors() {
    let (c, n) = fixture();
    let mut s: Selector = serde_json::from_str("{}").unwrap();
    assert_eq!(s.pinned, None);
    assert_eq!(s.dwell_remaining(0, &c.policy), 0);
    s.pinned = Some("b".into());
    let samples = Samples::from([("a".into(), 50), ("b".into(), 300)]);
    let ranked = s.rank(pool(&c, &n, None, true), &samples, &c.policy, 100);
    assert_eq!(s.choose(&ranked, &samples, &c.policy, 100).as_deref(), Some("b"));
    assert_eq!(s.since(), 100);
    assert_eq!(s.streak(), 0);
    assert_eq!(s.dwell_remaining(160, &c.policy), 240);
    // When pinned node drops out of ranked, fall back instead of sticking.
    let only_a = Samples::from([("a".into(), 50)]);
    let ranked = s.rank(pool(&c, &n, None, true), &only_a, &c.policy, 170);
    assert_eq!(s.choose(&ranked, &only_a, &c.policy, 170).as_deref(), Some("a"));
    s.record("b", false, 170, &c.policy);
    assert_eq!(s.cooldown_count(170), 1);
    assert_eq!(s.cooldown_remaining("b", 200), 90);
    assert_eq!(s.cooldown_count(290), 0);
}
#[test]
fn region_counts_best_latency() {
    let mk = |id: &str, region: &str| ProxyNode {
        id: id.into(),
        region: region.into(),
        region_name: region.into(),
        ..Default::default()
    };
    let nodes = [mk("a", "HK"), mk("b", "HK"), mk("c", "JP")];
    let samples = Samples::from([("a".into(), 140), ("b".into(), 80), ("c".into(), 0)]);
    let rows = counts_with_samples(&nodes, &samples);
    assert_eq!(rows[0].code, "HK");
    assert_eq!(rows[0].count, 2);
    assert_eq!(rows[0].best_latency_ms, Some(80));
    assert_eq!(rows[1].code, "JP");
    assert_eq!(rows[1].best_latency_ms, None);
}
