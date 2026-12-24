use crate::{
    auth::{self, login, logout, me, password},
    tls::Tls,
    web,
};
use anyhow::{Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};

use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::Write,
    net::{IpAddr, SocketAddr},
    path::{Path as FsPath, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};
use tokio::sync::{Mutex as AsyncMutex, Semaphore, watch};
use url::Url;
use zelu_core::{ZeluCore, compiler::Topology, engine::SubprocessEngine, store::Store};
use zelu_proto::{CoreCommand, CoreConfig, CoreStatus};

const VERSION: &str = env!("CARGO_PKG_VERSION");
#[derive(Clone)]
pub(crate) struct AppState {
    db: Arc<Mutex<Connection>>,
    core: Arc<AsyncMutex<ZeluCore<SubprocessEngine>>>,
    status: watch::Receiver<CoreStatus>,
    config: watch::Receiver<CoreConfig>,
    pub limits: Arc<Mutex<auth::AuthLimiter>>,
    pub slots: Arc<Semaphore>,
    pub secure: bool,
    pub trusted: Vec<IpAddr>,
    origin: Option<Url>,
    version: String,
}
impl AppState {
    pub fn db(&self) -> ApiResult<MutexGuard<'_, Connection>> {
        self.db.lock().map_err(|_| ApiError::INTERNAL)
    }
}
pub(crate) struct ApiError(pub StatusCode, pub &'static str);
pub(crate) type ApiResult<T> = Result<T, ApiError>;
impl ApiError {
    pub const INTERNAL: Self = Self(StatusCode::INTERNAL_SERVER_ERROR, "服务器内部错误");
}
impl From<rusqlite::Error> for ApiError {
    fn from(_: rusqlite::Error) -> Self {
        Self::INTERNAL
    }
}
impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(serde_json::json!({"error":self.1}))).into_response()
    }
}

fn key_for(dir: &FsPath) -> Result<[u8; 32]> {
    let bytes = if let Ok(p) = std::env::var("ZELU_MASTER_KEY_FILE") {
        std::fs::read(p)?
    } else if let Ok(v) = std::env::var("ZELU_MASTER_KEY") {
        v.into_bytes()
    } else {
        let p = dir.join("master.key");
        if p.exists() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(&p, fs::Permissions::from_mode(0o600))?;
            }
            let key = fs::read(p)?;
            ensure!(key.len() == 32, "master.key 长度无效");
            key
        } else {
            let k = rand::random::<[u8; 32]>();
            let mut opts = fs::OpenOptions::new();
            opts.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            let mut file = opts.open(p)?;
            file.write_all(&k)?;
            file.sync_all()?;
            k.to_vec()
        }
    };
    ensure!(!bytes.is_empty(), "主密钥不能为空");
    Ok(if bytes.len() == 32 {
        bytes
            .try_into()
            .map_err(|_| anyhow::anyhow!("主密钥长度无效"))?
    } else {
        Sha256::digest(bytes).into()
    })
}

fn router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/admin", get(web::index))
        .route("/admin/", get(web::index))
        .route("/admin/{*path}", get(web::asset))
        .route("/api/auth/login", post(login))
        .route("/api/auth/logout", post(logout))
        .route("/api/auth/me", get(me))
        .route("/api/auth/password", post(password))
        .route("/api/status", get(status))
        .route("/api/config", get(config).put(update_config))
        .route("/api/ports/suggest", get(suggest_port))
        .route("/api/core/start", post(start))
        .route("/api/core/stop", post(stop))
        .route("/api/core/check", post(check))
        .route("/api/subscriptions/{id}/refresh", post(refresh))
        .route("/api/flows", get(flows))
        .route("/api/flows/{id}", delete(close_flow))
        .route("/api/traffic", get(traffic))
        .route("/api/logs", get(logs).delete(clear_logs))
        .route("/api/metrics", get(metrics))
        .layer(DefaultBodyLimit::max(1024 * 1024))
        .with_state(state.clone())
        .layer(middleware::from_fn_with_state(state, security))
}

fn origin(s: &str) -> Option<Url> {
    let u = Url::parse(s).ok()?;
    (matches!(u.scheme(), "http" | "https")
        && u.host().is_some()
        && u.username().is_empty()
        && u.password().is_none()
        && u.path() == "/"
        && u.query().is_none()
        && u.fragment().is_none())
    .then_some(u)
}
fn same_origin(state: &AppState, req: &Request) -> bool {
    let h = req.headers();
    let Some(value) = h.get(header::ORIGIN) else {
        return h.get("sec-fetch-site").is_none_or(|v| v == "same-origin");
    };
    let Some(actual) = value.to_str().ok().and_then(origin) else {
        return false;
    };
    if let Some(expected) = &state.origin {
        return actual.origin() == expected.origin();
    }
    let Some(host) = req
        .uri()
        .authority()
        .map(|a| a.as_str())
        .or_else(|| h.get(header::HOST).and_then(|v| v.to_str().ok()))
    else {
        return false;
    };
    let scheme = if state.secure { "https" } else { "http" };
    origin(&format!("{scheme}://{host}")).is_some_and(|u| u.origin() == actual.origin())
}
async fn authorize(state: &AppState, mut req: Request, next: Next) -> ApiResult<Response> {
    let p = req.uri().path();
    if p.starts_with("/api/") {
        if !matches!(*req.method(), Method::GET | Method::HEAD) && !same_origin(state, &req) {
            return Err(ApiError(StatusCode::FORBIDDEN, "拒绝跨站请求"));
        }
        if p != "/api/auth/login" {
            let session = auth::session(state, req.headers())?;
            req.extensions_mut().insert(session);
        }
    }
    Ok(next.run(req).await)
}
async fn security(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let mut res = authorize(&state, req, next).await.into_response();
    if (res.status().is_client_error() || res.status().is_server_error())
        && res
            .headers()
            .get(header::CONTENT_TYPE)
            .is_none_or(|h| h != "application/json")
    {
        res = ApiError(
            res.status(),
            match res.status() {
                StatusCode::PAYLOAD_TOO_LARGE => "请求体过大",
                StatusCode::NOT_FOUND => "资源不存在",
                _ => "请求处理失败",
            },
        )
        .into_response();
    }
    let h = res.headers_mut();
    h.entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-store"));
    h.insert(header::CONTENT_SECURITY_POLICY,HeaderValue::from_static("default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self'; font-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if state.secure {
        h.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000"),
        );
    }
    res
}
async fn healthz(State(state): State<AppState>) -> impl IntoResponse {
    let s = state.status.borrow();
    Json(
        serde_json::json!({"ok":true,"service":"zelu-server","version":VERSION,"state":format!("{:?}",s.state),"channels":s.residential_channels.len()}),
    )
}

#[derive(serde::Serialize)]
struct ChannelInfo {
    id: String,
    name: String,
    address: String,
    allowed_ips: Vec<String>,
}
#[derive(serde::Serialize)]
struct Status {
    channels: Vec<ChannelInfo>,
    server_version: &'static str,
    mihomo_version: String,
    core: CoreStatus,
}
async fn status(State(state): State<AppState>) -> impl IntoResponse {
    let c = state.config.borrow();
    let d = &c.default_channel;
    let mut channels = vec![ChannelInfo {
        id: "default".into(),
        name: "默认通道".into(),
        address: format!("{}:{}", d.listen_host, d.port),
        allowed_ips: d.allowed_ips.clone(),
    }];
    channels.extend(c.residential_channels.iter().map(|ch| ChannelInfo {
        id: ch.id.clone(),
        name: if ch.name.is_empty() {
            ch.id.clone()
        } else {
            ch.name.clone()
        },
        address: format!("{}:{}", ch.listen_host, ch.port),
        allowed_ips: ch.allowed_ips.clone(),
    }));
    Json(Status {
        channels,
        server_version: VERSION,
        mihomo_version: state.version,
        core: state.status.borrow().clone(),
    })
}
async fn config(State(state): State<AppState>) -> impl IntoResponse {
    Json(state.config.borrow().clone())
}
async fn suggest_port(State(state): State<AppState>) -> ApiResult<Json<u16>> {
    let config = state.config.borrow();
    let mut used = vec![config.default_channel.port];
    used.extend(config.residential_channels.iter().map(|c| c.port));
    (7898..=u16::MAX)
        .find(|port| {
            !used.contains(port)
                && std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, *port)).is_ok()
        })
        .map(Json)
        .ok_or(ApiError(StatusCode::CONFLICT, "没有可用端口"))
}
async fn update_config(
    State(state): State<AppState>,
    Json(c): Json<CoreConfig>,
) -> ApiResult<Response> {
    if c.default_channel.take_system_proxy {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "服务端不支持接管系统代理（take_system_proxy）",
        ));
    }
    command(&state, CoreCommand::Apply(Box::new(c))).await
}
async fn command(state: &AppState, c: CoreCommand) -> ApiResult<Response> {
    let mut core = state.core.lock().await;
    let started = match &c {
        CoreCommand::Start | CoreCommand::Apply(_) | CoreCommand::Refresh(_) => Some(true),
        CoreCommand::Stop => Some(false),
        _ => None,
    };
    let apply = matches!(c, CoreCommand::Apply(_));
    let reply = core.execute(c).await.map_err(|_| {
        ApiError(
            StatusCode::BAD_REQUEST,
            "核心操作失败，请检查配置和诊断日志",
        )
    })?;
    if let Some(started) = started {
        state
            .db()?
            .execute("UPDATE runtime SET started=? WHERE id=1", [started])?;
    }
    if apply {
        return Ok(Json(core.config()).into_response());
    }
    Ok(Json(reply).into_response())
}
macro_rules! cmd {
    ($name:ident,$variant:expr) => {
        async fn $name(State(state): State<AppState>) -> ApiResult<Response> {
            command(&state, $variant).await
        }
    };
}
cmd!(start, CoreCommand::Start);
cmd!(stop, CoreCommand::Stop);
cmd!(check, CoreCommand::Check);
cmd!(flows, CoreCommand::Flows);
cmd!(traffic, CoreCommand::Traffic);
cmd!(logs, CoreCommand::Logs);
cmd!(clear_logs, CoreCommand::ClearLogs);
async fn refresh(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Response> {
    command(&state, CoreCommand::Refresh(id)).await
}
async fn close_flow(State(state): State<AppState>, Path(id): Path<String>) -> ApiResult<Response> {
    command(&state, CoreCommand::CloseFlow(id)).await
}
async fn metrics(State(state): State<AppState>) -> ApiResult<Response> {
    let s = state.status.borrow();
    let mut out = format!(
        "zelu_up 1\nzelu_channels {}\nzelu_default_running {}\n",
        s.residential_channels.len(),
        s.default_channel.running as u8
    );
    for c in &s.residential_channels {
        out.push_str(&format!(
            "zelu_channel_running{{id=\"{}\"}} {}\n",
            c.id, c.running as u8
        ));
    }
    Ok(([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], out).into_response())
}

fn env_path(key: &str) -> Option<PathBuf> {
    env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}
fn make_core(
    store: Store,
    binary: &FsPath,
    runtime: &FsPath,
) -> Result<ZeluCore<SubprocessEngine>> {
    ZeluCore::new_with_runtime(
        store,
        SubprocessEngine::new(binary, runtime),
        Topology::MultiProcess,
        runtime,
    )
}
async fn shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        if let Ok(mut term) = signal(SignalKind::terminate()) {
            tokio::select! {_=term.recv()=>{},_=tokio::signal::ctrl_c()=>{}}
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}
pub async fn run_cli(args: Vec<String>) -> Result<()> {
    zelu_core::install_crypto_provider();
    let cmd = args.first().map(String::as_str).unwrap_or("serve");
    ensure!(
        matches!(cmd, "admin" | "passwd" | "serve"),
        "命令应为 serve、admin 或 passwd"
    );
    let dir = env_path("ZELU_STATE_DIR").unwrap_or_else(|| "/var/lib/zelu".into());
    fs::create_dir_all(&dir)?;
    let mut db = Connection::open(dir.join("zelu.sqlite"))?;
    auth::initialize(&mut db, cmd, args.get(1).map(String::as_str))?;
    if cmd != "serve" {
        return Ok(());
    }
    let origin = env::var("ZELU_ORIGIN")
        .ok()
        .filter(|s| !s.is_empty())
        .map(|s| origin(&s).ok_or_else(|| anyhow::anyhow!("ZELU_ORIGIN 无效")))
        .transpose()?;
    let cert = env_path("ZELU_TLS_CERT");
    let secure = origin
        .as_ref()
        .map_or(cert.is_some(), |u| u.scheme() == "https");
    let tls = Tls::load(cert, env_path("ZELU_TLS_KEY"), secure).await?;
    let trusted = env::var("ZELU_TRUSTED_PROXIES")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::parse)
        .collect::<Result<Vec<IpAddr>, _>>()?;
    let runtime = env_path("ZELU_RUNTIME_DIR").unwrap_or_else(|| "/run/zelu".into());
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&runtime)?;
    let binary = env_path("ZELU_MIHOMO_BIN").unwrap_or_else(|| "/usr/local/bin/mihomo".into());
    let version = std::process::Command::new(&binary)
        .arg("-v")
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .and_then(|s| {
            s.split_whitespace()
                .find(|w| w.starts_with('v') && w.contains('.'))
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "未知".into());
    let master = key_for(&dir)?;
    let mut core = make_core(
        Store::encrypted(dir.join("core"), master)?,
        &binary,
        &runtime,
    )?;
    ensure!(
        !core.config().default_channel.take_system_proxy,
        "服务端不支持接管系统代理"
    );
    db.execute_batch("DROP TABLE IF EXISTS snapshots")?;
    let listener = tokio::net::TcpListener::bind(
        env::var("ZELU_LISTEN").unwrap_or_else(|_| "127.0.0.1:8080".into()),
    )
    .await?;
    if let Some(dir) = env_path("ZELU_RULE_BASELINE") {
        core.set_rule_baseline(dir)?;
    }
    let config = core.subscribe_config();
    let status = core.subscribe();
    if db.query_row("SELECT started FROM runtime WHERE id=1", [], |r| {
        r.get::<_, bool>(0)
    })? {
        core.start().await?;
    }
    let core = Arc::new(AsyncMutex::new(core));
    let schedule = ZeluCore::schedule(&core);
    let app = router(AppState {
        db: Arc::new(Mutex::new(db)),
        core: core.clone(),
        status,
        config,
        limits: Default::default(),
        slots: Arc::new(Semaphore::new(3)),
        secure,
        trusted,
        origin,
        version,
    });
    let handle = axum_server::Handle::new();
    let stopping = handle.clone();
    let signals = tokio::spawn(async move {
        shutdown().await;
        stopping.graceful_shutdown(Some(Duration::from_secs(10)))
    });
    let result = async {
        if let Some(tls) = tls {
            tls.serve(listener, app, handle).await
        } else {
            axum_server::from_tcp(listener.into_std()?)?
                .handle(handle)
                .serve(app.into_make_service_with_connect_info::<SocketAddr>())
                .await
        }
    }
    .await;
    signals.abort();
    schedule.abort();
    let _ = schedule.await;
    core.lock().await.stop()?;
    result?;
    Ok(())
}
