use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use vobo_proto::*;
pub type Samples = BTreeMap<String, u32>;
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Selector {
    pub current: Option<String>,
    pub pinned: Option<String>,
    since: u64,
    streak: u32,
    cooldown: BTreeMap<String, (u32, u64)>,
}
pub fn tier(ms: u32, p: &SelectionPolicy) -> usize {
    p.latency_thresholds_ms.partition_point(|&t| ms >= t)
}
pub fn pool<'a>(
    cfg: &CoreConfig,
    nodes: &'a [ProxyNode],
    transit: Option<&Transit>,
    regions: bool,
) -> Vec<&'a ProxyNode> {
    let d = &cfg.default_channel;
    let sources = cfg.subscriptions.iter().filter(|s| s.enabled);
    let (ids, filter) = match transit {
        Some(Transit::Direct) => return vec![],
        Some(Transit::SelectedSubscriptions {
            subscription_ids,
            regions,
        }) => {
            let enabled: BTreeSet<_> = sources.map(|s| &s.id).collect();
            let ids = subscription_ids
                .iter()
                .filter(|id| enabled.contains(id))
                .collect();
            (ids, regions)
        }
        _ => {
            let mut sources: Vec<_> = sources.collect();
            sources.sort_by_key(|s| (Some(&s.id) != d.active_subscription_id.as_ref(), s.priority));
            let mut ids: Vec<_> = sources.into_iter().map(|s| &s.id).collect();
            if !d.auto_fallback_subscriptions {
                if let Some(id) = &d.active_subscription_id {
                    ids.retain(|i| *i == id);
                } else {
                    ids.truncate(1);
                }
            }
            (ids, &d.selected_regions)
        }
    };
    let eligible = |n: &&ProxyNode| crate::region::eligible(n, &cfg.policy, transit.is_some());
    let mut all = Vec::new();
    match ids.as_slice() {
        [] => return all,
        [id] => all.extend(
            nodes
                .iter()
                .filter(|n| &n.subscription_id == *id && eligible(n)),
        ),
        _ => {
            // Snapshots normally have one run per subscription. Preserve interleaved
            // runs and explicit source order without scanning every node for each ID.
            let mut runs = BTreeMap::new();
            for run in nodes.chunk_by(|a, b| a.subscription_id == b.subscription_id) {
                runs.entry(&run[0].subscription_id)
                    .or_insert_with(Vec::new)
                    .push(run);
            }
            for id in ids {
                if let Some(parts) = runs.get(id) {
                    for part in parts {
                        all.extend(part.iter().filter(eligible));
                    }
                }
            }
        }
    }
    if regions && !filter.is_empty() {
        let selected = |n: &&ProxyNode| filter.contains(&n.region);
        if d.empty_region_policy == EmptyRegionPolicy::StrictLock || all.iter().any(selected) {
            all.retain(selected);
        }
    }
    all
}
impl Selector {
    pub fn since(&self) -> u64 {
        self.since
    }
    pub fn streak(&self) -> u32 {
        self.streak
    }
    pub fn cooldown_count(&self, now: u64) -> usize {
        self.cooldown.values().filter(|(_, until)| *until > now).count()
    }
    pub fn cooldown_remaining(&self, id: &str, now: u64) -> u64 {
        self.cooldown
            .get(id)
            .map_or(0, |(_, until)| until.saturating_sub(now))
    }
    pub fn dwell_remaining(&self, now: u64, p: &SelectionPolicy) -> u64 {
        if self.current.is_none() {
            return 0;
        }
        p.min_dwell_secs
            .saturating_sub(now.saturating_sub(self.since))
    }
    pub(crate) fn set_current(&mut self, id: String, now: u64) {
        self.streak = 0;
        self.current = Some(id);
        self.since = now;
    }
    pub fn ready(&self, id: &str, now: u64) -> bool {
        self.cooldown.get(id).is_none_or(|(_, until)| *until <= now)
    }
    pub fn record(&mut self, id: &str, ok: bool, now: u64, p: &SelectionPolicy) {
        if ok {
            self.cooldown.remove(id);
        } else if self.ready(id, now) {
            let (n, until) = self.cooldown.entry(id.into()).or_default();
            let factor = [2, 5, 15][(*n).min(2) as usize];
            *until = now.saturating_add(p.circuit_breaker_base_secs.saturating_mul(factor) / 2);
            *n = n.saturating_add(1);
        }
    }
    pub fn rank<'a>(
        &self,
        pool: Vec<&'a ProxyNode>,
        samples: &Samples,
        p: &SelectionPolicy,
        now: u64,
    ) -> Vec<&'a ProxyNode> {
        self.rank_top(pool, samples, p, now, usize::MAX)
    }
    pub(crate) fn rank_top<'a>(
        &self,
        pool: Vec<&'a ProxyNode>,
        samples: &Samples,
        p: &SelectionPolicy,
        now: u64,
        limit: usize,
    ) -> Vec<&'a ProxyNode> {
        if limit == 0 || samples.is_empty() {
            return vec![];
        }
        let mut priority = BTreeMap::new();
        let mut ranked = Vec::with_capacity(pool.len().min(samples.len()));
        for (index, n) in pool.iter().enumerate() {
            let idx = priority.len();
            let source = *priority.entry(&n.subscription_id).or_insert(idx);
            if self.ready(&n.id, now)
                && let Some(&ms) = samples.get(&n.id).filter(|&&ms| ms > 0)
            {
                // The original index preserves stable ties, including at the Top-K boundary.
                ranked.push((tier(ms, p), source, ms, index));
            }
        }
        if ranked.len() > limit {
            ranked.select_nth_unstable(limit);
            ranked.truncate(limit);
        }
        ranked.sort_unstable();
        ranked.iter().map(|&(_, _, _, i)| pool[i]).collect()
    }
    pub fn choose(
        &mut self,
        ranked: &[&ProxyNode],
        samples: &Samples,
        p: &SelectionPolicy,
        now: u64,
    ) -> Option<String> {
        if let Some(pinned) = self.pinned.as_ref()
            && ranked.iter().any(|n| &n.id == pinned)
        {
            self.streak = 0;
            if self.current.as_ref() != Some(pinned) {
                self.current = Some(pinned.clone());
                self.since = now;
            }
            return self.current.clone();
        }
        if let Some(old) = self.current.as_ref()
            && ranked.iter().any(|n| &n.id == old)
        {
            if tier(samples[old], p) == tier(samples[&ranked[0].id], p) {
                self.streak = 0;
                return self.current.clone();
            }
            self.streak = self.streak.saturating_add(1);
            if self.streak < p.degrade_confirm_count
                || now.saturating_sub(self.since) < p.min_dwell_secs
            {
                return self.current.clone();
            }
        }
        self.streak = 0;
        self.current = ranked.first().map(|n| n.id.clone());
        self.since = now;
        self.current.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, source: &str) -> ProxyNode {
        ProxyNode {
            id: id.into(),
            subscription_id: source.into(),
            ..Default::default()
        }
    }

    #[test]
    fn pool_preserves_source_order_and_interleaved_runs() {
        let mut cfg = CoreConfig::default();
        for id in ["a", "b", "c"] {
            cfg.subscriptions.push(SubscriptionSource {
                id: id.into(),
                enabled: id != "c",
                ..Default::default()
            });
        }
        cfg.default_channel.active_subscription_id = Some("b".into());
        let mut nodes = [
            node("1", "a"),
            node("2", "b"),
            node("3", "a"),
            node("4", "c"),
        ];
        assert_eq!(
            pool(&cfg, &nodes, None, true),
            [&nodes[1], &nodes[0], &nodes[2]]
        );
        let transit = Transit::SelectedSubscriptions {
            subscription_ids: vec!["a".into(), "c".into(), "b".into()],
            regions: vec![],
        };
        assert_eq!(
            pool(&cfg, &nodes, Some(&transit), true),
            [&nodes[0], &nodes[2], &nodes[1]]
        );
        nodes[2].region = "HK".into();
        cfg.default_channel.selected_regions = vec!["HK".into()];
        assert_eq!(pool(&cfg, &nodes, None, true), [&nodes[2]]);
    }

    #[test]
    fn top_k_keeps_source_priority_and_stable_latency_ties() {
        let policy = SelectionPolicy::default();
        let mut selector = Selector::default();
        let mut nodes = vec![
            node("missing", "a"),
            node("fast", "b"),
            node("slow", "a"),
            node("cold", "a"),
            node("zero", "a"),
        ];
        let mut samples = Samples::from([
            ("fast".into(), 10),
            ("slow".into(), 600),
            ("cold".into(), 5),
            ("zero".into(), 0),
        ]);
        selector.record("cold", false, 0, &policy);
        for i in (0..32).rev() {
            let id = format!("tie-{i}");
            nodes.push(node(&id, "a"));
            samples.insert(id, 200);
        }
        let mut expected: Vec<_> = nodes[5..].iter().collect();
        expected.extend([&nodes[1], &nodes[2]]);
        for k in [0, 1, 4, 32, 33, 34, usize::MAX] {
            let top = selector.rank_top(nodes.iter().collect(), &samples, &policy, 1, k);
            assert_eq!(top, expected[..k.min(expected.len())]);
        }
    }
}
