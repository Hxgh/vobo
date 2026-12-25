use crate::{compiler::ChannelUnit, engine::EngineAdapter};
use anyhow::{Result, bail};
use std::{collections::BTreeSet, time::Duration};
use vobo_proto::*;
pub fn diagnose(errors: impl IntoIterator<Item = DiagnosticLayer>) -> Option<DiagnosticIssue> {
    use DiagnosticLayer::*;
    let layer = errors.into_iter().min()?;
    let action = match layer {
        Network => "检查本机网络连接",
        Dns => "检查本地 DNS",
        Subscription => "检查订阅地址并刷新",
        Transit => "检查地区和前置节点",
        Residential => "检查家宽认证和连通性",
        IpDrift => "核对预期出口 IP",
        Engine => "检查端口占用和内核",
    };
    Some(DiagnosticIssue {
        layer,
        action: action.into(),
    })
}
pub async fn confirm(
    engine: &mut impl EngineAdapter,
    u: &ChannelUnit,
    window: Duration,
) -> Result<()> {
    tokio::time::timeout(window, async {
        while !engine.healthy(u).await {
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await?;
    Ok(())
}
pub async fn publish(
    engine: &mut impl EngineAdapter,
    old: &[ChannelUnit],
    new: &[ChannelUnit],
    window: Duration,
    commit: impl FnOnce() -> Result<()>,
) -> Result<()> {
    publish_async(engine, old, new, window, async { commit() }).await
}
pub(crate) async fn publish_async(
    engine: &mut impl EngineAdapter,
    old: &[ChannelUnit],
    new: &[ChannelUnit],
    window: Duration,
    commit: impl Future<Output = Result<()>>,
) -> Result<()> {
    let changed: BTreeSet<_> = old
        .iter()
        .filter(|u| !new.contains(u))
        .chain(new.iter().filter(|u| !old.contains(u)))
        .map(|u| &u.id)
        .collect();
    let affected = |u: &&ChannelUnit| changed.contains(&u.id);
    for u in new.iter().filter(affected) {
        engine.validate(u)?;
    }
    let mut touched = BTreeSet::new();
    let attempt = async {
        for u in old.iter().filter(|u| !new.iter().any(|n| n.id == u.id)) {
            touched.insert(&u.id);
            engine.stop(&u.id)?;
        }
        for u in new.iter().filter(affected) {
            touched.insert(&u.id);
            if let Some(previous) = old.iter().find(|o| o.id == u.id) {
                engine.reload(previous, u)?;
            } else {
                engine.start(u)?;
            }
            confirm(engine, u, window).await?;
        }
        commit.await
    }
    .await;
    if let Err(e) = attempt {
        let mut failed = false;
        for u in new
            .iter()
            .filter(|u| touched.contains(&u.id) && !old.iter().any(|o| o.id == u.id))
        {
            failed |= engine.stop(&u.id).is_err();
        }
        for u in old.iter().filter(|u| touched.contains(&u.id)) {
            let restored = match new.iter().find(|n| n.id == u.id) {
                Some(candidate) => engine.reload(candidate, u),
                None => engine.start(u),
            };
            failed |= restored.is_err() || confirm(engine, u, window).await.is_err();
        }
        if failed {
            bail!("rollback health check failed: {e}")
        }
        return Err(e);
    }
    Ok(())
}
#[derive(Default)]
pub struct Backoff {
    pub next: u64,
    failures: u32,
}
impl Backoff {
    pub fn fail(&mut self, now: u64) {
        self.next = now.saturating_add(1 << self.failures.min(6));
        self.failures = self.failures.saturating_add(1);
    }
}
