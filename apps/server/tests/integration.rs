#![cfg(unix)]
use reqwest::{Client, Response, StatusCode, header};
use serde_json::json;
use std::{
    net::TcpListener,
    process::{Child, Command},
    time::Duration,
};
use tempfile::TempDir;
use tokio::time::{sleep, timeout};

const PASSWORD: &str = "test-password-only";
struct Server {
    dir: TempDir,
    url: String,
    process: Child,
    client: Client,
}
impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}
fn command(dir: &TempDir) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zelu-server"));
    cmd.env_clear()
        .env("ZELU_STATE_DIR", dir.path())
        .env("ZELU_RUNTIME_DIR", dir.path().join("run"))
        .env("ZELU_ADMIN_PASSWORD", PASSWORD)
        .env("ZELU_MIHOMO_BIN", dir.path().join("unused"));
    cmd
}
impl Server {
    async fn start(trusted: bool) -> Self {
        zelu_core::install_crypto_provider();
        let dir = tempfile::tempdir().unwrap();
        let addr = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let mut cmd = command(&dir);
        if trusted {
            cmd.env("ZELU_TRUSTED_PROXIES", "127.0.0.1")
                .env("ZELU_ORIGIN", "https://example.com");
        }
        let process = cmd
            .env("ZELU_LISTEN", addr.to_string())
            .arg("serve")
            .spawn()
            .unwrap();
        let server = Self {
            dir,
            url: format!("http://{addr}"),
            process,
            client: Client::builder()
                .no_proxy()
                .timeout(Duration::from_secs(10))
                .build()
                .unwrap(),
        };
        timeout(Duration::from_secs(12), async {
            while !server
                .get("/healthz", "")
                .send()
                .await
                .is_ok_and(|r| r.status().is_success())
            {
                sleep(Duration::from_millis(40)).await
            }
        })
        .await
        .unwrap();
        server
    }
    fn get(&self, path: &str, cookie: &str) -> reqwest::RequestBuilder {
        self.client
            .get(format!("{}{path}", self.url))
            .header(header::COOKIE, cookie)
    }
    fn post(&self, path: &str, cookie: &str) -> reqwest::RequestBuilder {
        self.client
            .post(format!("{}{path}", self.url))
            .header(header::COOKIE, cookie)
    }
    async fn attempt(&self, name: &str, ip: &str, password: &str) -> Response {
        self.post("/api/auth/login", "")
            .header("x-forwarded-for", ip)
            .json(&json!({"username":name,"password":password}))
            .send()
            .await
            .unwrap()
    }
    async fn login(&self, password: &str) -> String {
        let r = self.attempt("admin", "192.0.2.1", password).await;
        assert_eq!(r.status(), 200);
        r.headers()[header::SET_COOKIE]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned()
    }
    async fn shutdown(&mut self) {
        assert!(
            Command::new("kill")
                .args(["-TERM", &self.process.id().to_string()])
                .status()
                .unwrap()
                .success()
        );
        timeout(Duration::from_secs(12), async {
            loop {
                if let Some(status) = self.process.try_wait().unwrap() {
                    assert!(status.success());
                    break;
                }
                sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn session_password_single_admin_and_shutdown() {
    let mut app = Server::start(false).await;
    assert_eq!(
        app.get("/api/status", "").send().await.unwrap().status(),
        401
    );
    let a = app.login(PASSWORD).await;
    let b = app.login(PASSWORD).await;
    assert!(
        !command(&app.dir)
            .args(["admin", "other"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let new = "changed-test-password";
    let response = app
        .post("/api/auth/password", &a)
        .json(&json!({"current":PASSWORD,"password":new}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 204);
    assert_eq!(
        app.get("/api/auth/me", &b).send().await.unwrap().status(),
        401
    );
    assert_eq!(
        app.get("/api/auth/me", &a).send().await.unwrap().status(),
        200
    );
    assert_eq!(
        app.post("/api/auth/logout", &a)
            .send()
            .await
            .unwrap()
            .status(),
        204
    );
    assert_eq!(
        app.get("/api/status", &a).send().await.unwrap().status(),
        401
    );
    let c = app.login(new).await;
    assert_eq!(
        app.post("/api/core/start", &c)
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    app.shutdown().await;
    let db = rusqlite::Connection::open(app.dir.path().join("zelu.sqlite")).unwrap();
    assert!(
        db.query_row("SELECT started FROM runtime", [], |r| r.get::<_, bool>(0))
            .unwrap()
    );
}
#[tokio::test]
async fn origin_assets_and_server_policy() {
    let app = Server::start(true).await;
    for path in [
        "/admin/",
        "/admin/ui/dom.js",
        "/admin/ui/icons.js",
        "/admin/ui/workspace.js",
        "/admin/ui/diagnostics.js",
        "/admin/ui/styles/tokens.css",
        "/admin/app.js",
    ] {
        let r = app.get(path, "").send().await.unwrap();
        assert_eq!(r.status(), 200);
        assert!(
            r.headers()["content-security-policy"]
                .to_str()
                .unwrap()
                .contains("default-src 'none'")
        );
        assert_eq!(
            app.get(path, "")
                .header(header::IF_NONE_MATCH, &r.headers()[header::ETAG])
                .send()
                .await
                .unwrap()
                .status(),
            304
        );
    }
    assert_eq!(
        app.get("/admin/ui/ui.test.mjs", "")
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
    for origin in [
        "https://evil-example.com",
        "http://example.com",
        "https://example.com:8443",
        "null",
    ] {
        assert_eq!(
            app.post("/api/auth/login", "")
                .header(header::ORIGIN, origin)
                .send()
                .await
                .unwrap()
                .status(),
            403
        );
    }
    let cookie = app.login(PASSWORD).await;
    let url = format!("{}/api/config", app.url);
    let put = || {
        app.client
            .put(&url)
            .header(header::COOKIE, &cookie)
            .header(header::ORIGIN, "https://example.com")
    };
    let response = put()
        .json(&json!({"default_channel":{"take_system_proxy":true}}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 400);
    assert!(response.text().await.unwrap().contains("take_system_proxy"));
    assert_eq!(
        app.get("/api/ports/suggest", "")
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let config = json!({"default_channel":{"enabled":false,"port":7898}});
    assert_eq!(put().json(&config).send().await.unwrap().status(), 200);
    let port = app
        .get("/api/ports/suggest", &cookie)
        .send()
        .await
        .unwrap()
        .json::<u16>()
        .await
        .unwrap();
    assert!(port > 7898);
    let response = put().json(&"a".repeat(1024 * 1024)).send().await.unwrap();
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "application/json");
}
#[tokio::test]
async fn account_limit_across_trusted_client_ips() {
    let app = Server::start(true).await;
    for i in 1..=5 {
        assert_eq!(
            app.attempt("admin", &format!("192.0.2.{i}"), "wrong")
                .await
                .status(),
            401
        )
    }
    assert_eq!(
        app.attempt("admin", "192.0.2.7", PASSWORD).await.status(),
        429
    );
}
#[tokio::test]
async fn spoofed_forwarding_cannot_evade_ip_limit() {
    let app = Server::start(false).await;
    for i in 1..=20 {
        assert_eq!(
            app.attempt(&format!("name{i}"), &format!("192.0.2.{i}"), "wrong")
                .await
                .status(),
            401
        )
    }
    assert_eq!(
        app.attempt("admin", "192.0.2.22", PASSWORD).await.status(),
        429
    );
}
