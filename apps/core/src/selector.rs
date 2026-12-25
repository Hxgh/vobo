use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use vobo_proto::*;
pub type Samples = BTreeMap<String, u32>;
#[derive(Clone, Default, Serialize, Deserialize)]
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
    let mut sources: Vec<_> = cfg.subscriptions.iter().filter(|s| s.enabled).collect();
    sources.sort_by_key(|s| (Some(&s.id) != d.active_subscription_id.as_ref(), s.priority));
    let mut ids: Vec<_> = sources.iter().map(|s| &s.id).collect();
    let filter = match transit {
        Some(Transit::Direct) => return vec![],
        Some(Transit::SelectedSubscriptions {
            subscription_ids,
            regions,
        }) => {
            ids = subscription_ids
                .iter()
                .filter(|id| ids.contains(id))
                .collect();
            regions
        }
        _ => {
            if !d.auto_fallback_subscriptions {
                if let Some(id) = &d.active_subscription_id {
                    ids.retain(|i| *i == id);
                } else {
                    ids.truncate(1);
                }
            }
            &d.selected_regions
        }
    };
    let all: Vec<_> = ids
        .into_iter()
        .flat_map(|id| {
            nodes.iter().filter(move |n| {
                &n.subscription_id == id
                    && crate::region::eligible(n, &cfg.policy, transit.is_some())
            })
        })
        .collect();
    if !regions || filter.is_empty() {
        return all;
    }
    let selected: Vec<_> = all
        .iter()
        .copied()
        .filter(|n| filter.contains(&n.region))
        .collect();
    if selected.is_empty() && d.empty_region_policy == EmptyRegionPolicy::FallbackAll {
        all
    } else {
        selected
    }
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
        let mut priority = BTreeMap::new();
        let mut ranked = Vec::new();
        for n in pool {
            let idx = priority.len();
            priority.entry(&n.subscription_id).or_insert(idx);
            if self.ready(&n.id, now) && samples.get(&n.id).is_some_and(|d| *d > 0) {
                ranked.push(n);
            }
        }
        ranked.sort_by_key(|n| {
            let ms = samples[&n.id];
            (tier(ms, p), priority[&n.subscription_id], ms)
        });
        ranked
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
        let best = ranked.first().map(|n| n.id.clone());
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
        self.current = best;
        self.since = now;
        self.current.clone()
    }
}
