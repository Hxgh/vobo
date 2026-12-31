use anyhow::{Context, Result, ensure};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Request, client::conn::http1};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, de::DeserializeOwned};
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
// Decode just one view of /connections. In particular, reading totals must not
// allocate the full array of flows and their metadata on every traffic sample.
#[derive(Default, Deserialize)]
struct Connections {
    connections: Option<Vec<FlowEntry>>,
}
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct TrafficTotals {
    upload_total: Value,
    download_total: Value,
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
    async fn request<T: DeserializeOwned + Default>(
        &self,
        method: &str,
        path: &str,
        body: Value,
    ) -> Result<T> {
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
                    return Ok(T::default());
                }
                // A non-object previously behaved like a response with no fields.
                if path == "/connections"
                    && buf.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{')
                {
                    serde_json::from_slice::<serde::de::IgnoredAny>(&buf)?;
                    return Ok(T::default());
                }
                Ok(serde_json::from_slice(&buf)?)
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
        self.request::<Value>(
            "PUT",
            &format!("/proxies/{}", encode(group)),
            json!({"name":name}),
        )
        .await?;
        Ok(())
    }
    pub async fn delay(&self, name: &str) -> Result<u32> {
        let v: Value = self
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
        let v: Connections = self.request("GET", "/connections", Value::Null).await?;
        Ok(v.connections.unwrap_or_default())
    }
    pub async fn traffic_totals(&self) -> Result<(u64, u64)> {
        let v: TrafficTotals = self.request("GET", "/connections", Value::Null).await?;
        let up = v.upload_total.as_u64().unwrap_or(0);
        let down = v.download_total.as_u64().unwrap_or(0);
        Ok((up, down))
    }
    pub async fn close(&self, id: &str) -> Result<()> {
        self.request::<Value>(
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

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    async fn reply<T>(body: &str, read: impl AsyncFnOnce(&Controller) -> Result<T>) -> Result<T> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let controller = Controller {
            endpoint: Endpoint::Tcp(listener.local_addr()?),
            secret: String::new(),
        };
        let serve = async {
            let (mut socket, _) = listener.accept().await?;
            let mut lines = BufReader::new(&mut socket).lines();
            while lines
                .next_line()
                .await?
                .is_some_and(|line| !line.is_empty())
            {}
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await
        };
        let (sent, result) = tokio::join!(serve, read(&controller));
        sent?;
        result
    }

    #[tokio::test]
    async fn connections_and_totals_decode_only_their_own_fields() -> Result<()> {
        let body = r#" {
            "connections":[{"id":"a","chains":["default"],"rule":"RuleSet","rulePayload":"geoip-cn","metadata":{"host":"example.com","extra":[true,3]}}],
            "uploadTotal":123,"downloadTotal":456
        }"#;
        let flows = reply(body, Controller::connections).await?;
        assert_eq!(flows[0].id, "a");
        assert_eq!(flows[0].chains, ["default"]);
        assert_eq!(flows[0].rule, "RuleSet");
        assert_eq!(flows[0].rule_payload, "geoip-cn");
        assert_eq!(flows[0].metadata["extra"], json!([true, 3]));
        let roundtrip: FlowEntry = serde_json::from_value(serde_json::to_value(&flows[0])?)?;
        assert_eq!(roundtrip.rule, "RuleSet");
        assert_eq!(roundtrip.rule_payload, "geoip-cn");
        assert_eq!(reply(body, Controller::traffic_totals).await?, (123, 456));
        for empty in ["", "null", "[]", "{}", r#"{"connections":null}"#] {
            assert!(reply(empty, Controller::connections).await?.is_empty());
            assert_eq!(reply(empty, Controller::traffic_totals).await?, (0, 0));
        }
        let invalid = r#"{"connections":[{"upload":false}],"uploadTotal":-1,"downloadTotal":42}"#;
        assert!(reply(invalid, Controller::connections).await.is_err());
        assert_eq!(reply(invalid, Controller::traffic_totals).await?, (0, 42));
        assert!(reply("{", Controller::traffic_totals).await.is_err());
        Ok(())
    }
}
