use crate::kit::updater::{self, AssetKind};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Mutex, watch};

pub const UPDATE_STATE_EVENT: &str = "kit-update-state";

#[derive(Clone, Debug)]
pub struct UpdateConfig {
    pub repo: &'static str,
    pub bundle_name: &'static str,
    pub bundle_id: Option<&'static str>,
    pub expected_team_id: Option<&'static str>,
    pub user_agent: &'static str,
}

#[derive(Clone, Debug, Default)]
pub struct EndpointConfig {
    pub manifest_url: Option<String>,
    pub api_url: Option<String>,
    pub html_url: Option<String>,
    pub allow_custom_origin: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorStage {
    Check,
    Download,
    Install,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum UpdateState {
    Idle,
    Checking,
    UpToDate {
        current: String,
        checked_at: u64,
    },
    Available {
        version: String,
        current: String,
        notes: String,
        pub_date: Option<String>,
        asset_name: String,
        total: Option<u64>,
        sha256: String,
        release_url: String,
    },
    Downloading {
        version: String,
        downloaded: u64,
        total: Option<u64>,
        speed_bps: u64,
    },
    Paused {
        version: String,
        downloaded: u64,
        total: Option<u64>,
        asset_name: String,
    },
    Ready {
        version: String,
        size: u64,
        notes: String,
        pub_date: Option<String>,
        asset_name: String,
        release_url: String,
    },
    Installing {
        version: String,
    },
    RestartRequired {
        version: String,
    },
    Error {
        stage: ErrorStage,
        message: String,
        version: Option<String>,
        downloaded: Option<u64>,
        total: Option<u64>,
        asset_name: Option<String>,
    },
}

#[derive(Clone, Debug)]
pub struct UpdateCandidate {
    pub version: String,
    pub current: String,
    pub notes: String,
    pub pub_date: Option<String>,
    pub asset_name: String,
    pub download_url: String,
    pub sha256: String,
    pub total: Option<u64>,
    pub release_url: String,
    pub kind: AssetKind,
}

#[derive(Clone, Debug)]
struct CachedArtifact {
    candidate: UpdateCandidate,
    path: PathBuf,
    #[allow(dead_code)]
    size: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StopMode {
    Pause,
    Cancel,
}

#[derive(Debug, Serialize, Deserialize)]
struct PartMeta {
    version: String,
    sha256: String,
    etag: Option<String>,
    total: Option<u64>,
}

struct Inner {
    state: UpdateState,
    state_rev: u64,
    candidate: Option<UpdateCandidate>,
    cached: Option<CachedArtifact>,
    cancel_tx: Option<watch::Sender<bool>>,
    stop_mode: Option<StopMode>,
    download_gen: u64,
}

#[derive(Clone)]
pub struct ManagerState {
    config: UpdateConfig,
    inner: Arc<Mutex<Inner>>,
    op_lock: Arc<Mutex<()>>,
}

pub type StateSink = Arc<dyn Fn(&UpdateState) + Send + Sync>;

impl ManagerState {
    pub fn new(config: UpdateConfig) -> Self {
        Self {
            config,
            inner: Arc::new(Mutex::new(Inner {
                state: UpdateState::Idle,
                state_rev: 0,
                candidate: None,
                cached: None,
                cancel_tx: None,
                stop_mode: None,
                download_gen: 0,
            })),
            op_lock: Arc::new(Mutex::new(())),
        }
    }

    pub async fn snapshot(&self) -> UpdateState {
        self.inner.lock().await.state.clone()
    }
}

pub fn updates_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_local_data_dir()
        .or_else(|_| app.path().app_cache_dir())
        .map_err(|e| e.to_string())?
        .join("updates");
    Ok(dir)
}

pub fn cleanup_updates_dir(dir: &Path, current_version: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let current_ver = updater::parse_semver_triplet(current_version);
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if path.is_dir()
            && (name_str.starts_with("stage-")
                || name_str.starts_with("staging-")
                || name_str.starts_with(".bak"))
        {
            let _ = std::fs::remove_dir_all(&path);
            continue;
        }
        if name_str.ends_with(".tmp") {
            let _ = std::fs::remove_file(&path);
            continue;
        }
        let Some(curr) = current_ver else {
            continue;
        };
        let Some(found) = extract_version_from_filename(&name_str) else {
            continue;
        };
        if found <= curr {
            let _ = std::fs::remove_file(&path);
        }
    }
}

pub fn tauri_state_sink(app: &AppHandle) -> StateSink {
    let app = app.clone();
    Arc::new(move |state: &UpdateState| {
        let _ = app.emit(UPDATE_STATE_EVENT, state);
    })
}

pub async fn check_for_updates(app: &AppHandle, mgr: &ManagerState, silent: bool) -> UpdateState {
    let current = app.package_info().version.to_string();
    let dir = updates_dir(app).ok();
    check_for_updates_with_sink(
        mgr,
        &EndpointConfig::default(),
        &current,
        dir.as_deref(),
        silent,
        tauri_state_sink(app),
    )
    .await
}

fn is_protected_or_active_update_state(state: &UpdateState) -> bool {
    matches!(
        state,
        UpdateState::Downloading { .. }
            | UpdateState::Paused { .. }
            | UpdateState::Ready { .. }
            | UpdateState::Installing { .. }
            | UpdateState::RestartRequired { .. }
    )
}

pub async fn check_for_updates_with_sink(
    mgr: &ManagerState,
    endpoints: &EndpointConfig,
    current_version: &str,
    cache_dir: Option<&Path>,
    silent: bool,
    sink: StateSink,
) -> UpdateState {
    let _op = mgr.op_lock.lock().await;
    let expected_rev = {
        let mut guard = mgr.inner.lock().await;
        if matches!(guard.state, UpdateState::Checking) || is_protected_or_active_update_state(&guard.state) {
            return guard.state.clone();
        }
        if !silent {
            guard.state_rev = guard.state_rev.wrapping_add(1);
            guard.state = UpdateState::Checking;
            sink(&guard.state);
        }
        guard.state_rev
    };

    let Some(current) = updater::parse_semver_triplet(current_version) else {
        return set_check_error_with_sink(
            mgr,
            expected_rev,
            silent,
            format!("Invalid current version: {current_version}"),
            &sink,
        )
        .await;
    };

    let client = match build_http_client(&mgr.config) {
        Ok(c) => c,
        Err(msg) => return set_check_error_with_sink(mgr, expected_rev, silent, msg, &sink).await,
    };

    let candidate =
        match resolve_candidate(&client, &mgr.config, endpoints, current_version, current).await {
            Ok(Some(c)) => c,
            Ok(None) => {
                let state = UpdateState::UpToDate {
                    current: current_version.to_owned(),
                    checked_at: now_unix_secs(),
                };
                let mut guard = mgr.inner.lock().await;
                if guard.state_rev != expected_rev || is_protected_or_active_update_state(&guard.state) {
                    return guard.state.clone();
                }
                guard.candidate = None;
                guard.cached = None;
                guard.state_rev = guard.state_rev.wrapping_add(1);
                guard.state = state.clone();
                sink(&state);
                return state;
            }
            Err(msg) => return set_check_error_with_sink(mgr, expected_rev, silent, msg, &sink).await,
        };

    if let Some(dir) = cache_dir {
        let cached_path = dir.join(&candidate.asset_name);
        if let Some(actual_size) = file_sha256(&cached_path)
            .await
            .ok()
            .and_then(|(actual_hash, size)| (actual_hash == candidate.sha256).then_some(size))
        {
            let ready = ready_state(&candidate, actual_size);
            let mut guard = mgr.inner.lock().await;
            if guard.state_rev != expected_rev || is_protected_or_active_update_state(&guard.state) {
                return guard.state.clone();
            }
            guard.candidate = Some(candidate.clone());
            guard.cached = Some(CachedArtifact {
                candidate,
                path: cached_path,
                size: actual_size,
            });
            guard.state_rev = guard.state_rev.wrapping_add(1);
            guard.state = ready.clone();
            sink(&ready);
            return ready;
        }
    }

    let avail = available_state(&candidate);
    let mut guard = mgr.inner.lock().await;
    if guard.state_rev != expected_rev || is_protected_or_active_update_state(&guard.state) {
        return guard.state.clone();
    }
    guard.candidate = Some(candidate);
    guard.cached = None;
    guard.state_rev = guard.state_rev.wrapping_add(1);
    guard.state = avail.clone();
    sink(&avail);
    avail
}

pub async fn start_download(app: &AppHandle, mgr: &ManagerState) -> Result<UpdateState, String> {
    let dir = updates_dir(app)?;
    start_download_with_sink(mgr, &EndpointConfig::default(), dir, tauri_state_sink(app)).await
}

pub async fn start_download_with_sink(
    mgr: &ManagerState,
    endpoints: &EndpointConfig,
    dir: PathBuf,
    sink: StateSink,
) -> Result<UpdateState, String> {
    let (candidate, mut cancel_rx, initial_downloaded, download_gen) = {
        let mut guard = mgr.inner.lock().await;
        match &guard.state {
            UpdateState::Downloading { .. }
            | UpdateState::Ready { .. }
            | UpdateState::Installing { .. }
            | UpdateState::Checking => return Ok(guard.state.clone()),
            _ => {}
        }
        let candidate = guard
            .candidate
            .clone()
            .ok_or_else(|| "No update candidate available; check for updates first".to_owned())?;

        let (final_path, part_path, meta_path) = part_paths(&dir, &candidate.asset_name);
        if let Some(size) = file_sha256(&final_path)
            .await
            .ok()
            .and_then(|(hash, size)| (hash == candidate.sha256).then_some(size))
        {
            let ready = ready_state(&candidate, size);
            guard.cached = Some(CachedArtifact {
                candidate,
                path: final_path,
                size,
            });
            guard.state_rev = guard.state_rev.wrapping_add(1);
            guard.state = ready.clone();
            sink(&ready);
            return Ok(ready);
        }

        tokio::fs::create_dir_all(&dir)
            .await
            .map_err(|e| format!("Failed to create updates directory: {e}"))?;

        let existing_len = tokio::fs::metadata(&part_path)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        let valid_meta = read_part_meta(&meta_path)
            .await
            .is_some_and(|m| m.sha256 == candidate.sha256);
        let initial_downloaded = if valid_meta { existing_len } else { 0 };
        if !valid_meta {
            let _ = tokio::fs::remove_file(&part_path).await;
            let _ = tokio::fs::remove_file(&meta_path).await;
        }

        let (tx, rx) = watch::channel(false);
        guard.download_gen = guard.download_gen.wrapping_add(1);
        let dl_gen = guard.download_gen;
        guard.cancel_tx = Some(tx);
        guard.stop_mode = None;
        guard.state_rev = guard.state_rev.wrapping_add(1);
        guard.state = UpdateState::Downloading {
            version: candidate.version.clone(),
            downloaded: initial_downloaded,
            total: candidate.total,
            speed_bps: 0,
        };
        sink(&guard.state);
        (candidate, rx, initial_downloaded, dl_gen)
    };

    let mgr_clone = mgr.clone();
    let allow_custom = endpoints.allow_custom_origin;
    let initial_state = mgr.snapshot().await;
    tokio::spawn(async move {
        let ctx = DownloadCtx {
            mgr: mgr_clone,
            candidate,
            dir,
            allow_custom_origin: allow_custom,
            download_gen,
            sink,
        };
        run_download_task(ctx, &mut cancel_rx, initial_downloaded).await;
    });

    Ok(initial_state)
}

pub async fn pause_download(app: &AppHandle, mgr: &ManagerState) -> UpdateState {
    pause_download_with_sink(mgr, tauri_state_sink(app)).await
}

pub async fn pause_download_with_sink(mgr: &ManagerState, _sink: StateSink) -> UpdateState {
    let mut guard = mgr.inner.lock().await;
    if matches!(guard.state, UpdateState::Downloading { .. }) {
        guard.stop_mode = Some(StopMode::Pause);
        if let Some(tx) = &guard.cancel_tx {
            let _ = tx.send(true);
        }
    }
    guard.state.clone()
}

pub async fn cancel_download(app: &AppHandle, mgr: &ManagerState) -> UpdateState {
    let dir = updates_dir(app).ok();
    cancel_download_with_sink(mgr, dir.as_deref(), tauri_state_sink(app)).await
}

pub async fn cancel_download_with_sink(
    mgr: &ManagerState,
    dir: Option<&Path>,
    sink: StateSink,
) -> UpdateState {
    let mut guard = mgr.inner.lock().await;
    if matches!(guard.state, UpdateState::Downloading { .. }) {
        guard.stop_mode = Some(StopMode::Cancel);
        if let Some(tx) = &guard.cancel_tx {
            let _ = tx.send(true);
        }
        return guard.state.clone();
    }
    if matches!(
        guard.state,
        UpdateState::Paused { .. }
            | UpdateState::Error {
                stage: ErrorStage::Download,
                ..
            }
    ) {
        if let (Some(d), Some(cand)) = (dir, &guard.candidate) {
            let (_, part_path, meta_path) = part_paths(d, &cand.asset_name);
            let _ = tokio::fs::remove_file(&part_path).await;
            let _ = tokio::fs::remove_file(&meta_path).await;
        }
        if let Some(cand) = &guard.candidate {
            let next = available_state(cand);
            guard.state_rev = guard.state_rev.wrapping_add(1);
            guard.state = next.clone();
            sink(&next);
            return next;
        }
    }
    guard.state.clone()
}

pub async fn install_update(app: &AppHandle, mgr: &ManagerState) -> Result<UpdateState, String> {
    let _op = mgr.op_lock.lock().await;
    let cached = {
        let mut guard = mgr.inner.lock().await;
        match &guard.state {
            UpdateState::Installing { .. } => return Ok(guard.state.clone()),
            UpdateState::Ready { .. }
            | UpdateState::Error {
                stage: ErrorStage::Install,
                ..
            } => {}
            _ => return Err("No downloaded update is ready to install".to_owned()),
        }
        let cached = guard
            .cached
            .clone()
            .ok_or_else(|| "Missing cached installer path".to_owned())?;
        guard.state_rev = guard.state_rev.wrapping_add(1);
        guard.state = UpdateState::Installing {
            version: cached.candidate.version.clone(),
        };
        let _ = app.emit(UPDATE_STATE_EVENT, &guard.state);
        cached
    };

    let archive_path = cached.path.clone();
    let expected_sha = cached.candidate.sha256.clone();
    let (actual_sha, _) = match file_sha256(&archive_path).await {
        Ok(v) => v,
        Err(e) => {
            invalidate_corrupt_cache(mgr, &archive_path).await;
            return Err(set_download_recovery_error(app, mgr, &cached.candidate, e).await);
        }
    };
    if actual_sha != expected_sha {
        invalidate_corrupt_cache(mgr, &archive_path).await;
        return Err(set_download_recovery_error(
            app,
            mgr,
            &cached.candidate,
            "Cached update failed SHA-256 verification".to_owned(),
        )
        .await);
    }

    let config = mgr.config.clone();
    let cand_clone = cached.candidate.clone();
    let install_res = tokio::task::spawn_blocking(move || {
        perform_platform_install(&config, &cand_clone, &archive_path)
    })
    .await
    .map_err(|e| e.to_string())
    .and_then(|r| r);

    match install_res {
        Ok(relaunch) => {
            if let Err(err) = relaunch() {
                return Err(set_install_error(app, mgr, &cached.candidate, err).await);
            }
            let state = UpdateState::RestartRequired {
                version: cached.candidate.version.clone(),
            };
            {
                let mut guard = mgr.inner.lock().await;
                guard.state_rev = guard.state_rev.wrapping_add(1);
                guard.state = state.clone();
            }
            let _ = app.emit(UPDATE_STATE_EVENT, &state);
            app.exit(0);
            Ok(state)
        }
        Err(err) => Err(set_install_error(app, mgr, &cached.candidate, err).await),
    }
}

async fn invalidate_corrupt_cache(mgr: &ManagerState, archive_path: &Path) {
    let _ = tokio::fs::remove_file(archive_path).await;
    let mut guard = mgr.inner.lock().await;
    guard.cached = None;
}

async fn set_download_recovery_error(
    app: &AppHandle,
    mgr: &ManagerState,
    cand: &UpdateCandidate,
    message: String,
) -> String {
    let err = UpdateState::Error {
        stage: ErrorStage::Download,
        message: message.clone(),
        version: Some(cand.version.clone()),
        downloaded: Some(0),
        total: cand.total,
        asset_name: Some(cand.asset_name.clone()),
    };
    let mut guard = mgr.inner.lock().await;
    guard.state_rev = guard.state_rev.wrapping_add(1);
    guard.state = err.clone();
    let _ = app.emit(UPDATE_STATE_EVENT, &err);
    message
}

async fn set_install_error(
    app: &AppHandle,
    mgr: &ManagerState,
    cand: &UpdateCandidate,
    message: String,
) -> String {
    let err = UpdateState::Error {
        stage: ErrorStage::Install,
        message: message.clone(),
        version: Some(cand.version.clone()),
        downloaded: None,
        total: None,
        asset_name: Some(cand.asset_name.clone()),
    };
    let mut guard = mgr.inner.lock().await;
    guard.state_rev = guard.state_rev.wrapping_add(1);
    guard.state = err.clone();
    let _ = app.emit(UPDATE_STATE_EVENT, &err);
    message
}

async fn set_check_error_with_sink(
    mgr: &ManagerState,
    expected_rev: u64,
    silent: bool,
    message: String,
    sink: &StateSink,
) -> UpdateState {
    let mut guard = mgr.inner.lock().await;
    if guard.state_rev != expected_rev || is_protected_or_active_update_state(&guard.state) {
        return guard.state.clone();
    }
    if silent {
        if matches!(guard.state, UpdateState::Checking) {
            guard.state_rev = guard.state_rev.wrapping_add(1);
            guard.state = UpdateState::Idle;
        }
        return guard.state.clone();
    }
    let state = UpdateState::Error {
        stage: ErrorStage::Check,
        message,
        version: None,
        downloaded: None,
        total: None,
        asset_name: None,
    };
    guard.state_rev = guard.state_rev.wrapping_add(1);
    guard.state = state.clone();
    sink(&state);
    state
}

struct DownloadCtx {
    mgr: ManagerState,
    candidate: UpdateCandidate,
    dir: PathBuf,
    allow_custom_origin: bool,
    download_gen: u64,
    sink: StateSink,
}

async fn run_download_task(
    ctx: DownloadCtx,
    cancel_rx: &mut watch::Receiver<bool>,
    initial_downloaded: u64,
) {
    let DownloadCtx {
        mgr,
        candidate,
        dir,
        allow_custom_origin,
        download_gen,
        sink,
    } = ctx;
    let client = match build_http_client(&mgr.config) {
        Ok(c) => c,
        Err(msg) => {
            finish_download_error(
                &mgr,
                download_gen,
                msg,
                &candidate,
                initial_downloaded,
                candidate.total,
                &sink,
            )
            .await;
            return;
        }
    };

    let (final_path, part_path, meta_path) = part_paths(&dir, &candidate.asset_name);
    let existing_meta = read_part_meta(&meta_path).await;
    let mut downloaded = if existing_meta
        .as_ref()
        .is_some_and(|m| m.sha256 == candidate.sha256)
    {
        initial_downloaded
    } else {
        0
    };

    let allowed_origins = allowed_origins_for(&candidate.download_url, allow_custom_origin);
    let mut resp = match send_download_request(
        &client,
        &candidate.download_url,
        downloaded,
        existing_meta.as_ref().and_then(|m| m.etag.as_deref()),
        allow_custom_origin,
        &allowed_origins,
    )
    .await
    {
        Ok(r) => r,
        Err(msg) => {
            finish_download_error(
                &mgr,
                download_gen,
                msg,
                &candidate,
                downloaded,
                candidate.total,
                &sink,
            )
            .await;
            return;
        }
    };

    if resp.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE && downloaded > 0 {
        if let Some(size) = file_sha256(&part_path)
            .await
            .ok()
            .and_then(|(h, size)| (h == candidate.sha256 && size > 0).then_some(size))
        {
            let _ = tokio::fs::rename(&part_path, &final_path).await;
            let _ = tokio::fs::remove_file(&meta_path).await;
            finish_download_ready(&mgr, download_gen, candidate, final_path, size, &sink).await;
            return;
        }
        let _ = tokio::fs::remove_file(&part_path).await;
        let _ = tokio::fs::remove_file(&meta_path).await;
        downloaded = 0;
        resp = match send_download_request(
            &client,
            &candidate.download_url,
            0,
            None,
            allow_custom_origin,
            &allowed_origins,
        )
        .await
        {
            Ok(r) => r,
            Err(msg) => {
                finish_download_error(
                    &mgr,
                    download_gen,
                    msg,
                    &candidate,
                    0,
                    candidate.total,
                    &sink,
                )
                .await;
                return;
            }
        };
    }

    if !resp.status().is_success() {
        let code = resp.status().as_u16();
        finish_download_error(
            &mgr,
            download_gen,
            format!("Download request failed with HTTP {code}"),
            &candidate,
            downloaded,
            candidate.total,
            &sink,
        )
        .await;
        return;
    }

    let is_partial = resp.status() == reqwest::StatusCode::PARTIAL_CONTENT && downloaded > 0;
    let total = if is_partial {
        parse_content_range_total(resp.headers().get(reqwest::header::CONTENT_RANGE))
            .or_else(|| resp.content_length().map(|len| downloaded + len))
            .or(candidate.total)
    } else {
        downloaded = 0;
        resp.content_length().or(candidate.total)
    };
    let etag = resp
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    let meta = PartMeta {
        version: candidate.version.clone(),
        sha256: candidate.sha256.clone(),
        etag,
        total,
    };
    let _ = write_part_meta(&meta_path, &meta).await;

    let mut file = match tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .append(is_partial)
        .truncate(!is_partial)
        .open(&part_path)
        .await
    {
        Ok(f) => f,
        Err(e) => {
            finish_download_error(
                &mgr,
                download_gen,
                format!("Failed to open update part file: {e}"),
                &candidate,
                downloaded,
                total,
                &sink,
            )
            .await;
            return;
        }
    };

    let started = Instant::now();
    let initial_bytes = downloaded;
    let mut last_emit = Instant::now();

    loop {
        if *cancel_rx.borrow() {
            let _ = file.flush().await;
            drop(file);
            finish_download_stopped(&StoppedCtx {
                mgr: &mgr,
                download_gen,
                cand: &candidate,
                part_path: &part_path,
                meta_path: &meta_path,
                downloaded,
                total,
                sink: &sink,
            })
            .await;
            return;
        }
        let next_chunk = tokio::select! {
            biased;
            _ = cancel_rx.changed() => {
                let _ = file.flush().await;
                drop(file);
                finish_download_stopped(&StoppedCtx {
                    mgr: &mgr,
                    download_gen,
                    cand: &candidate,
                    part_path: &part_path,
                    meta_path: &meta_path,
                    downloaded,
                    total,
                    sink: &sink,
                })
                .await;
                return;
            }
            c = resp.chunk() => c,
        };
        match next_chunk {
            Ok(Some(bytes)) => {
                if let Err(e) = file.write_all(&bytes).await {
                    finish_download_error(
                        &mgr,
                        download_gen,
                        format!("Failed writing update file: {e}"),
                        &candidate,
                        downloaded,
                        total,
                        &sink,
                    )
                    .await;
                    return;
                }
                downloaded = downloaded.saturating_add(bytes.len() as u64);
                if last_emit.elapsed() >= Duration::from_millis(140) {
                    last_emit = Instant::now();
                    let elapsed = started.elapsed().as_secs_f64().max(0.05);
                    let speed_bps = ((downloaded - initial_bytes) as f64 / elapsed) as u64;
                    let mut guard = mgr.inner.lock().await;
                    if guard.download_gen == download_gen
                        && matches!(guard.state, UpdateState::Downloading { .. })
                    {
                        guard.state = UpdateState::Downloading {
                            version: candidate.version.clone(),
                            downloaded,
                            total,
                            speed_bps,
                        };
                        sink(&guard.state);
                    }
                }
            }
            Ok(None) => break,
            Err(e) => {
                let _ = file.flush().await;
                finish_download_error(
                    &mgr,
                    download_gen,
                    format!("Download interrupted: {e}"),
                    &candidate,
                    downloaded,
                    total,
                    &sink,
                )
                .await;
                return;
            }
        }
    }

    if let Err(e) = file.flush().await {
        finish_download_error(
            &mgr,
            download_gen,
            format!("Failed flushing update file: {e}"),
            &candidate,
            downloaded,
            total,
            &sink,
        )
        .await;
        return;
    }
    drop(file);

    match file_sha256(&part_path).await {
        Ok((hash, size)) if hash == candidate.sha256 => {
            if let Err(e) = tokio::fs::rename(&part_path, &final_path).await {
                finish_download_error(
                    &mgr,
                    download_gen,
                    format!("Failed finalizing update archive: {e}"),
                    &candidate,
                    downloaded,
                    total,
                    &sink,
                )
                .await;
                return;
            }
            let _ = tokio::fs::remove_file(&meta_path).await;
            finish_download_ready(&mgr, download_gen, candidate, final_path, size, &sink).await;
        }
        Ok(_) => {
            let _ = tokio::fs::remove_file(&part_path).await;
            let _ = tokio::fs::remove_file(&meta_path).await;
            finish_download_error(
                &mgr,
                download_gen,
                "Downloaded update failed SHA-256 checksum verification".to_owned(),
                &candidate,
                0,
                total,
                &sink,
            )
            .await;
        }
        Err(e) => {
            finish_download_error(&mgr, download_gen, e, &candidate, downloaded, total, &sink)
                .await;
        }
    }
}

struct StoppedCtx<'a> {
    mgr: &'a ManagerState,
    download_gen: u64,
    cand: &'a UpdateCandidate,
    part_path: &'a Path,
    meta_path: &'a Path,
    downloaded: u64,
    total: Option<u64>,
    sink: &'a StateSink,
}

async fn finish_download_stopped(ctx: &StoppedCtx<'_>) {
    let StoppedCtx {
        mgr,
        download_gen,
        cand,
        part_path,
        meta_path,
        downloaded,
        total,
        sink,
    } = *ctx;
    let mode = {
        let mut guard = mgr.inner.lock().await;
        if guard.download_gen != download_gen {
            return;
        }
        guard.cancel_tx = None;
        guard.stop_mode.take().unwrap_or(StopMode::Cancel)
    };
    if mode == StopMode::Cancel {
        let _ = tokio::fs::remove_file(part_path).await;
        let _ = tokio::fs::remove_file(meta_path).await;
        let next = available_state(cand);
        let mut guard = mgr.inner.lock().await;
        guard.state_rev = guard.state_rev.wrapping_add(1);
        guard.state = next.clone();
        sink(&next);
    } else {
        let next = UpdateState::Paused {
            version: cand.version.clone(),
            downloaded,
            total,
            asset_name: cand.asset_name.clone(),
        };
        let mut guard = mgr.inner.lock().await;
        guard.state_rev = guard.state_rev.wrapping_add(1);
        guard.state = next.clone();
        sink(&next);
    }
}

async fn finish_download_error(
    mgr: &ManagerState,
    download_gen: u64,
    message: String,
    cand: &UpdateCandidate,
    downloaded: u64,
    total: Option<u64>,
    sink: &StateSink,
) {
    let mut guard = mgr.inner.lock().await;
    if guard.download_gen != download_gen {
        return;
    }
    guard.cancel_tx = None;
    guard.stop_mode = None;
    let err = UpdateState::Error {
        stage: ErrorStage::Download,
        message,
        version: Some(cand.version.clone()),
        downloaded: Some(downloaded),
        total,
        asset_name: Some(cand.asset_name.clone()),
    };
    guard.state_rev = guard.state_rev.wrapping_add(1);
    guard.state = err.clone();
    sink(&err);
}

async fn finish_download_ready(
    mgr: &ManagerState,
    download_gen: u64,
    cand: UpdateCandidate,
    path: PathBuf,
    size: u64,
    sink: &StateSink,
) {
    let ready = ready_state(&cand, size);
    let mut guard = mgr.inner.lock().await;
    if guard.download_gen != download_gen {
        return;
    }
    guard.cancel_tx = None;
    guard.stop_mode = None;
    guard.candidate = Some(cand.clone());
    guard.cached = Some(CachedArtifact {
        candidate: cand,
        path,
        size,
    });
    guard.state_rev = guard.state_rev.wrapping_add(1);
    guard.state = ready.clone();
    sink(&ready);
}

fn available_state(c: &UpdateCandidate) -> UpdateState {
    UpdateState::Available {
        version: c.version.clone(),
        current: c.current.clone(),
        notes: c.notes.clone(),
        pub_date: c.pub_date.clone(),
        asset_name: c.asset_name.clone(),
        total: c.total,
        sha256: c.sha256.clone(),
        release_url: c.release_url.clone(),
    }
}

fn ready_state(c: &UpdateCandidate, size: u64) -> UpdateState {
    UpdateState::Ready {
        version: c.version.clone(),
        size,
        notes: c.notes.clone(),
        pub_date: c.pub_date.clone(),
        asset_name: c.asset_name.clone(),
        release_url: c.release_url.clone(),
    }
}

fn part_paths(dir: &Path, asset_name: &str) -> (PathBuf, PathBuf, PathBuf) {
    let safe_name = Path::new(asset_name)
        .file_name()
        .unwrap_or_else(|| std::ffi::OsStr::new("update.bin"));
    let final_path = dir.join(safe_name);
    let mut part_os = safe_name.to_os_string();
    part_os.push(".part");
    let mut meta_os = safe_name.to_os_string();
    meta_os.push(".part.json");
    (final_path, dir.join(part_os), dir.join(meta_os))
}

async fn read_part_meta(path: &Path) -> Option<PartMeta> {
    let raw = tokio::fs::read(path).await.ok()?;
    serde_json::from_slice(&raw).ok()
}

async fn write_part_meta(path: &Path, meta: &PartMeta) -> Result<(), String> {
    let bytes = serde_json::to_vec(meta).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    tokio::fs::write(&tmp, &bytes)
        .await
        .map_err(|e| e.to_string())?;
    tokio::fs::rename(&tmp, path)
        .await
        .map_err(|e| e.to_string())
}

fn parse_content_range_total(header: Option<&reqwest::header::HeaderValue>) -> Option<u64> {
    let raw = header?.to_str().ok()?;
    let slash = raw.rsplit('/').next()?.trim();
    if slash == "*" {
        return None;
    }
    slash.parse::<u64>().ok()
}

fn cached_tls_config() -> Result<rustls::ClientConfig, String> {
    static TLS: std::sync::OnceLock<Result<rustls::ClientConfig, String>> =
        std::sync::OnceLock::new();
    TLS.get_or_init(|| {
        let mut roots = rustls::RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        let native = rustls_native_certs::load_native_certs();
        let _ = roots.add_parsable_certificates(native.certs);
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("TLS protocol config error: {e}"))
            .map(|b| b.with_root_certificates(roots).with_no_client_auth())
    })
    .clone()
}

fn build_http_client(config: &UpdateConfig) -> Result<reqwest::Client, String> {
    let tls = cached_tls_config()?;
    reqwest::Client::builder()
        .use_preconfigured_tls(tls)
        .user_agent(config.user_agent)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|e| format!("Failed creating HTTP client: {e}"))
}

fn allowed_origins_for(url: &str, allow_custom: bool) -> Vec<String> {
    let mut list = Vec::new();
    if let Some(origin) = allow_custom.then(|| updater::url_origin(url)).flatten() {
        list.push(origin.to_owned());
    }
    list
}

fn validate_url_origin(
    url: &str,
    allow_custom: bool,
    custom_origins: &[String],
) -> Result<(), String> {
    if updater::is_allowed_github_url(url) {
        return Ok(());
    }
    if allow_custom
        && updater::url_origin(url).is_some_and(|origin| custom_origins.iter().any(|o| o == origin))
    {
        return Ok(());
    }
    Err(format!("Disallowed update URL host: {url}"))
}

const MAX_METADATA_BYTES: usize = 2 * 1024 * 1024;
const MAX_CHECKSUMS_BYTES: usize = 256 * 1024;

async fn read_bounded_bytes(mut resp: reqwest::Response, max_bytes: usize) -> Result<Vec<u8>, String> {
    if resp
        .content_length()
        .is_some_and(|len| len > max_bytes as u64)
    {
        return Err(format!("Response body exceeds {max_bytes} bytes limit"));
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Failed reading response body: {e}"))?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!("Response body exceeds {max_bytes} bytes limit"));
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

async fn read_bounded_text(resp: reqwest::Response, max_bytes: usize) -> Result<String, String> {
    let bytes = read_bounded_bytes(resp, max_bytes).await?;
    String::from_utf8(bytes).map_err(|e| format!("Invalid UTF-8 response: {e}"))
}

async fn get_following_allowed_redirects(
    client: &reqwest::Client,
    start_url: &str,
    headers: &[(&str, &str)],
    allow_custom: bool,
    custom_origins: &[String],
) -> Result<(reqwest::Response, String), String> {
    let mut current = start_url.to_owned();
    for _ in 0..8 {
        validate_url_origin(&current, allow_custom, custom_origins)?;
        let mut req = client.get(&current).timeout(Duration::from_secs(15));
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("HTTP request failed: {e}"))?;
        if resp.status().is_redirection() {
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "Redirect response missing Location header".to_owned())?;
            let resolved = resolve_redirect_url(&current, loc)?;
            current = resolved;
            continue;
        }
        return Ok((resp, current));
    }
    Err("Too many HTTP redirects".to_owned())
}

async fn send_download_request(
    client: &reqwest::Client,
    url: &str,
    offset: u64,
    etag: Option<&str>,
    allow_custom: bool,
    custom_origins: &[String],
) -> Result<reqwest::Response, String> {
    let mut current = url.to_owned();
    for _ in 0..8 {
        validate_url_origin(&current, allow_custom, custom_origins)?;
        let mut req = client.get(&current).timeout(Duration::from_secs(900));
        if offset > 0 {
            req = req.header(reqwest::header::RANGE, format!("bytes={offset}-"));
            if let Some(tag) = etag {
                req = req.header(reqwest::header::IF_RANGE, tag);
            }
        }
        let resp = req
            .send()
            .await
            .map_err(|e| format!("Download request error: {e}"))?;
        if resp.status().is_redirection() {
            let loc = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| "Redirect missing Location header".to_owned())?;
            current = resolve_redirect_url(&current, loc)?;
            continue;
        }
        return Ok(resp);
    }
    Err("Too many download redirects".to_owned())
}

fn resolve_redirect_url(base: &str, location: &str) -> Result<String, String> {
    if location.starts_with("https://") || location.starts_with("http://") {
        return Ok(location.to_owned());
    }
    if location.starts_with('/') {
        let origin = updater::url_origin(base)
            .ok_or_else(|| format!("Cannot resolve relative redirect from {base}"))?;
        return Ok(format!("{origin}{location}"));
    }
    Err(format!("Unsupported redirect URL: {location}"))
}

#[derive(Deserialize)]
struct ManifestJson {
    version: String,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    pub_date: Option<String>,
    #[serde(default)]
    platforms: std::collections::BTreeMap<String, ManifestPlatform>,
}

#[derive(Deserialize)]
struct ManifestPlatform {
    url: String,
    #[serde(default)]
    sha256: Option<String>,
    #[serde(default)]
    size: Option<u64>,
}

#[derive(Deserialize)]
struct GithubReleaseApi {
    tag_name: String,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    html_url: Option<String>,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    assets: Vec<GithubAssetApi>,
}

#[derive(Deserialize)]
struct GithubAssetApi {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: Option<u64>,
    #[serde(default)]
    digest: Option<String>,
}

fn custom_origins_from_endpoints(endpoints: &EndpointConfig) -> Vec<String> {
    if !endpoints.allow_custom_origin {
        return Vec::new();
    }
    let mut origins = Vec::new();
    for origin in [
        endpoints.manifest_url.as_deref(),
        endpoints.api_url.as_deref(),
        endpoints.html_url.as_deref(),
    ]
    .into_iter()
    .flatten()
    .filter_map(updater::url_origin)
    {
        if !origins.iter().any(|x| x == origin) {
            origins.push(origin.to_owned());
        }
    }
    origins
}

async fn resolve_candidate(
    client: &reqwest::Client,
    config: &UpdateConfig,
    endpoints: &EndpointConfig,
    current_str: &str,
    current: [u64; 3],
) -> Result<Option<UpdateCandidate>, String> {
    let custom = custom_origins_from_endpoints(endpoints);
    let allow_custom = endpoints.allow_custom_origin;

    let manifest_url = endpoints.manifest_url.clone().unwrap_or_else(|| {
        format!(
            "https://github.com/{}/releases/latest/download/latest.json",
            config.repo
        )
    });
    let api_url = endpoints.api_url.clone().unwrap_or_else(|| {
        format!(
            "https://api.github.com/repos/{}/releases/latest",
            config.repo
        )
    });
    let html_url = endpoints
        .html_url
        .clone()
        .unwrap_or_else(|| format!("https://github.com/{}/releases/latest", config.repo));

    // Layer 1: latest.json manifest
    if let Ok(res) = try_layer_manifest(
        client,
        config,
        &manifest_url,
        &api_url,
        current_str,
        current,
        allow_custom,
        &custom,
    )
    .await
    {
        return Ok(res);
    }

    // Layer 2: GitHub REST API
    let api_err = match try_layer_api(
        client,
        config,
        &api_url,
        current_str,
        current,
        allow_custom,
        &custom,
    )
    .await
    {
        Ok(res) => return Ok(res),
        Err(e) => e,
    };

    // Layer 3: GitHub HTML releases/latest + expanded_assets
    match try_layer_html(
        client,
        config,
        &html_url,
        current_str,
        current,
        allow_custom,
        &custom,
    )
    .await
    {
        Ok(res) => Ok(res),
        Err(_) => Err(api_err),
    }
}

fn platform_manifest_keys(prefer_signed: Option<bool>) -> &'static [&'static str] {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        if prefer_signed == Some(true) {
            &[
                "darwin-aarch64",
                "macos-aarch64",
                "darwin-aarch64-dmg",
                "macos-aarch64-dmg",
            ]
        } else {
            &[
                "darwin-aarch64-unsigned",
                "macos-aarch64-unsigned",
                "darwin-aarch64",
                "macos-aarch64",
                "darwin-aarch64-unsigned-dmg",
                "macos-aarch64-unsigned-dmg",
                "darwin-aarch64-dmg",
                "macos-aarch64-dmg",
            ]
        }
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        if prefer_signed == Some(true) {
            &[
                "darwin-x86_64",
                "macos-x86_64",
                "darwin-x86_64-dmg",
                "macos-x86_64-dmg",
            ]
        } else {
            &[
                "darwin-x86_64-unsigned",
                "macos-x86_64-unsigned",
                "darwin-x86_64",
                "macos-x86_64",
                "darwin-x86_64-unsigned-dmg",
                "macos-x86_64-unsigned-dmg",
                "darwin-x86_64-dmg",
                "macos-x86_64-dmg",
            ]
        }
    }
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        let _ = prefer_signed;
        &[
            "windows-x86_64",
            "win-x86_64",
            "windows-x86_64-msi",
            "win-x86_64-msi",
        ]
    }
    #[cfg(all(windows, target_arch = "aarch64"))]
    {
        let _ = prefer_signed;
        &[
            "windows-aarch64",
            "win-aarch64",
            "windows-aarch64-msi",
            "win-aarch64-msi",
        ]
    }
    #[cfg(not(any(
        all(
            target_os = "macos",
            any(target_arch = "aarch64", target_arch = "x86_64")
        ),
        all(windows, any(target_arch = "x86_64", target_arch = "aarch64"))
    )))]
    {
        let _ = prefer_signed;
        &[]
    }
}

fn target_os_arch() -> (&'static str, &'static str) {
    #[cfg(target_os = "macos")]
    let os = "macos";
    #[cfg(windows)]
    let os = "windows";
    #[cfg(not(any(target_os = "macos", windows)))]
    let os = "other";

    #[cfg(target_arch = "aarch64")]
    let arch = "aarch64";
    #[cfg(target_arch = "x86_64")]
    let arch = "x86_64";
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    let arch = "other";

    (os, arch)
}

fn is_kind_supported_on_current_os(kind: AssetKind) -> bool {
    let (os, _) = target_os_arch();
    match os {
        "macos" => matches!(kind, AssetKind::MacAppTarGz | AssetKind::MacDmg),
        "windows" => matches!(kind, AssetKind::WindowsNsis | AssetKind::WindowsMsi),
        _ => false,
    }
}

fn kind_priority(kind: AssetKind) -> u8 {
    match kind {
        AssetKind::MacAppTarGz => 2,
        AssetKind::MacDmg => 1,
        AssetKind::WindowsNsis => 2,
        AssetKind::WindowsMsi => 1,
    }
}

fn current_bundle_is_signed() -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        let raw_exe = std::env::current_exe().ok()?;
        let exe = std::fs::canonicalize(&raw_exe).unwrap_or(raw_exe);
        let app = find_enclosing_app_bundle(&exe)?;
        Some(read_codesign_team_id(&app).is_some())
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

fn requires_signed_bundle(config: &UpdateConfig) -> Option<bool> {
    if config.expected_team_id.is_some() {
        Some(true)
    } else {
        current_bundle_is_signed()
    }
}

fn signing_match_score(asset_name: &str, prefer_signed: Option<bool>) -> u8 {
    match prefer_signed {
        Some(true) => u8::from(!updater::is_unsigned_asset_name(asset_name)),
        Some(false) => u8::from(updater::is_unsigned_asset_name(asset_name)),
        None => 1,
    }
}

fn select_ranked_asset<'a, T>(
    items: &'a [T],
    name_of: impl Fn(&T) -> &str,
    arch: &str,
    prefer_signed: Option<bool>,
) -> Option<(&'a T, AssetKind)> {
    let mut best: Option<((u8, u8, u8), &'a T, AssetKind)> = None;
    for item in items {
        let name = name_of(item);
        let Some(kind) = updater::classify_asset_name(name) else {
            continue;
        };
        if !is_kind_supported_on_current_os(kind) {
            continue;
        }
        if prefer_signed == Some(true) && updater::is_unsigned_asset_name(name) {
            continue;
        }
        let Some(arch_score) = updater::arch_match_score(name, arch) else {
            continue;
        };
        let rank = (
            kind_priority(kind),
            signing_match_score(name, prefer_signed),
            arch_score,
        );
        if best.as_ref().is_none_or(|(b_rank, _, _)| rank > *b_rank) {
            best = Some((rank, item, kind));
        }
    }
    best.map(|(_, item, kind)| (item, kind))
}

async fn fetch_multi_version_notes(
    client: &reqwest::Client,
    api_url: &str,
    current: [u64; 3],
    latest: [u64; 3],
    allow_custom: bool,
    custom: &[String],
) -> Option<String> {
    let base = api_url.strip_suffix("/releases/latest")?;
    let list_url = format!("{base}/releases?per_page=10");
    let (resp, _) = tokio::time::timeout(
        Duration::from_secs(3),
        get_following_allowed_redirects(
            client,
            &list_url,
            &[("Accept", "application/vnd.github+json")],
            allow_custom,
            custom,
        ),
    )
    .await
    .ok()?
    .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let bytes = tokio::time::timeout(
        Duration::from_secs(3),
        read_bounded_bytes(resp, MAX_METADATA_BYTES),
    )
    .await
    .ok()?
    .ok()?;
    let releases: Vec<GithubReleaseApi> = serde_json::from_slice(&bytes).ok()?;
    let mut saw_latest = false;
    let mut matching: Vec<([u64; 3], String, String)> = releases
        .into_iter()
        .filter(|r| !r.draft && !r.prerelease)
        .filter_map(|r| {
            let (ver, pre) = updater::parse_semver(&r.tag_name)?;
            if pre || ver <= current || ver > latest {
                return None;
            }
            if ver == latest {
                saw_latest = true;
            }
            let body = r.body.unwrap_or_default();
            Some((ver, r.tag_name, body))
        })
        .collect();
    if !saw_latest || matching.is_empty() {
        return None;
    }
    matching.sort_by(|a, b| b.0.cmp(&a.0));
    let entries: Vec<(String, String)> = matching
        .into_iter()
        .map(|(_, tag, body)| (tag, body))
        .collect();
    let merged = updater::merge_release_notes(&entries);
    (!merged.is_empty()).then_some(merged)
}

#[allow(clippy::too_many_arguments)]
async fn try_layer_manifest(
    client: &reqwest::Client,
    config: &UpdateConfig,
    url: &str,
    api_url: &str,
    current_str: &str,
    current: [u64; 3],
    allow_custom: bool,
    custom: &[String],
) -> Result<Option<UpdateCandidate>, String> {
    let (resp, final_url) = get_following_allowed_redirects(
        client,
        url,
        &[("Accept", "application/json")],
        allow_custom,
        custom,
    )
    .await?;
    if !resp.status().is_success() {
        return Err(format!("Manifest HTTP {}", resp.status().as_u16()));
    }
    let bytes = read_bounded_bytes(resp, MAX_METADATA_BYTES).await?;
    let manifest: ManifestJson =
        serde_json::from_slice(&bytes).map_err(|e| format!("Invalid manifest JSON: {e}"))?;
    let Some((ver, prerelease)) = updater::parse_semver(&manifest.version) else {
        return Err("Invalid manifest version".to_owned());
    };
    if !updater::candidate(current, ver, prerelease, true) {
        return Ok(None);
    }

    let prefer_signed = requires_signed_bundle(config);
    let (entry, asset_name, kind) = platform_manifest_keys(prefer_signed)
        .iter()
        .find_map(|k| {
            let entry = manifest.platforms.get(*k)?;
            let name = asset_name_from_url(&entry.url)?;
            if prefer_signed == Some(true) && updater::is_unsigned_asset_name(&name) {
                return None;
            }
            let kind = updater::classify_asset_name(&name)
                .filter(|kind| is_kind_supported_on_current_os(*kind))?;
            Some((entry, name, kind))
        })
        .ok_or_else(|| "Manifest does not contain a matching platform".to_owned())?;
    validate_url_origin(&entry.url, allow_custom, custom)?;

    let sha256 = if let Some(s) = entry
        .sha256
        .as_deref()
        .and_then(updater::parse_sha256_digest)
    {
        s
    } else {
        let base_dir = final_url.rsplit_once('/').map(|(b, _)| b).unwrap_or("");
        let sums_url = format!("{base_dir}/SHA256SUMS.txt");
        let (sresp, _) =
            get_following_allowed_redirects(client, &sums_url, &[], allow_custom, custom).await?;
        if !sresp.status().is_success() {
            return Err("Manifest missing SHA-256 and SHA256SUMS.txt unavailable".to_owned());
        }
        let body = read_bounded_text(sresp, MAX_CHECKSUMS_BYTES).await?;
        updater::parse_sha256_sums(&body, &asset_name)
            .ok_or_else(|| "SHA256SUMS.txt missing asset checksum".to_owned())?
    };

    let notes = fetch_multi_version_notes(client, api_url, current, ver, allow_custom, custom)
        .await
        .unwrap_or_else(|| updater::clean_release_notes(manifest.notes.as_deref().unwrap_or("")));

    Ok(Some(UpdateCandidate {
        version: manifest.version.trim_start_matches(['v', 'V']).to_owned(),
        current: current_str.to_owned(),
        notes,
        pub_date: manifest.pub_date,
        asset_name,
        download_url: entry.url.clone(),
        sha256,
        total: entry.size,
        release_url: format!("https://github.com/{}/releases/latest", config.repo),
        kind,
    }))
}

async fn try_layer_api(
    client: &reqwest::Client,
    config: &UpdateConfig,
    url: &str,
    current_str: &str,
    current: [u64; 3],
    allow_custom: bool,
    custom: &[String],
) -> Result<Option<UpdateCandidate>, String> {
    let (resp, _) = get_following_allowed_redirects(
        client,
        url,
        &[("Accept", "application/vnd.github+json")],
        allow_custom,
        custom,
    )
    .await?;
    if !resp.status().is_success() {
        return Err(format!("GitHub API HTTP {}", resp.status().as_u16()));
    }
    let bytes = read_bounded_bytes(resp, MAX_METADATA_BYTES).await?;
    let rel: GithubReleaseApi =
        serde_json::from_slice(&bytes).map_err(|e| format!("Invalid GitHub API JSON: {e}"))?;
    if rel.draft || rel.prerelease {
        return Ok(None);
    }
    let Some((ver, is_pre)) = updater::parse_semver(&rel.tag_name) else {
        return Err("Invalid release tag version".to_owned());
    };
    if !updater::candidate(current, ver, is_pre, true) {
        return Ok(None);
    }

    let (_, arch) = target_os_arch();
    let prefer_signed = requires_signed_bundle(config);
    let (chosen, kind) = select_ranked_asset(&rel.assets, |a| a.name.as_str(), arch, prefer_signed)
        .ok_or_else(|| "No matching release asset for current platform".to_owned())?;
    validate_url_origin(&chosen.browser_download_url, allow_custom, custom)?;

    let sha256 = if let Some(d) = chosen
        .digest
        .as_deref()
        .and_then(updater::parse_sha256_digest)
    {
        d
    } else {
        let sums_asset = rel
            .assets
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
            .ok_or_else(|| "Release lacks SHA256SUMS.txt".to_owned())?;
        validate_url_origin(&sums_asset.browser_download_url, allow_custom, custom)?;
        let (sresp, _) = get_following_allowed_redirects(
            client,
            &sums_asset.browser_download_url,
            &[],
            allow_custom,
            custom,
        )
        .await?;
        if !sresp.status().is_success() {
            return Err(format!(
                "Failed fetching SHA256SUMS.txt: HTTP {}",
                sresp.status().as_u16()
            ));
        }
        let body = read_bounded_text(sresp, MAX_CHECKSUMS_BYTES).await?;
        updater::parse_sha256_sums(&body, &chosen.name)
            .ok_or_else(|| format!("SHA256SUMS.txt has no checksum for {}", chosen.name))?
    };

    let notes = fetch_multi_version_notes(client, url, current, ver, allow_custom, custom)
        .await
        .unwrap_or_else(|| updater::clean_release_notes(rel.body.as_deref().unwrap_or("")));

    let clean_ver = rel.tag_name.trim_start_matches(['v', 'V']).to_owned();
    Ok(Some(UpdateCandidate {
        version: clean_ver,
        current: current_str.to_owned(),
        notes,
        pub_date: rel.published_at,
        asset_name: chosen.name.clone(),
        download_url: chosen.browser_download_url.clone(),
        sha256,
        total: chosen.size,
        release_url: rel
            .html_url
            .unwrap_or_else(|| format!("https://github.com/{}/releases/latest", config.repo)),
        kind,
    }))
}

async fn try_layer_html(
    client: &reqwest::Client,
    config: &UpdateConfig,
    url: &str,
    current_str: &str,
    current: [u64; 3],
    allow_custom: bool,
    custom: &[String],
) -> Result<Option<UpdateCandidate>, String> {
    let (resp, final_url) = get_following_allowed_redirects(
        client,
        url,
        &[("Accept", "text/html")],
        allow_custom,
        custom,
    )
    .await?;
    if !resp.status().is_success() {
        return Err(format!("GitHub HTML HTTP {}", resp.status().as_u16()));
    }
    let html_body = read_bounded_text(resp, MAX_METADATA_BYTES).await?;
    let tag = extract_tag_from_url(&final_url)
        .or_else(|| extract_tag_from_html(&html_body))
        .ok_or_else(|| "Unable to determine latest release tag".to_owned())?;
    let Some((ver, is_pre)) = updater::parse_semver(&tag) else {
        return Err("Invalid release tag in HTML fallback".to_owned());
    };
    if !updater::candidate(current, ver, is_pre, true) {
        return Ok(None);
    }

    let notes = updater::extract_notes_from_release_html(&html_body);
    let origin = updater::url_origin(&final_url).unwrap_or("https://github.com");
    let expanded_url = format!("{origin}/{}/releases/expanded_assets/{tag}", config.repo);
    let (eresp, _) = get_following_allowed_redirects(
        client,
        &expanded_url,
        &[("Accept", "text/html")],
        allow_custom,
        custom,
    )
    .await?;
    let assets_html = if eresp.status().is_success() {
        read_bounded_text(eresp, MAX_METADATA_BYTES).await?
    } else {
        html_body
    };

    let links = extract_download_links(&assets_html, origin, &tag);
    let (_, arch) = target_os_arch();
    let prefer_signed = requires_signed_bundle(config);
    let ((chosen_name, chosen_url), kind) =
        select_ranked_asset(&links, |(name, _)| name.as_str(), arch, prefer_signed)
            .ok_or_else(|| "No matching download link in HTML fallback".to_owned())?;
    let chosen_name = chosen_name.clone();
    let chosen_url = chosen_url.clone();
    validate_url_origin(&chosen_url, allow_custom, custom)?;

    let (_, sums_url) = links
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("SHA256SUMS.txt"))
        .ok_or_else(|| "HTML release lacks SHA256SUMS.txt".to_owned())?;
    validate_url_origin(sums_url, allow_custom, custom)?;
    let (sresp, _) =
        get_following_allowed_redirects(client, sums_url, &[], allow_custom, custom).await?;
    if !sresp.status().is_success() {
        return Err(format!("SHA256SUMS.txt HTTP {}", sresp.status().as_u16()));
    }
    let sums_text = read_bounded_text(sresp, MAX_CHECKSUMS_BYTES).await?;
    let sha256 = updater::parse_sha256_sums(&sums_text, &chosen_name)
        .ok_or_else(|| format!("Checksum missing for {chosen_name}"))?;

    Ok(Some(UpdateCandidate {
        version: tag.trim_start_matches(['v', 'V']).to_owned(),
        current: current_str.to_owned(),
        notes,
        pub_date: None,
        asset_name: chosen_name,
        download_url: chosen_url,
        sha256,
        total: None,
        release_url: final_url,
        kind,
    }))
}

fn asset_name_from_url(url: &str) -> Option<String> {
    let clean = url.split(['?', '#']).next()?;
    let base = clean.rsplit('/').next()?;
    (!base.is_empty()).then(|| base.to_owned())
}

fn extract_tag_from_url(url: &str) -> Option<String> {
    let marker = "/releases/tag/";
    let idx = url.find(marker)?;
    let rest = &url[idx + marker.len()..];
    let tag = rest.split(['/', '?', '#']).next()?.trim();
    (!tag.is_empty()).then(|| tag.to_owned())
}

fn extract_tag_from_html(html: &str) -> Option<String> {
    let marker = "/releases/tag/";
    let idx = html.find(marker)?;
    let rest = &html[idx + marker.len()..];
    let tag = rest.split(['"', '\'', '?', '#', '<', '/']).next()?.trim();
    (!tag.is_empty()).then(|| tag.to_owned())
}

fn extract_download_links(html: &str, origin: &str, tag: &str) -> Vec<(String, String)> {
    let needle = format!("/releases/download/{tag}/");
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(pos) = rest.find("href=") {
        let after = &rest[pos + 5..];
        let quote = match after.as_bytes().first() {
            Some(b'"') => '"',
            Some(b'\'') => '\'',
            _ => {
                rest = after;
                continue;
            }
        };
        let inside = &after[1..];
        let Some(end) = inside.find(quote) else {
            break;
        };
        let href = &inside[..end];
        rest = &inside[end + 1..];
        if let Some(rel_idx) = href.find(&needle) {
            let file = href[rel_idx + needle.len()..]
                .split(['?', '#'])
                .next()
                .unwrap_or("");
            if !file.is_empty() && !file.contains('/') {
                let full_url = if href.starts_with("http://") || href.starts_with("https://") {
                    href.to_owned()
                } else {
                    format!("{origin}{href}")
                };
                out.push((file.to_owned(), full_url));
            }
        }
    }
    out
}

fn extract_version_from_filename(name: &str) -> Option<[u64; 3]> {
    for part in name.split(['_', '-']) {
        let candidate = part
            .trim_end_matches(".part.json")
            .trim_end_matches(".part")
            .trim_end_matches(".app.tar.gz")
            .trim_end_matches(".dmg")
            .trim_end_matches(".exe")
            .trim_end_matches(".msi");
        if let Some(ver) = updater::parse_semver_triplet(candidate) {
            return Some(ver);
        }
    }
    None
}

async fn file_sha256(path: &Path) -> Result<(String, u64), String> {
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|e| format!("Failed opening {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .await
            .map_err(|e| format!("Failed reading {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total = total.saturating_add(n as u64);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok((hex, total))
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn next_staging_dir(base_parent: &Path) -> Result<PathBuf, String> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = base_parent.join(format!("stage-{pid}-{seq}"));
    std::fs::create_dir_all(&dir).map_err(|e| format!("Failed creating staging dir: {e}"))?;
    Ok(dir)
}

struct DirCleanup(Option<PathBuf>);

impl DirCleanup {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for DirCleanup {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

fn perform_platform_install(
    config: &UpdateConfig,
    candidate: &UpdateCandidate,
    archive_path: &Path,
) -> Result<Box<dyn FnOnce() -> Result<(), String> + Send>, String> {
    #[cfg(target_os = "macos")]
    {
        install_macos(config, candidate, archive_path)
    }
    #[cfg(windows)]
    {
        install_windows(candidate, archive_path)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (config, candidate, archive_path);
        Err("In-place updates are only implemented on macOS and Windows".to_owned())
    }
}

#[cfg(target_os = "macos")]
fn verify_dir_writable(dir: &Path) -> Result<(), String> {
    let pid = std::process::id();
    let seq = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let probe = dir.join(format!(".kit-write-probe-{pid}-{seq}"));
    match std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&probe)
    {
        Ok(file) => {
            drop(file);
            let _ = std::fs::remove_file(&probe);
            Ok(())
        }
        Err(err) => Err(format!(
            "No write permission for target directory {}: {err}",
            dir.display()
        )),
    }
}

#[cfg(target_os = "macos")]
fn install_macos(
    config: &UpdateConfig,
    candidate: &UpdateCandidate,
    archive_path: &Path,
) -> Result<Box<dyn FnOnce() -> Result<(), String> + Send>, String> {
    use std::os::unix::process::CommandExt;

    let raw_exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe = std::fs::canonicalize(&raw_exe).unwrap_or(raw_exe);
    let current_app = find_enclosing_app_bundle(&exe).ok_or_else(|| {
        "Current process is not running inside an installed .app bundle".to_owned()
    })?;
    let raw_app_str = current_app.to_string_lossy();
    if raw_app_str.contains("/Volumes/") || raw_app_str.contains("/AppTranslocation/") {
        return Err("Cannot replace read-only or translocated .app bundle".to_owned());
    }
    let install_parent = current_app
        .parent()
        .ok_or_else(|| "Current .app bundle has no parent directory".to_owned())?;
    verify_dir_writable(install_parent)?;

    let parent_updates = archive_path.parent().unwrap_or_else(|| Path::new("/tmp"));
    let stage = next_staging_dir(parent_updates)?;
    let mut cleanup = DirCleanup(Some(stage.clone()));
    let unpack = stage.join("unpack");
    std::fs::create_dir_all(&unpack).map_err(|e| e.to_string())?;

    match candidate.kind {
        AssetKind::MacAppTarGz => {
            let status = std::process::Command::new("/usr/bin/tar")
                .args(["-xzf"])
                .arg(archive_path)
                .args(["-C"])
                .arg(&unpack)
                .status()
                .map_err(|e| format!("Failed spawning tar: {e}"))?;
            if !status.success() {
                return Err(format!("tar extract failed ({:?})", status.code()));
            }
        }
        AssetKind::MacDmg => {
            let mnt = stage.join("mnt");
            std::fs::create_dir_all(&mnt).map_err(|e| e.to_string())?;
            let attach = std::process::Command::new("/usr/bin/hdiutil")
                .args(["attach", "-nobrowse", "-readonly", "-mountpoint"])
                .arg(&mnt)
                .arg(archive_path)
                .output()
                .map_err(|e| format!("Failed attaching DMG: {e}"))?;
            if !attach.status.success() {
                return Err(String::from_utf8_lossy(&attach.stderr).trim().to_owned());
            }
            let copy_res = (|| -> Result<(), String> {
                let mounted_app = find_app_bundle_in_dir(&mnt, config.bundle_name)?;
                let dst = unpack.join(
                    mounted_app
                        .file_name()
                        .unwrap_or_else(|| std::ffi::OsStr::new(config.bundle_name)),
                );
                let status = std::process::Command::new("/usr/bin/ditto")
                    .arg(&mounted_app)
                    .arg(&dst)
                    .status()
                    .map_err(|e| format!("Failed running ditto: {e}"))?;
                if !status.success() {
                    return Err(format!("ditto copy failed ({:?})", status.code()));
                }
                Ok(())
            })();
            let _ = std::process::Command::new("/usr/bin/hdiutil")
                .arg("detach")
                .arg(&mnt)
                .args(["-force", "-quiet"])
                .status();
            copy_res?;
        }
        _ => return Err("Unsupported macOS bundle kind".to_owned()),
    }

    let staged_app = find_app_bundle_in_dir(&unpack, config.bundle_name)?;
    verify_staged_mac_bundle(config, candidate, &current_app, &staged_app)?;

    let backup_dir = stage.join("backup");
    std::fs::create_dir_all(&backup_dir).map_err(|e| e.to_string())?;
    let backup_app = backup_dir.join(
        current_app
            .file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new(config.bundle_name)),
    );
    if let Err(err) = swap_app_bundle_atomically(&staged_app, &current_app, &backup_app) {
        if !current_app.exists() && backup_app.exists() {
            cleanup.disarm();
        }
        return Err(err);
    }

    let pid = std::process::id().to_string();
    let relaunch_target = current_app;
    Ok(Box::new(move || {
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.args([
            "-c",
            "i=0; while kill -0 \"$1\" 2>/dev/null && [ \"$i\" -lt 100 ]; do i=$((i+1)); sleep 0.05; done; sleep 0.1; /usr/bin/open -n \"$2\" >/dev/null 2>&1 || true",
            "kit-relaunch",
            &pid,
        ])
        .arg(&relaunch_target)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
        cmd.process_group(0);
        cmd.spawn()
            .map(|_| ())
            .map_err(|e| format!("Failed spawning macOS relaunch helper: {e}"))
    }))
}

#[cfg(target_os = "macos")]
fn find_enclosing_app_bundle(exe: &Path) -> Option<PathBuf> {
    let macos_dir = exe.parent()?;
    if macos_dir.file_name()?.to_str()? != "MacOS" {
        return None;
    }
    let contents_dir = macos_dir.parent()?;
    if contents_dir.file_name()?.to_str()? != "Contents" {
        return None;
    }
    let app_dir = contents_dir.parent()?;
    app_dir
        .extension()
        .and_then(|s| s.to_str())
        .filter(|ext| *ext == "app")?;
    Some(app_dir.to_path_buf())
}

#[cfg(target_os = "macos")]
fn find_app_bundle_in_dir(dir: &Path, preferred_name: &str) -> Result<PathBuf, String> {
    let preferred = dir.join(preferred_name);
    if preferred.is_dir() {
        return Ok(preferred);
    }
    let entries = std::fs::read_dir(dir).map_err(|e| e.to_string())?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() && p.extension().and_then(|s| s.to_str()) == Some("app") {
            return Ok(p);
        }
    }
    Err("No .app bundle found inside extracted update".to_owned())
}

#[cfg(target_os = "macos")]
fn read_plist_info(app_dir: &Path) -> Option<(Option<String>, Option<String>)> {
    let plist = app_dir.join("Contents").join("Info.plist");
    let out = std::process::Command::new("/usr/bin/plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(&plist)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let val: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let bid = val
        .get("CFBundleIdentifier")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let ver = val
        .get("CFBundleShortVersionString")
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    Some((bid, ver))
}

#[cfg(target_os = "macos")]
fn read_codesign_team_id(app_dir: &Path) -> Option<String> {
    let out = std::process::Command::new("/usr/bin/codesign")
        .args(["-dvv"])
        .arg(app_dir)
        .output()
        .ok()?;
    let stderr = String::from_utf8_lossy(&out.stderr);
    for line in stderr.lines() {
        if let Some(team) = line.strip_prefix("TeamIdentifier=") {
            let trimmed = team.trim();
            if !trimmed.is_empty() && trimmed != "not set" {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

#[cfg(target_os = "macos")]
fn verify_staged_mac_bundle(
    config: &UpdateConfig,
    candidate: &UpdateCandidate,
    current_app: &Path,
    staged_app: &Path,
) -> Result<(), String> {
    let (staged_bid, staged_ver) = read_plist_info(staged_app)
        .ok_or_else(|| "Updated .app is missing readable Contents/Info.plist".to_owned())?;

    let expected_bid = config
        .bundle_id
        .map(str::to_owned)
        .or_else(|| read_plist_info(current_app).and_then(|(b, _)| b));
    if let Some(expected) = expected_bid {
        let actual = staged_bid
            .ok_or_else(|| "Updated .app is missing Info.plist CFBundleIdentifier".to_owned())?;
        if actual != expected {
            return Err(format!(
                "Bundle identifier mismatch: expected {expected}, got {actual}"
            ));
        }
    }

    let actual_ver = staged_ver
        .as_deref()
        .and_then(updater::parse_semver_triplet)
        .ok_or_else(|| "Updated .app has invalid CFBundleShortVersionString".to_owned())?;
    let expected_ver = updater::parse_semver_triplet(&candidate.version)
        .ok_or_else(|| "Expected candidate version is invalid".to_owned())?;
    if actual_ver != expected_ver {
        return Err(format!(
            "Updated .app version mismatch: expected {}, got {:?}",
            candidate.version, staged_ver
        ));
    }

    let _ = std::process::Command::new("/usr/bin/xattr")
        .args(["-dr", "com.apple.quarantine"])
        .arg(staged_app)
        .status();

    let expected_team = config
        .expected_team_id
        .map(str::to_owned)
        .or_else(|| read_codesign_team_id(current_app));

    if let Some(team) = expected_team {
        let verify = std::process::Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(staged_app)
            .output()
            .map_err(|e| format!("Failed invoking codesign: {e}"))?;
        if !verify.status.success() {
            return Err(format!(
                "Updated .app signature verification failed: {}",
                String::from_utf8_lossy(&verify.stderr).trim()
            ));
        }
        let staged_team = read_codesign_team_id(staged_app)
            .ok_or_else(|| "Updated .app is not signed with a TeamIdentifier".to_owned())?;
        if staged_team != team {
            return Err(format!(
                "Updated .app TeamIdentifier mismatch: expected {team}, got {staged_team}"
            ));
        }
    }
    Ok(())
}

fn swap_app_bundle_atomically(staged: &Path, target: &Path, backup: &Path) -> Result<(), String> {
    if target.exists() {
        std::fs::rename(target, backup)
            .map_err(|e| format!("Failed moving current bundle to backup: {e}"))?;
    }
    if let Err(err) = std::fs::rename(staged, target) {
        let rb_res = backup.exists().then(|| std::fs::rename(backup, target));
        if let Some(Err(rb_err)) = rb_res {
            return Err(format!(
                "Failed installing updated bundle ({err}); rollback also failed ({rb_err}); backup preserved at {}",
                backup.display()
            ));
        }
        return Err(format!("Failed installing updated bundle: {err}"));
    }
    Ok(())
}

#[cfg(windows)]
fn install_windows(
    candidate: &UpdateCandidate,
    archive_path: &Path,
) -> Result<Box<dyn FnOnce() -> Result<(), String> + Send>, String> {
    use crate::kit::{lifecycle, windows};
    use std::os::windows::process::CommandExt;

    let current_exe =
        windows::strip_verbatim_prefix(&std::env::current_exe().map_err(|e| e.to_string())?);
    if !lifecycle::is_valid_installed_exe(&current_exe) {
        return Err("Refusing in-place installer launch from dev target directory".to_owned());
    }
    let install_dir = current_exe
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "Unable to determine install directory".to_owned())?;
    let clean_archive = windows::strip_verbatim_prefix(archive_path);
    let pid = std::process::id();
    let installer = clean_archive.clone();
    let relaunch_exe = current_exe;
    let is_msi = candidate.kind == AssetKind::WindowsMsi;

    let installer_kind = if is_msi { "msi" } else { "nsis" };
    Ok(Box::new(move || {
        let script = r#"
$pidToWait = [int]$args[0]
$installer = $args[1]
$relaunch = $args[2]
$installDir = $args[3]
$kind = $args[4]
$waited = 0
while (Get-Process -Id $pidToWait -ErrorAction SilentlyContinue) {
  if ($waited -ge 150) { exit 1 }
  Start-Sleep -Milliseconds 200
  $waited++
}
Start-Sleep -Milliseconds 300
if ($kind -eq 'msi') {
  $proc = Start-Process -FilePath 'msiexec.exe' -ArgumentList ('/i "' + $installer + '" /qn /norestart') -Wait -PassThru
} else {
  $proc = Start-Process -FilePath $installer -ArgumentList ('/S /D=' + $installDir) -Wait -PassThru
}
if ($proc -and $proc.ExitCode -eq 0) {
  Start-Process -FilePath $relaunch
}
"#;
        std::process::Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                script,
            ])
            .arg(pid.to_string())
            .arg(&installer)
            .arg(&relaunch_exe)
            .arg(&install_dir)
            .arg(installer_kind)
            .creation_flags(0x0800_0000)
            .spawn()
            .map(|_| ())
            .map_err(|e| format!("Failed spawning Windows update helper: {e}"))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn dummy_config() -> UpdateConfig {
        UpdateConfig {
            repo: "Hxgh/tauri-kit",
            bundle_name: "Tauri Kit.app",
            bundle_id: Some("io.hxgh.taurikit.preview"),
            expected_team_id: None,
            user_agent: "tauri-kit-test/1.0",
        }
    }

    fn test_archive_name_and_key() -> (&'static str, &'static str) {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            ("TauriKit_0.2.0_aarch64.app.tar.gz", "darwin-aarch64")
        }
        #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
        {
            ("TauriKit_0.2.0_x86_64.app.tar.gz", "darwin-x86_64")
        }
        #[cfg(all(windows, target_arch = "x86_64"))]
        {
            ("TauriKit_0.2.0_x64-setup.exe", "windows-x86_64")
        }
        #[cfg(all(windows, target_arch = "aarch64"))]
        {
            ("TauriKit_0.2.0_arm64-setup.exe", "windows-aarch64")
        }
        #[cfg(not(any(
            all(
                target_os = "macos",
                any(target_arch = "aarch64", target_arch = "x86_64")
            ),
            all(windows, any(target_arch = "x86_64", target_arch = "aarch64"))
        )))]
        {
            ("TauriKit_0.2.0_x86_64.app.tar.gz", "linux-x86_64")
        }
    }

    fn sha256_hex(bytes: &[u8]) -> String {
        let mut h = Sha256::new();
        h.update(bytes);
        let d = h.finalize();
        let mut s = String::with_capacity(64);
        for b in d {
            use std::fmt::Write as _;
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    }

    async fn spawn_http_server(
        handler: impl Fn(String, Option<String>) -> (u16, Vec<(&'static str, String)>, Vec<u8>)
        + Send
        + Sync
        + 'static,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handler = Arc::new(handler);
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let handler = Arc::clone(&handler);
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let first_line = req.lines().next().unwrap_or("");
                    let path = first_line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("/")
                        .to_owned();
                    let range = req.lines().find_map(|l| {
                        let lower = l.to_ascii_lowercase();
                        lower
                            .strip_prefix("range:")
                            .map(|_| l.split_once(':').unwrap().1.trim().to_owned())
                    });
                    let (status, headers, body) = handler(path, range);
                    let reason = match status {
                        200 => "OK",
                        206 => "Partial Content",
                        302 => "Found",
                        404 => "Not Found",
                        416 => "Range Not Satisfiable",
                        _ => "Error",
                    };
                    let mut head = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
                        body.len()
                    );
                    for (k, v) in headers {
                        head.push_str(&format!("{k}: {v}\r\n"));
                    }
                    head.push_str("\r\n");
                    let _ = stream.write_all(head.as_bytes()).await;
                    let _ = stream.write_all(&body).await;
                });
            }
        });
        format!("http://127.0.0.1:{}", addr.port())
    }

    #[tokio::test]
    async fn three_layer_resolve_and_range_resume_download() {
        let (asset_name, platform_key) = test_archive_name_and_key();
        let payload = vec![b'T'; 128 * 1024];
        let payload_sha = sha256_hex(&payload);
        let half = 64 * 1024;
        let part_bytes = payload[..half].to_vec();
        let full_payload = payload.clone();
        let asset_name_owned = asset_name.to_owned();

        let base_ref = Arc::new(Mutex::new(String::new()));
        let base_for_handler = Arc::clone(&base_ref);
        let payload_sha_handler = payload_sha.clone();
        let base_url = spawn_http_server(move |path, range| {
            let base = base_for_handler
                .try_lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            if path == "/latest.json" {
                return (404, vec![], Vec::new());
            }
            if path == "/api/latest" {
                let body = format!(
                    r#"{{"tag_name":"v0.2.0","prerelease":false,"draft":false,"body":"Notes\n\n**Full Changelog**: x","assets":[{{"name":"{asset_name_owned}","browser_download_url":"{base}/dl/{asset_name_owned}","size":{},"digest":"sha256:{payload_sha_handler}"}}]}}"#,
                    full_payload.len()
                );
                return (
                    200,
                    vec![("Content-Type", "application/json".into())],
                    body.into_bytes(),
                );
            }
            if path == format!("/dl/{asset_name_owned}") {
                if let Some(start) = range
                    .as_deref()
                    .and_then(|r| r.strip_prefix("bytes="))
                    .and_then(|s| s.strip_suffix('-'))
                    .and_then(|off| off.parse::<usize>().ok())
                {
                    let slice = full_payload[start..].to_vec();
                    let end = full_payload.len() - 1;
                    let total = full_payload.len();
                    return (
                        206,
                        vec![
                            ("Content-Range", format!("bytes {start}-{end}/{total}")),
                            ("ETag", "\"v020\"".into()),
                        ],
                        slice,
                    );
                }
                return (
                    200,
                    vec![("ETag", "\"v020\"".into())],
                    full_payload.clone(),
                );
            }
            let _ = platform_key;
            (404, vec![], Vec::new())
        })
        .await;
        *base_ref.lock().await = base_url.clone();

        let temp_dir =
            std::env::temp_dir().join(format!("tauri_kit_update_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        let mgr = ManagerState::new(dummy_config());
        let endpoints = EndpointConfig {
            manifest_url: Some(format!("{base_url}/latest.json")),
            api_url: Some(format!("{base_url}/api/latest")),
            html_url: Some(format!("{base_url}/releases/latest")),
            allow_custom_origin: true,
        };
        let events = Arc::new(Mutex::new(Vec::<UpdateState>::new()));
        let events_sink = Arc::clone(&events);
        let sink: StateSink = Arc::new(move |s| {
            if let Ok(mut guard) = events_sink.try_lock() {
                guard.push(s.clone());
            }
        });

        let checked = check_for_updates_with_sink(
            &mgr,
            &endpoints,
            "0.1.0",
            Some(&temp_dir),
            false,
            Arc::clone(&sink),
        )
        .await;
        assert!(matches!(checked, UpdateState::Available { version, .. } if version == "0.2.0"));

        // Seed partial download with valid metadata to exercise Range resume end-to-end
        let (final_p, part_p, meta_p) = part_paths(&temp_dir, asset_name);
        tokio::fs::write(&part_p, &part_bytes).await.unwrap();
        write_part_meta(
            &meta_p,
            &PartMeta {
                version: "0.2.0".into(),
                sha256: payload_sha.clone(),
                etag: Some("\"v020\"".into()),
                total: Some(payload.len() as u64),
            },
        )
        .await
        .unwrap();

        start_download_with_sink(&mgr, &endpoints, temp_dir.clone(), Arc::clone(&sink))
            .await
            .unwrap();

        let mut ready = false;
        for _ in 0..40 {
            if matches!(mgr.snapshot().await, UpdateState::Ready { .. }) {
                ready = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        assert!(ready, "download did not reach Ready");
        assert!(final_p.exists());
        assert!(!part_p.exists());
        assert!(!meta_p.exists());
        assert_eq!(tokio::fs::read(&final_p).await.unwrap(), payload);

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[tokio::test]
    async fn rejects_cross_origin_redirect() {
        let base_url = spawn_http_server(|_path, _| {
            (
                302,
                vec![("Location", "https://evil.example.com/payload.tar.gz".into())],
                Vec::new(),
            )
        })
        .await;
        let mgr = ManagerState::new(dummy_config());
        let endpoints = EndpointConfig {
            manifest_url: Some(format!("{base_url}/latest.json")),
            api_url: Some(format!("{base_url}/api/latest")),
            html_url: Some(format!("{base_url}/releases/latest")),
            allow_custom_origin: true,
        };
        let sink: StateSink = Arc::new(|_| {});
        let state = check_for_updates_with_sink(&mgr, &endpoints, "0.1.0", None, false, sink).await;
        assert!(matches!(
            state,
            UpdateState::Error {
                stage: ErrorStage::Check,
                ..
            }
        ));
    }

    #[test]
    fn atomic_swap_rolls_back_when_target_move_fails() {
        let root = std::env::temp_dir().join(format!("tauri_kit_swap_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let current = root.join("Tauri Kit.app");
        let backup = root.join("backup.app");
        let missing_staged = root.join("missing.app");
        std::fs::create_dir_all(&current).unwrap();
        std::fs::write(current.join("marker.txt"), "v1").unwrap();

        let res = swap_app_bundle_atomically(&missing_staged, &current, &backup);
        assert!(res.is_err());
        assert_eq!(
            std::fs::read_to_string(current.join("marker.txt")).unwrap(),
            "v1"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[tokio::test]
    async fn layer3_html_expanded_assets_and_cancel_cleanup() {
        let (asset_name, _) = test_archive_name_and_key();
        let payload = vec![b'H'; 4096];
        let payload_sha = sha256_hex(&payload);
        let asset_owned = asset_name.to_owned();
        let payload_clone = payload.clone();

        let base_ref = Arc::new(Mutex::new(String::new()));
        let base_for_handler = Arc::clone(&base_ref);
        let payload_sha_handler = payload_sha.clone();
        let base_url = spawn_http_server(move |path, _| {
            let base = base_for_handler
                .try_lock()
                .map(|g| g.clone())
                .unwrap_or_default();
            if path == "/latest.json" || path == "/api/latest" {
                return (403, vec![], Vec::new());
            }
            if path == "/releases/latest" {
                return (
                    302,
                    vec![("Location", format!("{base}/Hxgh/tauri-kit/releases/tag/v0.2.0"))],
                    Vec::new(),
                );
            }
            if path == "/Hxgh/tauri-kit/releases/tag/v0.2.0" {
                return (200, vec![("Content-Type", "text/html".into())], b"<html></html>".to_vec());
            }
            if path == "/Hxgh/tauri-kit/releases/expanded_assets/v0.2.0" {
                let html = format!(
                    r#"<ul><li><a href="/Hxgh/tauri-kit/releases/download/v0.2.0/{asset_owned}">asset</a></li><li><a href="/Hxgh/tauri-kit/releases/download/v0.2.0/SHA256SUMS.txt">sums</a></li></ul>"#
                );
                return (200, vec![("Content-Type", "text/html".into())], html.into_bytes());
            }
            if path == "/Hxgh/tauri-kit/releases/download/v0.2.0/SHA256SUMS.txt" {
                let sums = format!("{payload_sha_handler}  {asset_owned}\n");
                return (200, vec![("Content-Type", "text/plain".into())], sums.into_bytes());
            }
            if path == format!("/Hxgh/tauri-kit/releases/download/v0.2.0/{asset_owned}") {
                return (200, vec![], payload_clone.clone());
            }
            (404, vec![], Vec::new())
        })
        .await;
        *base_ref.lock().await = base_url.clone();

        let mgr = ManagerState::new(dummy_config());
        let endpoints = EndpointConfig {
            manifest_url: Some(format!("{base_url}/latest.json")),
            api_url: Some(format!("{base_url}/api/latest")),
            html_url: Some(format!("{base_url}/releases/latest")),
            allow_custom_origin: true,
        };
        let sink: StateSink = Arc::new(|_| {});
        let res =
            check_for_updates_with_sink(&mgr, &endpoints, "0.1.0", None, false, Arc::clone(&sink))
                .await;
        assert!(
            matches!(res, UpdateState::Available { ref version, ref sha256, .. } if version == "0.2.0" && sha256 == &payload_sha)
        );
    }

    #[tokio::test]
    async fn silent_check_preserves_paused_ready_and_previous_state() {
        let mgr = ManagerState::new(dummy_config());
        let endpoints = EndpointConfig {
            manifest_url: Some("http://127.0.0.1:9/latest.json".into()),
            api_url: Some("http://127.0.0.1:9/api/latest".into()),
            html_url: Some("http://127.0.0.1:9/releases/latest".into()),
            allow_custom_origin: true,
        };
        let sink: StateSink = Arc::new(|_| {});

        {
            let mut guard = mgr.inner.lock().await;
            guard.state = UpdateState::UpToDate {
                current: "0.1.0".into(),
                checked_at: 100,
            };
        }
        let after_silent_err =
            check_for_updates_with_sink(&mgr, &endpoints, "0.1.0", None, true, Arc::clone(&sink))
                .await;
        assert!(matches!(after_silent_err, UpdateState::UpToDate { checked_at: 100, .. }));

        for protected in [
            UpdateState::Paused {
                version: "0.2.0".into(),
                downloaded: 128,
                total: Some(512),
                asset_name: "app.dmg".into(),
            },
            UpdateState::Ready {
                version: "0.2.0".into(),
                size: 512,
                notes: String::new(),
                pub_date: None,
                asset_name: "app.dmg".into(),
                release_url: String::new(),
            },
        ] {
            {
                let mut guard = mgr.inner.lock().await;
                guard.state = protected.clone();
            }
            let res = check_for_updates_with_sink(
                &mgr,
                &endpoints,
                "0.1.0",
                None,
                false,
                Arc::clone(&sink),
            )
            .await;
            assert_eq!(res, protected);
        }
    }

    #[tokio::test]
    async fn silent_check_does_not_clobber_concurrent_download() {
        let (asset_name, _) = test_archive_name_and_key();
        let payload = vec![b'C'; 32 * 1024];
        let payload_sha = sha256_hex(&payload);
        let asset_owned = asset_name.to_owned();
        let payload_clone = payload.clone();

        let slow_check = Arc::new(tokio::sync::Notify::new());
        let slow_check_wait = Arc::clone(&slow_check);
        let check_entered = Arc::new(tokio::sync::Notify::new());
        let check_entered_tx = Arc::clone(&check_entered);
        let req_count = Arc::new(AtomicU64::new(0));
        let req_count_h = Arc::clone(&req_count);

        let base_ref = Arc::new(Mutex::new(String::new()));
        let base_for_handler = Arc::clone(&base_ref);
        let sha_h = payload_sha.clone();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let base_for_handler = Arc::clone(&base_for_handler);
                let slow_check_wait = Arc::clone(&slow_check_wait);
                let check_entered_tx = Arc::clone(&check_entered_tx);
                let req_count_h = Arc::clone(&req_count_h);
                let asset_owned = asset_owned.clone();
                let payload_clone = payload_clone.clone();
                let sha_h = sha_h.clone();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let base = base_for_handler.lock().await.clone();
                    let (code, body) = if path == "/latest.json" {
                        let c = req_count_h.fetch_add(1, Ordering::SeqCst);
                        if c == 1 {
                            check_entered_tx.notify_one();
                            slow_check_wait.notified().await;
                            (200, br#"{"version":"0.1.0","platforms":{}}"#.to_vec())
                        } else {
                            (
                                200,
                                format!(
                                    r#"{{"version":"0.2.0","platforms":{{"darwin-aarch64":{{"url":"{base}/dl/{asset_owned}","sha256":"{sha_h}","size":{}}},"darwin-x86_64":{{"url":"{base}/dl/{asset_owned}","sha256":"{sha_h}","size":{}}},"windows-x86_64":{{"url":"{base}/dl/{asset_owned}","sha256":"{sha_h}","size":{}}}}}}}"#,
                                    payload_clone.len(),
                                    payload_clone.len(),
                                    payload_clone.len()
                                )
                                .into_bytes(),
                            )
                        }
                    } else if path == format!("/dl/{asset_owned}") {
                        (200, payload_clone)
                    } else {
                        (404, Vec::new())
                    };
                    let header = format!(
                        "HTTP/1.1 {code} OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = sock.write_all(header.as_bytes()).await;
                    let _ = sock.write_all(&body).await;
                });
            }
        });
        let base_url = format!("http://127.0.0.1:{}", addr.port());
        *base_ref.lock().await = base_url.clone();

        let temp_dir = std::env::temp_dir().join(format!(
            "tauri_kit_concurrent_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        let mgr = ManagerState::new(dummy_config());
        let endpoints = EndpointConfig {
            manifest_url: Some(format!("{base_url}/latest.json")),
            api_url: Some(format!("{base_url}/api/latest")),
            html_url: Some(format!("{base_url}/releases/latest")),
            allow_custom_origin: true,
        };
        let sink: StateSink = Arc::new(|_| {});

        let first = check_for_updates_with_sink(
            &mgr,
            &endpoints,
            "0.1.0",
            Some(&temp_dir),
            false,
            Arc::clone(&sink),
        )
        .await;
        assert!(matches!(first, UpdateState::Available { .. }));

        let mgr_bg = mgr.clone();
        let endpoints_bg = endpoints.clone();
        let sink_bg = Arc::clone(&sink);
        let dir_bg = temp_dir.clone();
        let silent_task = tokio::spawn(async move {
            check_for_updates_with_sink(
                &mgr_bg,
                &endpoints_bg,
                "0.1.0",
                Some(&dir_bg),
                true,
                sink_bg,
            )
            .await
        });

        check_entered.notified().await;
        start_download_with_sink(&mgr, &endpoints, temp_dir.clone(), Arc::clone(&sink))
            .await
            .unwrap();
        slow_check.notify_one();
        let _ = silent_task.await.unwrap();

        let snap = mgr.snapshot().await;
        assert!(
            matches!(snap, UpdateState::Downloading { .. } | UpdateState::Ready { .. }),
            "expected Downloading or Ready, got {snap:?}"
        );
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[tokio::test]
    async fn start_download_create_dir_error_preserves_available_state() {
        let mgr = ManagerState::new(dummy_config());
        let cand = UpdateCandidate {
            version: "0.2.0".into(),
            current: "0.1.0".into(),
            notes: String::new(),
            pub_date: None,
            asset_name: "App_0.2.0.dmg".into(),
            download_url: "https://github.com/Hxgh/tauri-kit/releases/download/v0.2.0/App_0.2.0.dmg".into(),
            sha256: "a".repeat(64),
            total: Some(1024),
            release_url: "https://github.com/Hxgh/tauri-kit/releases/latest".into(),
            kind: AssetKind::MacDmg,
        };
        {
            let mut guard = mgr.inner.lock().await;
            guard.state = available_state(&cand);
            guard.candidate = Some(cand);
        }
        let blocker = std::env::temp_dir().join(format!(
            "tauri_kit_file_blocker_{}",
            std::process::id()
        ));
        std::fs::write(&blocker, b"not a directory").unwrap();
        let res = start_download_with_sink(
            &mgr,
            &EndpointConfig::default(),
            blocker.clone(),
            Arc::new(|_| {}),
        )
        .await;
        assert!(res.is_err());
        assert!(matches!(mgr.snapshot().await, UpdateState::Available { .. }));
        let _ = std::fs::remove_file(&blocker);
    }

    #[test]
    fn signed_asset_selection_skips_unsigned_assets() {
        let (_, arch) = target_os_arch();
        #[cfg(target_os = "macos")]
        {
            let assets = vec![
                format!("App_0.2.0_{arch}-unsigned.app.tar.gz"),
                format!("App_0.2.0_{arch}.dmg"),
            ];
            let picked = select_ranked_asset(&assets, |s| s.as_str(), arch, Some(true));
            assert_eq!(picked.map(|(s, k)| (s.as_str(), k)), Some((assets[1].as_str(), AssetKind::MacDmg)));

            let picked_unsigned = select_ranked_asset(&assets, |s| s.as_str(), arch, Some(false));
            assert_eq!(
                picked_unsigned.map(|(s, k)| (s.as_str(), k)),
                Some((assets[0].as_str(), AssetKind::MacAppTarGz))
            );
        }
        #[cfg(windows)]
        {
            let assets = vec![format!("App_0.2.0_{arch}-setup.exe"), format!("App_0.2.0_{arch}.msi")];
            let picked = select_ranked_asset(&assets, |s| s.as_str(), arch, Some(true));
            assert!(picked.is_some());
        }
    }
}
