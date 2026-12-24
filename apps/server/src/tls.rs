use axum::Router;
use axum_server::tls_rustls::{RustlsConfig, from_tcp_rustls};
use std::{
    io,
    net::SocketAddr,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use tokio::{fs, net::TcpListener, time::interval};

const RELOAD_INTERVAL: Duration = Duration::from_secs(30);

#[derive(PartialEq, Eq)]
struct Stamp {
    path: PathBuf,
    modified: SystemTime,
    len: u64,
}

impl Stamp {
    async fn read(path: &Path) -> io::Result<Self> {
        // Resolve symlinks so a generation switch is visible even with identical mtimes.
        let path = fs::canonicalize(path).await?;
        let metadata = fs::metadata(&path).await?;
        if !metadata.is_file() {
            return Err(io::Error::other("TLS requires regular files"));
        }
        Ok(Self {
            path,
            modified: metadata.modified()?,
            len: metadata.len(),
        })
    }
}

async fn stamps(cert: &Path, key: &Path) -> io::Result<(Stamp, Stamp)> {
    tokio::try_join!(Stamp::read(cert), Stamp::read(key))
}

pub(super) struct Tls {
    cert: PathBuf,
    key: PathBuf,
    loaded: (Stamp, Stamp),
    config: RustlsConfig,
}

impl Tls {
    pub(super) async fn load(
        cert: Option<PathBuf>,
        key: Option<PathBuf>,
        https_origin: bool,
    ) -> anyhow::Result<Option<Self>> {
        let (cert, key) = match (cert, key) {
            (None, None) => return Ok(None),
            (Some(cert), Some(key)) => (cert, key),
            _ => anyhow::bail!("ZELU_TLS_CERT 和 ZELU_TLS_KEY 必须同时设置"),
        };
        anyhow::ensure!(https_origin, "启用 TLS 时 ZELU_ORIGIN 必须使用 HTTPS");
        let unavailable = |_| anyhow::anyhow!("TLS 证书或私钥不可用，请检查文件格式和权限");
        let loaded = stamps(&cert, &key).await.map_err(unavailable)?;
        let config = RustlsConfig::from_pem_file(&loaded.0.path, &loaded.1.path)
            .await
            .map_err(unavailable)?;
        Ok(Some(Self {
            cert,
            key,
            loaded,
            config,
        }))
    }

    async fn watch(self) {
        let mut last = Some(self.loaded);
        let mut last_failed: Option<Option<(Stamp, Stamp)>> = None;
        let mut poll = interval(RELOAD_INTERVAL);
        loop {
            poll.tick().await;
            let next = stamps(&self.cert, &self.key).await.ok();
            if next == last && last_failed.is_none() {
                continue;
            }
            if let Some((cert, key)) = next.as_ref()
                && self
                    .config
                    .reload_from_pem_file(&cert.path, &key.path)
                    .await
                    .is_ok()
            {
                println!("TLS 证书已更新");
                last = next;
                last_failed = None;
            } else if last_failed.as_ref() != Some(&next) {
                eprintln!("TLS 证书更新失败，继续使用上一次配置");
                last_failed = Some(next);
            }
        }
    }

    pub(super) async fn serve(
        self,
        listener: TcpListener,
        app: Router,
        handle: axum_server::Handle<SocketAddr>,
    ) -> io::Result<()> {
        let server = from_tcp_rustls(listener.into_std()?, self.config.clone())?;
        tokio::select! {
            result = server.handle(handle).serve(app.into_make_service_with_connect_info::<SocketAddr>()) => result,
            () = self.watch() => unreachable!(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Tls;
    #[tokio::test]
    async fn invalid_tls_never_downgrades_to_http() {
        let _ = rustls::ClientConfig::builder();
        let dir = tempfile::tempdir().unwrap();
        let invalid = dir.path().join("invalid.pem");
        std::fs::write(&invalid, "invalid").unwrap();
        assert!(Tls::load(None, None, false).await.unwrap().is_none());
        assert!(Tls::load(Some(invalid.clone()), None, true).await.is_err());
        assert!(Tls::load(None, Some(invalid.clone()), true).await.is_err());
        assert!(
            Tls::load(Some(invalid.clone()), Some(invalid), true)
                .await
                .is_err()
        );
    }
}
