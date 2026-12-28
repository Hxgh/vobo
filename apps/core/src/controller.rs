use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Request, client::conn::http1};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use std::{net::SocketAddr, time::Duration};
use tokio::io::{AsyncRead, AsyncWrite};
use vobo_proto::*;
#[derive(Clone)]
pub enum Endpoint {
    Local(String),
    Tcp(SocketAddr),
}
#[derive(Clone)]
pub struct Controller {
    pub endpoint: Endpoint,
    pub secret: String,
}
fn encode(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}
impl From<&crate::compiler::ChannelUnit> for Controller {
    fn from(u: &crate::compiler::ChannelUnit) -> Self {
        Self {
            endpoint: Endpoint::Local(u.endpoint.clone()),
            secret: u.secret.clone(),
        }
    }
}
impl Controller {
    async fn request(&self, method: &str, path: &str, body: Value) -> Result<Value> {
        tokio::time::timeout(Duration::from_secs(8), async {
            let stream: Box<dyn Stream> = match &self.endpoint {
                Endpoint::Tcp(addr) => {
                    ensure!(addr.ip().is_loopback(), "nonlocal controller");
                    Box::new(tokio::net::TcpStream::connect(addr).await?)
                }
                #[cfg(unix)]
                Endpoint::Local(path) => Box::new(tokio::net::UnixStream::connect(path).await?),
                #[cfg(windows)]
                Endpoint::Local(path) => Box::new(open_pipe(path).await?),
            };
            let (mut tx, conn) = http1::handshake(TokioIo::new(stream)).await?;
            let req = Request::builder()
                .method(method)
                .uri(path)
                .header("host", "localhost")
                .header("authorization", format!("Bearer {}", self.secret))
                .header("content-type", "application/json")
                .body(Full::new(if body.is_null() {
                    Bytes::new()
                } else {
                    Bytes::from(serde_json::to_vec(&body)?)
                }))?;
            let read = async move {
                let response = tx.send_request(req).await?;
                ensure!(
                    response.status().is_success(),
                    "controller HTTP {}",
                    response.status()
                );
                let mut body = response.into_body();
                let mut buf = vec![];
                while let Some(frame) = body.frame().await {
                    if let Ok(bytes) = frame?.into_data() {
                        buf.extend_from_slice(&bytes);
                        ensure!(buf.len() < 16 * 1024 * 1024, "oversize controller response");
                        if path == "/traffic"
                            && let Ok(v) = serde_json::from_slice(&buf)
                        {
                            return Ok(v);
                        }
                    }
                }
                if buf.is_empty() {
                    Ok(Value::Null)
                } else {
                    Ok(serde_json::from_slice(&buf)?)
                }
            };
            tokio::pin!(read);
            tokio::select! {biased;v=&mut read=>v,result=conn=>{result?;read.await}}
        })
        .await?
    }
    pub async fn version(&self) -> Result<Value> {
        self.request("GET", "/version", Value::Null).await
    }
    pub(crate) async fn rule_providers(&self) -> Result<Value> {
        self.request("GET", "/providers/rules", Value::Null).await
    }
    pub async fn proxies(&self) -> Result<Value> {
        self.request("GET", "/proxies", Value::Null).await
    }
    pub async fn select(&self, group: &str, name: &str) -> Result<()> {
        self.request(
            "PUT",
            &format!("/proxies/{}", encode(group)),
            json!({"name":name}),
        )
        .await?;
        Ok(())
    }
    pub async fn delay(&self, name: &str) -> Result<u32> {
        let v = self
            .request(
                "GET",
                &format!(
                    "/proxies/{}/delay?timeout=5000&url={}",
                    encode(name),
                    encode(crate::prober::TEST_URL)
                ),
                Value::Null,
            )
            .await?;
        Ok(v["delay"]
            .as_u64()
            .filter(|d| *d > 0)
            .context("unreachable")? as u32)
    }
    pub async fn connections(&self) -> Result<Vec<FlowEntry>> {
        let v = self.request("GET", "/connections", Value::Null).await?;
        if v["connections"].is_null() {
            return Ok(vec![]);
        }
        Ok(serde_json::from_value(v["connections"].clone())?)
    }
    pub async fn traffic_totals(&self) -> Result<(u64, u64)> {
        let v = self.request("GET", "/connections", Value::Null).await?;
        let up = v["uploadTotal"].as_u64().unwrap_or(0);
        let down = v["downloadTotal"].as_u64().unwrap_or(0);
        Ok((up, down))
    }
    pub async fn close(&self, id: &str) -> Result<()> {
        self.request(
            "DELETE",
            &format!("/connections/{}", encode(id)),
            Value::Null,
        )
        .await?;
        Ok(())
    }
    pub async fn traffic(&self) -> Result<TrafficSnapshot> {
        let mut v: TrafficSnapshot =
            serde_json::from_value(self.request("GET", "/traffic", Value::Null).await?)?;
        v.timestamp = crate::now();
        Ok(v)
    }
}
#[cfg(windows)]
async fn open_pipe(path: &str) -> Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    use tokio::net::windows::named_pipe::ClientOptions;
    use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    let mut wait = Duration::from_millis(10);
    loop {
        match ClientOptions::new().open(path) {
            Ok(pipe) => return Ok(pipe),
            Err(e) => {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if e.raw_os_error() != Some(ERROR_PIPE_BUSY as i32) || remaining.is_zero() {
                    return Err(e.into());
                }
                tokio::time::sleep(wait.min(remaining)).await;
                wait = (wait * 2).min(Duration::from_millis(100));
            }
        }
    }
}
trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}
