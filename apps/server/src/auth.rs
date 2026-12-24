use crate::server::{ApiError, ApiResult, AppState};
use anyhow::{Result, anyhow, ensure};
use argon2::password_hash::{SaltString, rand_core::OsRng};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use axum::{
    Extension, Json,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
const COOKIE: &str = "zelu_session=";
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn token_hash(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}
fn hash_password(password: &str) -> Result<String> {
    Ok(Argon2::default()
        .hash_password(password.as_bytes(), &SaltString::generate(&mut OsRng))
        .map_err(|e| anyhow!(e.to_string()))?
        .to_string())
}
fn verify_password(hash: &str, password: &str) -> bool {
    PasswordHash::new(hash).ok().is_some_and(|h| {
        Argon2::default()
            .verify_password(password.as_bytes(), &h)
            .is_ok()
    })
}

const AUTH_WINDOW: Duration = Duration::from_secs(300);
const USER_FREE_ATTEMPTS: u32 = 5;
const IP_FREE_ATTEMPTS: u32 = 20;
const AUTH_BASE_LOCK: Duration = Duration::from_secs(60);
const AUTH_MAX_LOCK: Duration = Duration::from_secs(900);
const AUTH_MAX_ENTRIES: usize = 4096;

struct FailRecord {
    failures: u32,
    window_start: Instant,
    locked_until: Option<Instant>,
}

impl FailRecord {
    fn is_locked(&self, now: Instant) -> bool {
        self.locked_until.is_some_and(|until| until > now)
    }

    fn is_live(&self, now: Instant) -> bool {
        self.is_locked(now) || now.duration_since(self.window_start) <= AUTH_WINDOW
    }

    fn bump(&mut self, now: Instant, free_attempts: u32) {
        if !self.is_locked(now) && now.duration_since(self.window_start) > AUTH_WINDOW {
            self.failures = 0;
            self.window_start = now;
        }
        self.failures = self.failures.saturating_add(1);
        if self.failures >= free_attempts {
            let shift = (self.failures - free_attempts).min(4);
            let lock = AUTH_BASE_LOCK
                .saturating_mul(1u32 << shift)
                .min(AUTH_MAX_LOCK);
            self.locked_until = Some(now + lock);
        }
    }
}

#[derive(Default)]
pub(crate) struct AuthLimiter {
    by_user: HashMap<String, FailRecord>,
    by_ip: HashMap<IpAddr, FailRecord>,
}

impl AuthLimiter {
    fn check(&self, ip: Option<IpAddr>, user: &str) -> ApiResult<()> {
        let now = Instant::now();
        if self.by_user.get(user).is_some_and(|r| r.is_locked(now))
            || ip.is_some_and(|addr| self.by_ip.get(&addr).is_some_and(|r| r.is_locked(now)))
        {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "尝试过于频繁，请稍后重试",
            ));
        }
        Ok(())
    }

    fn record_failure(&mut self, ip: Option<IpAddr>, user: &str) {
        let now = Instant::now();
        Self::bump_map(&mut self.by_user, user.to_owned(), now, USER_FREE_ATTEMPTS);
        if let Some(addr) = ip {
            Self::bump_map(&mut self.by_ip, addr, now, IP_FREE_ATTEMPTS);
        }
    }

    fn record_success(&mut self, _ip: Option<IpAddr>, user: &str) {
        self.by_user.remove(user);
    }

    fn bump_map<K: Eq + std::hash::Hash + Clone>(
        map: &mut HashMap<K, FailRecord>,
        key: K,
        now: Instant,
        free_attempts: u32,
    ) {
        if map.len() >= AUTH_MAX_ENTRIES && !map.contains_key(&key) {
            map.retain(|_, r| r.is_live(now));
            if map.len() >= AUTH_MAX_ENTRIES {
                let mut by_age: Vec<(Instant, K)> = map
                    .iter()
                    .map(|(k, r)| (r.window_start, k.clone()))
                    .collect();
                by_age.sort_unstable_by_key(|(ts, _)| *ts);
                let drop_count = by_age.len() / 2;
                for (_, old_key) in by_age.into_iter().take(drop_count.max(1)) {
                    map.remove(&old_key);
                }
            }
        }
        map.entry(key)
            .and_modify(|r| r.bump(now, free_attempts))
            .or_insert_with(|| {
                let mut r = FailRecord {
                    failures: 0,
                    window_start: now,
                    locked_until: None,
                };
                r.bump(now, free_attempts);
                r
            });
    }
}
fn audit(db: &Connection, event: &str) -> Result<()> {
    db.execute(
        "INSERT INTO audit(at,event) VALUES (?,?)",
        params![now(), event],
    )?;
    Ok(())
}

fn password_env() -> Result<String> {
    if let Ok(p) = std::env::var("ZELU_ADMIN_PASSWORD_FILE") {
        Ok(std::fs::read_to_string(p)?.trim_end().into())
    } else {
        Ok(std::env::var("ZELU_ADMIN_PASSWORD").unwrap_or_default())
    }
}

pub fn initialize(db: &mut Connection, cmd: &str, name: Option<&str>) -> Result<()> {
    db.execute_batch("CREATE TABLE IF NOT EXISTS admin(username TEXT PRIMARY KEY,password_hash TEXT NOT NULL);
 CREATE UNIQUE INDEX IF NOT EXISTS single_admin ON admin((1));
 CREATE TABLE IF NOT EXISTS sessions(token_hash TEXT PRIMARY KEY,username TEXT NOT NULL,created INTEGER NOT NULL,expires INTEGER NOT NULL);
 CREATE TABLE IF NOT EXISTS audit(id INTEGER PRIMARY KEY,at INTEGER NOT NULL,event TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS runtime(id INTEGER PRIMARY KEY CHECK(id=1),started INTEGER NOT NULL);
 INSERT OR IGNORE INTO runtime VALUES(1,0);")?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let existing: Option<String> = tx
        .query_row("SELECT username FROM admin", [], |r| r.get(0))
        .optional()?;
    if cmd == "serve" && existing.is_some() {
        return Ok(());
    }
    let user = name
        .map(str::to_owned)
        .or_else(|| existing.clone())
        .or_else(|| std::env::var("ZELU_ADMIN_USER").ok())
        .unwrap_or_else(|| "admin".into());
    ensure!(
        !user.trim().is_empty() && user.len() <= 128,
        "管理员名称无效"
    );
    ensure!(
        existing.as_ref().is_none_or(|n| n == &user),
        "已有其他超级管理员"
    );
    ensure!(cmd != "passwd" || existing.is_some(), "请先创建管理员");
    let password = password_env()?;
    ensure!(
        password.chars().count() >= 12 && password.len() <= 1024,
        "请设置至少 12 位的 ZELU_ADMIN_PASSWORD 或 ZELU_ADMIN_PASSWORD_FILE"
    );
    let hash = hash_password(&password)?;
    if existing.is_some() {
        tx.execute("UPDATE admin SET password_hash=?", [hash])?;
        tx.execute("DELETE FROM sessions", [])?;
        audit(&tx, "password_changed")?;
    } else {
        tx.execute("INSERT INTO admin VALUES(?,?)", params![user, hash])?;
        audit(&tx, "admin_initialized")?;
    }
    tx.commit()?;
    Ok(())
}

#[derive(Clone)]
pub struct Session {
    user: String,
    token: String,
}
pub fn session(state: &AppState, h: &HeaderMap) -> ApiResult<Session> {
    let token = h
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .and_then(|c| c.split(';').find_map(|x| x.trim().strip_prefix(COOKIE)))
        .map(token_hash)
        .ok_or(UNAUTHORIZED)?;
    let user = state
        .db()?
        .query_row(
            "SELECT username FROM sessions WHERE token_hash=? AND expires>?",
            params![token, now()],
            |r| r.get(0),
        )
        .optional()?
        .ok_or(UNAUTHORIZED)?;
    Ok(Session { user, token })
}
const UNAUTHORIZED: ApiError = ApiError(StatusCode::UNAUTHORIZED, "请先登录");
const INVALID: ApiError = ApiError(StatusCode::UNAUTHORIZED, "账号或密码错误");

fn peer(state: &AppState, addr: SocketAddr, h: &HeaderMap) -> IpAddr {
    let mut ip = addr.ip().to_canonical();
    if state.trusted.contains(&ip) {
        for entry in h.get_all("x-forwarded-for").iter().rev() {
            let Ok(line) = entry.to_str() else { return ip };
            for s in line.rsplit(',') {
                if !state.trusted.contains(&ip) {
                    return ip;
                }
                let Ok(next) = s.trim().parse::<IpAddr>() else {
                    return ip;
                };
                ip = next.to_canonical();
            }
        }
    }
    ip
}

async fn verify(
    state: &AppState,
    ip: IpAddr,
    user: &str,
    password: String,
    new: Option<String>,
) -> ApiResult<(String, Option<String>)> {
    if user.len() > 128 || password.len() > 1024 {
        return Err(INVALID);
    }
    let slot = state
        .slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| ApiError(StatusCode::TOO_MANY_REQUESTS, "请稍后重试"))?;
    state
        .limits
        .lock()
        .map_err(|_| ApiError::INTERNAL)?
        .check(Some(ip), user)?;
    let (name, hash): (String, String) =
        state
            .db()?
            .query_row("SELECT username,password_hash FROM admin", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
    let matches = name == user;
    let (valid, hash, next) = tokio::task::spawn_blocking(move || -> Result<_> {
        let _slot = slot;
        let valid = verify_password(&hash, &password) && matches;
        let next = if valid {
            new.as_deref().map(hash_password).transpose()?
        } else {
            None
        };
        Ok((valid, hash, next))
    })
    .await
    .map_err(|_| ApiError::INTERNAL)?
    .map_err(|_| ApiError::INTERNAL)?;
    let mut limits = state.limits.lock().map_err(|_| ApiError::INTERNAL)?;
    if !valid {
        limits.record_failure(Some(ip), user);
        return Err(INVALID);
    }
    limits.record_success(Some(ip), user);
    Ok((hash, next))
}
fn cookie(state: &AppState, token: &str) -> String {
    format!(
        "{COOKIE}{token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}{}",
        if token.is_empty() { 0 } else { 86400 },
        if state.secure { "; Secure" } else { "" }
    )
}
#[derive(Deserialize)]
pub struct Login {
    username: String,
    password: String,
}
pub async fn login(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    h: HeaderMap,
    Json(input): Json<Login>,
) -> ApiResult<Response> {
    let (hash, _) = verify(
        &state,
        peer(&state, addr, &h),
        &input.username,
        input.password,
        None,
    )
    .await?;
    let token = hex::encode(rand::random::<[u8; 32]>());
    let db = state.db()?;
    db.execute("DELETE FROM sessions WHERE expires<=?", [now()])?;
    // Reject credentials that changed while Argon2 ran outside the database lock.
    let created = now();
    let issued = db.execute(
        "INSERT INTO sessions SELECT ?,username,?,? FROM admin
         WHERE username=? AND password_hash=?",
        params![
            token_hash(&token),
            created,
            created + 86400,
            input.username,
            hash
        ],
    )?;
    if issued != 1 {
        return Err(INVALID);
    }
    Ok((
        [(header::SET_COOKIE, cookie(&state, &token))],
        Json(serde_json::json!({"username":input.username})),
    )
        .into_response())
}
pub async fn me(Extension(s): Extension<Session>) -> impl IntoResponse {
    Json(serde_json::json!({"username":s.user}))
}
pub async fn logout(
    State(state): State<AppState>,
    Extension(s): Extension<Session>,
) -> ApiResult<Response> {
    state
        .db()?
        .execute("DELETE FROM sessions WHERE token_hash=?", [s.token])?;
    Ok((
        StatusCode::NO_CONTENT,
        [(header::SET_COOKIE, cookie(&state, ""))],
    )
        .into_response())
}
#[derive(Deserialize)]
pub struct Password {
    current: String,
    password: String,
}
pub async fn password(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Extension(s): Extension<Session>,
    h: HeaderMap,
    Json(input): Json<Password>,
) -> ApiResult<StatusCode> {
    if input.password.chars().count() < 12 || input.password.len() > 1024 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "新密码至少 12 位，最多 1024 字节",
        ));
    }
    let (old, next) = verify(
        &state,
        peer(&state, addr, &h),
        &s.user,
        input.current,
        Some(input.password),
    )
    .await?;
    let mut db = state.db()?;
    let tx = db.transaction()?;
    let changed = tx.execute(
        "UPDATE admin SET password_hash=? WHERE password_hash=?
         AND EXISTS(SELECT 1 FROM sessions WHERE token_hash=? AND expires>?)",
        params![next, old, s.token, now()],
    )?;
    if changed != 1 {
        return Err(UNAUTHORIZED);
    }
    tx.execute("DELETE FROM sessions WHERE token_hash<>?", [s.token])?;
    audit(&tx, "password_changed").map_err(|_| ApiError::INTERNAL)?;
    tx.commit()?;
    Ok(StatusCode::NO_CONTENT)
}
