use crate::{compiler::Probe, controller::Controller, rules, selector::Samples};
use anyhow::{Result, ensure};
use std::{net::IpAddr, time::Instant};
use zelu_proto::*;
pub const TEST_URL: &str = "https://www.gstatic.com/generate_204";
pub async fn sample(controller: &Controller, names: Vec<String>) -> Samples {
    let mut tasks = tokio::task::JoinSet::new();
    let mut out = Samples::new();
    for name in names {
        let c = controller.clone();
        tasks.spawn(async move {
            let d = c.delay(&name).await.ok()?;
            Some((name, d))
        });
        if tasks.len() >= 16
            && let Some(Ok(Some((n, d)))) = tasks.join_next().await
        {
            out.insert(n, d);
        }
    }
    while let Some(result) = tasks.join_next().await {
        if let Ok(Some((n, d))) = result {
            out.insert(n, d);
        }
    }
    out
}
pub trait ProbePath: Sync {
    fn select(&self, g: &str, n: &str) -> impl Future<Output = Result<()>> + Send;
    fn measure(&self, p: &Probe) -> impl Future<Output = Result<(u32, IpAddr, IpAddr)>> + Send;
}
impl ProbePath for Controller {
    async fn select(&self, g: &str, n: &str) -> Result<()> {
        self.select(g, n).await
    }
    async fn measure(&self, p: &Probe) -> Result<(u32, IpAddr, IpAddr)> {
        let proxy = reqwest::Proxy::all(format!("http://127.0.0.1:{}", p.port))?
            .basic_auth(&p.auth.username, &p.auth.password);
        let client = crate::client()
            .proxy(proxy)
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let start = Instant::now();
        ensure!(
            client.get(TEST_URL).send().await?.status() == 204,
            "probe failure"
        );
        let ms = start.elapsed().as_millis().max(1) as u32;
        let client = &client;
        let echo = |url| async move {
            client
                .get(url)
                .send()
                .await?
                .error_for_status()?
                .text()
                .await
        };
        let (a, b) = tokio::try_join!(
            echo("https://api.ipify.org"),
            echo("https://checkip.amazonaws.com")
        )?;
        Ok((ms, a.trim().parse()?, b.trim().parse()?))
    }
}
pub async fn verify(
    path: &impl ProbePath,
    p: &Probe,
    old: Option<&str>,
) -> Result<(ChannelStatus, Option<DiagnosticLayer>, Option<String>)> {
    let result = evaluate(path, p, old).await?;
    path.select(&rules::data(&p.id), result.2.as_deref().unwrap_or("REJECT"))
        .await?;
    Ok(result)
}
/// Only the probe group may change before the scheduler checks its generation.
pub(crate) async fn evaluate(
    path: &impl ProbePath,
    p: &Probe,
    old: Option<&str>,
) -> Result<(ChannelStatus, Option<DiagnosticLayer>, Option<String>)> {
    let probe = format!("probe-{}", p.id);
    let mut status = ChannelStatus {
        id: p.id.clone(),
        running: true,
        ..Default::default()
    };
    let mut best = None;
    let mut issue = DiagnosticLayer::Transit;
    let mut candidates: Vec<_> = p.chains.keys().collect();
    candidates.sort_by_key(|n| Some(n.as_str()) != old);
    for name in candidates {
        path.select(&probe, name).await?;
        match path.measure(p).await {
            Ok((ms, a, b)) if a == b && p.expected.is_none_or(|ip| ip == a) => {
                if status.latency_ms.is_none_or(|d| ms < d) {
                    best = Some(name.clone());
                    status.latency_ms = Some(ms);
                    status.exit_ip = Some(a);
                    status.current_node = p.chains[name].clone();
                }
                if old == Some(name) {
                    break;
                }
            }
            Ok((_, ip, _)) => {
                status.exit_ip = Some(ip);
                return Ok((status, Some(DiagnosticLayer::IpDrift), None));
            }
            Err(_) => {
                issue = DiagnosticLayer::Residential;
                if old == Some(name) {
                    return Ok((status, Some(issue), None));
                }
            }
        }
    }
    if let Some(name) = best {
        status.locked = false;
        Ok((status, None, Some(name)))
    } else {
        Ok((status, Some(issue), None))
    }
}
