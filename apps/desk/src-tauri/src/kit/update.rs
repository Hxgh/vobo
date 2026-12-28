use crate::kit::update_verify::{
    MAX_SIGNATURE_BYTES, VerifyErr, VerifyMetaErr, VerifySpec, decode_minisign_pubkey,
    verify_file_sync, verify_signature_metadata,
};
use crate::kit::updater::{self, AssetKind};
use minisign_verify::PublicKey as MinisignPublicKey;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(any(target_os = "macos", test))]
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, Manager};
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex, watch};

pub const UPDATE_STATE_EVENT: &str = "kit-update-state";

#[derive(Clone, Debug)]
pub struct UpdateConfig {
    pub repo: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub bundle_name: &'static str,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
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
    pub signature: Option<String>,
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

const STAGE_DIR_PREFIX: &str = ".kit-stage-";
const RECOVERY_BACKUP_PREFIX: &str = ".kit-recovery-backup-";
const PRESERVE_BACKUP_MARKER: &str = ".kit-preserve-backup";
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
const STAGE_OWNER_MARKER: &str = ".kit-owner";

/// Optional host readiness check invoked before transitioning to `Installing`,
/// again on a worker thread before swapping bundles on macOS, and before
/// spawning the relaunch/installer helper and exiting. Keep it fast and
/// side-effect-free (e.g. inspect unsaved-draft or busy flags across windows).
pub type PreInstallCheck = Arc<dyn Fn(&AppHandle) -> Result<(), String> + Send + Sync>;

#[derive(Clone)]
pub struct ManagerState {
    config: UpdateConfig,
    inner: Arc<Mutex<Inner>>,
    op_lock: Arc<Mutex<()>>,
    before_install: Option<PreInstallCheck>,
    minisign_pubkey: Option<Arc<MinisignPublicKey>>,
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
            before_install: None,
            minisign_pubkey: None,
        }
    }

    #[allow(dead_code)]
    pub fn with_before_install(mut self, check: PreInstallCheck) -> Self {
        self.before_install = Some(check);
        self
    }

    /// Configures a Tauri-compatible Minisign public key (standard Base64 wrapping
    /// the 2-line Minisign `.pub` text). Empty or malformed keys return an error
    /// and never fall back to unsigned verification.
    #[allow(dead_code)]
    pub fn with_minisign_pubkey(mut self, pubkey_b64: &str) -> Result<Self, String> {
        let key = decode_minisign_pubkey(pubkey_b64)?;
        self.minisign_pubkey = Some(Arc::new(key));
        Ok(self)
    }

    fn pubkey(&self) -> Option<&MinisignPublicKey> {
        self.minisign_pubkey.as_deref()
    }

    pub async fn snapshot(&self) -> UpdateState {
        self.inner.lock().await.state.clone()
    }
}

/// Re-verifies the currently cached update artifact using the exact same pipeline
/// as `install_update` (non-empty check, declared size, SHA-256, and Minisign
/// signature + version/file binding when a public key is configured). Invalid
/// caches are removed fail-closed and transition manager state to a recoverable
/// `Error { stage: Download }` so callers can immediately re-download.
#[allow(dead_code)]
pub async fn verify_cached_artifact(mgr: &ManagerState, asset_name: &str) -> Result<u64, String> {
    let cached = {
        let guard = mgr.inner.lock().await;
        guard
            .cached
            .clone()
            .ok_or_else(|| "Missing cached installer path".to_owned())?
    };
    if cached.candidate.asset_name != asset_name {
        return Err(format!(
            "Cached update asset mismatch: expected {asset_name}, got {}",
            cached.candidate.asset_name
        ));
    }
    match verify_artifact(
        &cached.path,
        VerifySpec::for_candidate(&cached.candidate, mgr.pubkey()),
    )
    .await
    {
        Ok(size) => Ok(size),
        Err(err) => {
            let msg = err.into_message();
            let _ = invalidate_corrupt_cache_to_download_error(
                mgr,
                &cached.candidate,
                &cached.path,
                msg.clone(),
            )
            .await;
            Err(msg)
        }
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

fn is_disposable_staging_dir(path: &Path, name: &str) -> bool {
    if name.starts_with(RECOVERY_BACKUP_PREFIX)
        || name.starts_with("recovery-backup-")
        || name.starts_with("backup-failed-")
    {
        return false;
    }
    let is_stage = name.starts_with("stage-")
        || name.starts_with("staging-")
        || name.starts_with(STAGE_DIR_PREFIX);
    is_stage && !path.join(PRESERVE_BACKUP_MARKER).exists()
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn cleanup_owned_staging_dirs(install_parent: &Path, owner: &str) {
    let Ok(entries) = std::fs::read_dir(install_parent) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.starts_with(STAGE_DIR_PREFIX) || path.join(PRESERVE_BACKUP_MARKER).exists() {
            continue;
        }
        let Ok(recorded_owner) = std::fs::read_to_string(path.join(STAGE_OWNER_MARKER)) else {
            continue;
        };
        if recorded_owner.trim() == owner {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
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
        if path.is_dir() && is_disposable_staging_dir(&path, &name_str) {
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
        if matches!(guard.state, UpdateState::Checking)
            || is_protected_or_active_update_state(&guard.state)
        {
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

    let candidate = match resolve_candidate(
        &client,
        &mgr.config,
        mgr.pubkey(),
        endpoints,
        current_version,
        current,
    )
    .await
    {
        Ok(Some(c)) => c,
        Ok(None) => {
            let state = UpdateState::UpToDate {
                current: current_version.to_owned(),
                checked_at: now_unix_secs(),
            };
            let mut guard = mgr.inner.lock().await;
            if guard.state_rev != expected_rev || is_protected_or_active_update_state(&guard.state)
            {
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
        if let Ok(actual_size) = verify_artifact(
            &cached_path,
            VerifySpec::for_candidate(&candidate, mgr.pubkey()),
        )
        .await
        {
            let ready = ready_state(&candidate, actual_size);
            let mut guard = mgr.inner.lock().await;
            if guard.state_rev != expected_rev || is_protected_or_active_update_state(&guard.state)
            {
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
            | UpdateState::RestartRequired { .. }
            | UpdateState::Checking => return Ok(guard.state.clone()),
            _ => {}
        }
        let candidate = guard
            .candidate
            .clone()
            .ok_or_else(|| "No update candidate available; check for updates first".to_owned())?;

        let (final_path, part_path, meta_path) = part_paths(&dir, &candidate.asset_name);
        if let Ok(size) = verify_artifact(
            &final_path,
            VerifySpec::for_candidate(&candidate, mgr.pubkey()),
        )
        .await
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

struct PreparedInstall {
    already_swapped: bool,
    target_path: PathBuf,
    relaunch: Box<dyn FnOnce() -> Result<(), String> + Send>,
}

enum InstallErr {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    GuardRejected(String),
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PostInstallGuardOutcome {
    Proceed,
    DeferExitRestartRequired,
}

fn resolve_post_install_guard(
    guard_res: Result<(), String>,
    already_swapped: bool,
) -> Result<PostInstallGuardOutcome, String> {
    match guard_res {
        Ok(()) => Ok(PostInstallGuardOutcome::Proceed),
        Err(_) if already_swapped => Ok(PostInstallGuardOutcome::DeferExitRestartRequired),
        Err(msg) => Err(msg),
    }
}

pub async fn install_update(app: &AppHandle, mgr: &ManagerState) -> Result<UpdateState, String> {
    let _op = mgr.op_lock.lock().await;
    let cached = {
        let guard = mgr.inner.lock().await;
        match &guard.state {
            UpdateState::Installing { .. } => return Ok(guard.state.clone()),
            UpdateState::Ready { .. }
            | UpdateState::Error {
                stage: ErrorStage::Install,
                ..
            } => {}
            _ => return Err("No downloaded update is ready to install".to_owned()),
        }
        guard
            .cached
            .clone()
            .ok_or_else(|| "Missing cached installer path".to_owned())?
    };

    if let Some(check) = &mgr.before_install {
        check(app)?;
    }

    {
        let mut guard = mgr.inner.lock().await;
        guard.state_rev = guard.state_rev.wrapping_add(1);
        guard.state = UpdateState::Installing {
            version: cached.candidate.version.clone(),
        };
        let _ = app.emit(UPDATE_STATE_EVENT, &guard.state);
    }

    let archive_path = cached.path.clone();
    let actual_size = match verify_artifact(
        &archive_path,
        VerifySpec::for_candidate(&cached.candidate, mgr.pubkey()),
    )
    .await
    {
        Ok(size) => size,
        Err(err) => {
            let msg = err.into_message();
            let state = invalidate_corrupt_cache_to_download_error(
                mgr,
                &cached.candidate,
                &archive_path,
                msg.clone(),
            )
            .await;
            let _ = app.emit(UPDATE_STATE_EVENT, &state);
            return Err(msg);
        }
    };

    let config = mgr.config.clone();
    let cand_clone = cached.candidate.clone();
    let pre_install = mgr
        .before_install
        .as_ref()
        .map(|check| (Arc::clone(check), app.clone()));
    let install_res = tokio::task::spawn_blocking(move || {
        perform_platform_install(&config, &cand_clone, &archive_path, pre_install)
    })
    .await
    .map_err(|e| InstallErr::Failed(e.to_string()))
    .and_then(|r| r);

    match install_res {
        Ok(prepared) => {
            if let Some(check) = &mgr.before_install {
                match resolve_post_install_guard(check(app), prepared.already_swapped) {
                    Ok(PostInstallGuardOutcome::Proceed) => {}
                    Ok(PostInstallGuardOutcome::DeferExitRestartRequired) => {
                        let state = set_restart_required(app, mgr, &cached.candidate.version).await;
                        return Ok(state);
                    }
                    Err(msg) => {
                        restore_ready_state(app, mgr, &cached.candidate, actual_size).await;
                        return Err(msg);
                    }
                }
            }
            if let Err(err) = (prepared.relaunch)() {
                if prepared.already_swapped {
                    let _ = set_restart_required(app, mgr, &cached.candidate.version).await;
                    return Err(format!(
                        "Update {} was installed to {}, but automatic relaunch failed ({err}); please quit and reopen the app manually.",
                        cached.candidate.version,
                        prepared.target_path.display()
                    ));
                }
                return Err(set_install_error(app, mgr, &cached.candidate, err).await);
            }
            let state = set_restart_required(app, mgr, &cached.candidate.version).await;
            app.exit(0);
            Ok(state)
        }
        Err(InstallErr::GuardRejected(msg)) => {
            restore_ready_state(app, mgr, &cached.candidate, actual_size).await;
            Err(msg)
        }
        Err(InstallErr::Failed(err)) => {
            Err(set_install_error(app, mgr, &cached.candidate, err).await)
        }
    }
}

async fn restore_ready_state(
    app: &AppHandle,
    mgr: &ManagerState,
    cand: &UpdateCandidate,
    size: u64,
) {
    let ready = ready_state(cand, size);
    let mut guard = mgr.inner.lock().await;
    guard.state_rev = guard.state_rev.wrapping_add(1);
    guard.state = ready.clone();
    let _ = app.emit(UPDATE_STATE_EVENT, &ready);
}

async fn set_restart_required(app: &AppHandle, mgr: &ManagerState, version: &str) -> UpdateState {
    let state = UpdateState::RestartRequired {
        version: version.to_owned(),
    };
    {
        let mut guard = mgr.inner.lock().await;
        guard.state_rev = guard.state_rev.wrapping_add(1);
        guard.state = state.clone();
    }
    let _ = app.emit(UPDATE_STATE_EVENT, &state);
    state
}

async fn invalidate_corrupt_cache_to_download_error(
    mgr: &ManagerState,
    cand: &UpdateCandidate,
    archive_path: &Path,
    message: String,
) -> UpdateState {
    let _ = tokio::fs::remove_file(archive_path).await;
    let err = UpdateState::Error {
        stage: ErrorStage::Download,
        message,
        version: Some(cand.version.clone()),
        downloaded: Some(0),
        total: cand.total,
        asset_name: Some(cand.asset_name.clone()),
    };
    let mut guard = mgr.inner.lock().await;
    guard.cached = None;
    guard.state_rev = guard.state_rev.wrapping_add(1);
    guard.state = err.clone();
    err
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
        if let Ok(size) = verify_artifact(
            &part_path,
            VerifySpec::for_candidate(&candidate, mgr.pubkey()),
        )
        .await
        {
            if let Err(e) = tokio::fs::rename(&part_path, &final_path).await {
                finish_download_error(
                    &mgr,
                    download_gen,
                    format!("Failed finalizing update archive: {e}"),
                    &candidate,
                    downloaded,
                    candidate.total,
                    &sink,
                )
                .await;
                return;
            }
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

    match verify_artifact(
        &part_path,
        VerifySpec::for_candidate(&candidate, mgr.pubkey()),
    )
    .await
    {
        Ok(size) => {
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
        Err(VerifyErr::Invalid(msg)) => {
            let _ = tokio::fs::remove_file(&part_path).await;
            let _ = tokio::fs::remove_file(&meta_path).await;
            finish_download_error(&mgr, download_gen, msg, &candidate, 0, total, &sink).await;
        }
        Err(VerifyErr::Io(msg)) => {
            finish_download_error(
                &mgr,
                download_gen,
                msg,
                &candidate,
                downloaded,
                total,
                &sink,
            )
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

async fn read_bounded_bytes(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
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
    #[serde(default)]
    signature: Option<String>,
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

enum ResolveErr {
    Unavailable(String),
    MissingSignature(String),
    InvalidSignature(String),
}

impl From<VerifyMetaErr> for ResolveErr {
    fn from(err: VerifyMetaErr) -> Self {
        match err {
            VerifyMetaErr::MissingSignature(msg) => Self::MissingSignature(msg),
            VerifyMetaErr::InvalidSignature(msg) => Self::InvalidSignature(msg),
        }
    }
}

async fn resolve_candidate(
    client: &reqwest::Client,
    config: &UpdateConfig,
    pubkey: Option<&MinisignPublicKey>,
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

    let mut sig_err: Option<String> = None;

    // Layer 1: latest.json manifest
    match try_layer_manifest(
        client,
        config,
        pubkey,
        &manifest_url,
        &api_url,
        current_str,
        current,
        allow_custom,
        &custom,
    )
    .await
    {
        Ok(res) => return Ok(res),
        Err(ResolveErr::InvalidSignature(e)) => return Err(e),
        Err(ResolveErr::MissingSignature(e)) => sig_err = Some(e),
        Err(ResolveErr::Unavailable(_)) => {}
    }

    // Layer 2: GitHub REST API
    let mut api_err: Option<String> = None;
    match try_layer_api(
        client,
        config,
        pubkey,
        &api_url,
        current_str,
        current,
        allow_custom,
        &custom,
    )
    .await
    {
        Ok(res) => return Ok(res),
        Err(ResolveErr::InvalidSignature(e)) => return Err(e),
        Err(ResolveErr::MissingSignature(e)) => sig_err = Some(e),
        Err(ResolveErr::Unavailable(e)) => api_err = Some(e),
    }

    // Layer 3: GitHub HTML releases/latest + expanded_assets
    match try_layer_html(
        client,
        config,
        pubkey,
        &html_url,
        current_str,
        current,
        allow_custom,
        &custom,
    )
    .await
    {
        Ok(res) => Ok(res),
        Err(ResolveErr::InvalidSignature(e)) | Err(ResolveErr::MissingSignature(e)) => Err(e),
        Err(ResolveErr::Unavailable(html_err)) => Err(sig_err.or(api_err).unwrap_or(html_err)),
    }
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowsInstallChannel {
    Nsis,
    Msi,
    Unknown,
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
#[derive(Clone, Debug, Default)]
struct WindowsUninstallRecord {
    display_name: Option<String>,
    install_location: Option<String>,
    display_icon: Option<String>,
    uninstall_string: Option<String>,
    windows_installer: Option<u32>,
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn normalize_windows_path_for_match(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    let without_verbatim = trimmed
        .strip_prefix(r"\\?\UNC\")
        .map(|s| format!(r"\\{s}"))
        .or_else(|| trimmed.strip_prefix(r"\\?\").map(str::to_owned))
        .unwrap_or_else(|| trimmed.to_owned());
    let unified = without_verbatim.replace('/', "\\");
    let stripped = if unified.len() > 3 {
        unified.trim_end_matches('\\')
    } else {
        unified.as_str()
    };
    stripped.to_ascii_lowercase()
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn normalize_windows_icon_path(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_index = if let Some(after_quote) = trimmed.strip_prefix('"') {
        after_quote.split('"').next().unwrap_or("")
    } else if let Some((path, suffix)) = trimmed.rsplit_once(',') {
        let s = suffix.trim();
        if !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || c == '-') {
            path
        } else {
            trimmed
        }
    } else {
        trimmed
    };
    normalize_windows_path_for_match(without_index)
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn is_msi_uninstall_record(rec: &WindowsUninstallRecord) -> bool {
    rec.windows_installer == Some(1)
        || rec
            .uninstall_string
            .as_deref()
            .is_some_and(|s| s.to_ascii_lowercase().contains("msiexec"))
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn classify_windows_channel_from_signals(
    exe_path: &str,
    uninstall_exe_exists: bool,
    records: &[WindowsUninstallRecord],
) -> WindowsInstallChannel {
    let norm_exe = normalize_windows_path_for_match(exe_path);
    let norm_dir = norm_exe
        .rsplit_once('\\')
        .map(|(dir, _)| {
            if dir.len() == 2 && dir.as_bytes().get(1) == Some(&b':') {
                format!("{dir}\\")
            } else {
                dir.to_owned()
            }
        })
        .unwrap_or_default();
    let dir_name = norm_dir
        .trim_end_matches('\\')
        .rsplit('\\')
        .next()
        .unwrap_or("");

    let mut matched_msi = false;
    let mut matched_nsis = false;
    for rec in records {
        let loc_match = rec.install_location.as_deref().is_some_and(|loc| {
            !norm_dir.is_empty() && normalize_windows_path_for_match(loc) == norm_dir
        });
        let icon_match = rec.display_icon.as_deref().is_some_and(|icon| {
            !norm_exe.is_empty() && normalize_windows_icon_path(icon) == norm_exe
        });
        if loc_match || icon_match {
            if is_msi_uninstall_record(rec) {
                matched_msi = true;
            } else {
                matched_nsis = true;
            }
        }
    }
    match (matched_msi, matched_nsis) {
        (true, false) => return WindowsInstallChannel::Msi,
        (false, true) => return WindowsInstallChannel::Nsis,
        (true, true) => {
            return if uninstall_exe_exists {
                WindowsInstallChannel::Nsis
            } else {
                WindowsInstallChannel::Msi
            };
        }
        (false, false) => {}
    }

    if uninstall_exe_exists {
        return WindowsInstallChannel::Nsis;
    }

    if !dir_name.is_empty() && !matches!(dir_name, "app" | "bin" | "programs") {
        for rec in records {
            if is_msi_uninstall_record(rec)
                && rec
                    .display_name
                    .as_deref()
                    .is_some_and(|n| n.trim().to_ascii_lowercase() == dir_name)
            {
                return WindowsInstallChannel::Msi;
            }
        }
    }

    WindowsInstallChannel::Unknown
}

#[cfg(windows)]
fn detect_windows_install_channel() -> WindowsInstallChannel {
    use crate::kit::windows;

    let Ok(raw_exe) = std::env::current_exe() else {
        return WindowsInstallChannel::Unknown;
    };
    let clean_exe = windows::strip_verbatim_prefix(&raw_exe);
    let uninstall_exe_exists = clean_exe
        .parent()
        .is_some_and(|dir| dir.join("uninstall.exe").is_file());
    let records = read_windows_uninstall_records();
    classify_windows_channel_from_signals(
        &clean_exe.to_string_lossy(),
        uninstall_exe_exists,
        &records,
    )
}

#[cfg(windows)]
fn read_windows_uninstall_records() -> Vec<WindowsUninstallRecord> {
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY,
        REG_DWORD, REG_EXPAND_SZ, REG_SZ, RegCloseKey, RegEnumKeyExW, RegOpenKeyExW,
        RegQueryValueExW,
    };

    const ERROR_NO_MORE_ITEMS: u32 = 259;

    fn wide_nul(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    fn query_string(hkey: HKEY, name: &str) -> Option<String> {
        let val_name = wide_nul(name);
        let mut ty: u32 = 0;
        let mut bytes: u32 = 0;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                val_name.as_ptr(),
                std::ptr::null(),
                &mut ty,
                std::ptr::null_mut(),
                &mut bytes,
            )
        };
        if rc != 0 || (ty != REG_SZ && ty != REG_EXPAND_SZ) || bytes < 2 {
            return None;
        }
        let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
        let rc2 = unsafe {
            RegQueryValueExW(
                hkey,
                val_name.as_ptr(),
                std::ptr::null(),
                &mut ty,
                buf.as_mut_ptr() as *mut u8,
                &mut bytes,
            )
        };
        if rc2 != 0 || (ty != REG_SZ && ty != REG_EXPAND_SZ) {
            return None;
        }
        let words = (bytes as usize) / 2;
        let slice = &buf[..words.min(buf.len())];
        let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        Some(String::from_utf16_lossy(&slice[..end]))
    }

    fn query_dword(hkey: HKEY, name: &str) -> Option<u32> {
        let val_name = wide_nul(name);
        let mut ty: u32 = 0;
        let mut val: u32 = 0;
        let mut bytes: u32 = std::mem::size_of::<u32>() as u32;
        let rc = unsafe {
            RegQueryValueExW(
                hkey,
                val_name.as_ptr(),
                std::ptr::null(),
                &mut ty,
                (&mut val as *mut u32).cast::<u8>(),
                &mut bytes,
            )
        };
        (rc == 0 && ty == REG_DWORD && bytes == 4).then_some(val)
    }

    let roots = [
        (
            HKEY_CURRENT_USER,
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
            KEY_READ,
        ),
        (
            HKEY_LOCAL_MACHINE,
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
            KEY_READ | KEY_WOW64_64KEY,
        ),
        (
            HKEY_LOCAL_MACHINE,
            r"Software\Microsoft\Windows\CurrentVersion\Uninstall",
            KEY_READ | KEY_WOW64_32KEY,
        ),
    ];

    let mut out = Vec::new();
    for (root, subkey_str, flags) in roots {
        let subkey = wide_nul(subkey_str);
        let mut parent: HKEY = std::ptr::null_mut();
        if unsafe { RegOpenKeyExW(root, subkey.as_ptr(), 0, flags, &mut parent) } != 0
            || parent.is_null()
        {
            continue;
        }
        let mut idx: u32 = 0;
        let mut name_buf = vec![0u16; 260];
        loop {
            let mut name_len = name_buf.len() as u32;
            let rc = unsafe {
                RegEnumKeyExW(
                    parent,
                    idx,
                    name_buf.as_mut_ptr(),
                    &mut name_len,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                )
            };
            if rc == ERROR_NO_MORE_ITEMS {
                break;
            }
            idx = idx.saturating_add(1);
            if rc != 0 {
                continue;
            }
            let mut child_name = name_buf[..name_len as usize].to_vec();
            child_name.push(0);
            let mut child: HKEY = std::ptr::null_mut();
            if unsafe { RegOpenKeyExW(parent, child_name.as_ptr(), 0, flags, &mut child) } != 0
                || child.is_null()
            {
                continue;
            }
            let rec = WindowsUninstallRecord {
                display_name: query_string(child, "DisplayName"),
                install_location: query_string(child, "InstallLocation"),
                display_icon: query_string(child, "DisplayIcon"),
                uninstall_string: query_string(child, "UninstallString"),
                windows_installer: query_dword(child, "WindowsInstaller"),
            };
            unsafe { RegCloseKey(child) };
            if rec.install_location.is_some()
                || rec.display_icon.is_some()
                || rec.display_name.is_some()
            {
                out.push(rec);
            }
        }
        unsafe { RegCloseKey(parent) };
    }
    out
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn windows_manifest_keys_for_channel(
    arch: &str,
    channel: WindowsInstallChannel,
) -> &'static [&'static str] {
    match (arch, channel) {
        ("x86_64", WindowsInstallChannel::Nsis) => {
            &["windows-x86_64-nsis", "windows-x86_64", "win-x86_64"]
        }
        ("x86_64", WindowsInstallChannel::Msi) => &["windows-x86_64-msi", "win-x86_64-msi"],
        ("x86_64", WindowsInstallChannel::Unknown) => &[
            "windows-x86_64-nsis",
            "windows-x86_64",
            "win-x86_64",
            "windows-x86_64-msi",
            "win-x86_64-msi",
        ],
        ("aarch64", WindowsInstallChannel::Nsis) => {
            &["windows-aarch64-nsis", "windows-aarch64", "win-aarch64"]
        }
        ("aarch64", WindowsInstallChannel::Msi) => &["windows-aarch64-msi", "win-aarch64-msi"],
        ("aarch64", WindowsInstallChannel::Unknown) => &[
            "windows-aarch64-nsis",
            "windows-aarch64",
            "win-aarch64",
            "windows-aarch64-msi",
            "win-aarch64-msi",
        ],
        _ => &[],
    }
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn windows_kind_matches_channel(kind: AssetKind, channel: WindowsInstallChannel) -> bool {
    match channel {
        WindowsInstallChannel::Nsis => kind == AssetKind::WindowsNsis,
        WindowsInstallChannel::Msi => kind == AssetKind::WindowsMsi,
        WindowsInstallChannel::Unknown => {
            matches!(kind, AssetKind::WindowsNsis | AssetKind::WindowsMsi)
        }
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn current_windows_channel() -> WindowsInstallChannel {
    #[cfg(windows)]
    {
        static CHANNEL: std::sync::OnceLock<WindowsInstallChannel> = std::sync::OnceLock::new();
        *CHANNEL.get_or_init(detect_windows_install_channel)
    }
    #[cfg(not(windows))]
    {
        WindowsInstallChannel::Unknown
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
        windows_manifest_keys_for_channel("x86_64", current_windows_channel())
    }
    #[cfg(all(windows, target_arch = "aarch64"))]
    {
        let _ = prefer_signed;
        windows_manifest_keys_for_channel("aarch64", current_windows_channel())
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
        "windows" => windows_kind_matches_channel(kind, current_windows_channel()),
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

/// Returns `Some(true)` only when the running macOS bundle has a Developer ID
/// `TeamIdentifier`. Returns `Some(false)` for ad-hoc or unsigned bundles, and
/// `None` when not on macOS or when `codesign` cannot be executed.
///
/// Trust boundary: ad-hoc/unsigned clients (where `expected_team_id` is `None`
/// and no `TeamIdentifier` is present) only verify SHA-256 payload integrity
/// against HTTPS-fetched GitHub release metadata — NOT publisher identity.
fn current_bundle_is_signed() -> Option<bool> {
    #[cfg(target_os = "macos")]
    {
        let raw_exe = std::env::current_exe().ok()?;
        let exe = std::fs::canonicalize(&raw_exe).unwrap_or(raw_exe);
        let app = find_enclosing_app_bundle(&exe)?;
        match inspect_codesign_team_id(&app) {
            CodesignTeam::Signed(_) => Some(true),
            CodesignTeam::Unsigned => Some(false),
            CodesignTeam::Unavailable => None,
        }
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

#[cfg_attr(not(any(target_os = "macos", windows, test)), allow(dead_code))]
fn select_ranked_asset<'a, T>(
    items: &'a [T],
    name_of: impl Fn(&T) -> &str,
    arch: &str,
    prefer_signed: Option<bool>,
) -> Option<(&'a T, AssetKind)> {
    select_ranked_asset_with_filter(
        items,
        name_of,
        arch,
        prefer_signed,
        is_kind_supported_on_current_os,
    )
}

fn select_ranked_asset_with_filter<'a, T>(
    items: &'a [T],
    name_of: impl Fn(&T) -> &str,
    arch: &str,
    prefer_signed: Option<bool>,
    kind_allowed: impl Fn(AssetKind) -> bool,
) -> Option<(&'a T, AssetKind)> {
    let mut best: Option<((u8, u8, u8), &'a T, AssetKind)> = None;
    for item in items {
        let name = name_of(item);
        let Some(kind) = updater::classify_asset_name(name) else {
            continue;
        };
        if !kind_allowed(kind) {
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

async fn fetch_signature_asset(
    client: &reqwest::Client,
    sig_url: &str,
    allow_custom: bool,
    custom: &[String],
) -> Result<String, ResolveErr> {
    validate_url_origin(sig_url, allow_custom, custom).map_err(ResolveErr::InvalidSignature)?;
    let (resp, _) = get_following_allowed_redirects(client, sig_url, &[], allow_custom, custom)
        .await
        .map_err(ResolveErr::MissingSignature)?;
    if !resp.status().is_success() {
        return Err(ResolveErr::MissingSignature(format!(
            "Signature asset HTTP {}",
            resp.status().as_u16()
        )));
    }
    let text = read_bounded_text(resp, MAX_SIGNATURE_BYTES)
        .await
        .map_err(ResolveErr::InvalidSignature)?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(ResolveErr::InvalidSignature(
            "Signature asset is empty".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

#[allow(clippy::too_many_arguments)]
async fn try_layer_manifest(
    client: &reqwest::Client,
    config: &UpdateConfig,
    pubkey: Option<&MinisignPublicKey>,
    url: &str,
    api_url: &str,
    current_str: &str,
    current: [u64; 3],
    allow_custom: bool,
    custom: &[String],
) -> Result<Option<UpdateCandidate>, ResolveErr> {
    let (resp, _) = get_following_allowed_redirects(
        client,
        url,
        &[("Accept", "application/json")],
        allow_custom,
        custom,
    )
    .await
    .map_err(ResolveErr::Unavailable)?;
    if !resp.status().is_success() {
        return Err(ResolveErr::Unavailable(format!(
            "Manifest HTTP {}",
            resp.status().as_u16()
        )));
    }
    let bytes = read_bounded_bytes(resp, MAX_METADATA_BYTES)
        .await
        .map_err(ResolveErr::Unavailable)?;
    let manifest: ManifestJson = serde_json::from_slice(&bytes)
        .map_err(|e| ResolveErr::Unavailable(format!("Invalid manifest JSON: {e}")))?;
    let Some((ver, prerelease)) = updater::parse_semver(&manifest.version) else {
        return Err(ResolveErr::Unavailable(
            "Invalid manifest version".to_owned(),
        ));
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
        .ok_or_else(|| {
            ResolveErr::Unavailable("Manifest does not contain a matching platform".to_owned())
        })?;
    validate_url_origin(&entry.url, allow_custom, custom).map_err(ResolveErr::Unavailable)?;

    let clean_ver = manifest.version.trim_start_matches(['v', 'V']).to_owned();
    let signature = entry
        .signature
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    verify_signature_metadata(pubkey, signature.as_deref(), &clean_ver, &asset_name)?;

    let sha256 = if let Some(s) = entry
        .sha256
        .as_deref()
        .and_then(updater::parse_sha256_digest)
    {
        s
    } else {
        let sums_url = derive_manifest_checksums_url(url, &entry.url).ok_or_else(|| {
            ResolveErr::Unavailable(
                "Manifest missing SHA-256 and release SHA256SUMS.txt URL could not be derived"
                    .to_owned(),
            )
        })?;
        validate_url_origin(&sums_url, allow_custom, custom).map_err(ResolveErr::Unavailable)?;
        let (sresp, _) =
            get_following_allowed_redirects(client, &sums_url, &[], allow_custom, custom)
                .await
                .map_err(ResolveErr::Unavailable)?;
        if !sresp.status().is_success() {
            return Err(ResolveErr::Unavailable(
                "Manifest missing SHA-256 and SHA256SUMS.txt unavailable".to_owned(),
            ));
        }
        let body = read_bounded_text(sresp, MAX_CHECKSUMS_BYTES)
            .await
            .map_err(ResolveErr::Unavailable)?;
        updater::parse_sha256_sums(&body, &asset_name).ok_or_else(|| {
            ResolveErr::Unavailable("SHA256SUMS.txt missing asset checksum".to_owned())
        })?
    };

    let notes = fetch_multi_version_notes(client, api_url, current, ver, allow_custom, custom)
        .await
        .unwrap_or_else(|| updater::clean_release_notes(manifest.notes.as_deref().unwrap_or("")));

    Ok(Some(UpdateCandidate {
        version: clean_ver,
        current: current_str.to_owned(),
        notes,
        pub_date: manifest.pub_date,
        asset_name,
        download_url: entry.url.clone(),
        sha256,
        total: entry.size,
        release_url: format!("https://github.com/{}/releases/latest", config.repo),
        kind,
        signature,
    }))
}

#[allow(clippy::too_many_arguments)]
async fn try_layer_api(
    client: &reqwest::Client,
    config: &UpdateConfig,
    pubkey: Option<&MinisignPublicKey>,
    url: &str,
    current_str: &str,
    current: [u64; 3],
    allow_custom: bool,
    custom: &[String],
) -> Result<Option<UpdateCandidate>, ResolveErr> {
    let (resp, _) = get_following_allowed_redirects(
        client,
        url,
        &[("Accept", "application/vnd.github+json")],
        allow_custom,
        custom,
    )
    .await
    .map_err(ResolveErr::Unavailable)?;
    if !resp.status().is_success() {
        return Err(ResolveErr::Unavailable(format!(
            "GitHub API HTTP {}",
            resp.status().as_u16()
        )));
    }
    let bytes = read_bounded_bytes(resp, MAX_METADATA_BYTES)
        .await
        .map_err(ResolveErr::Unavailable)?;
    let rel: GithubReleaseApi = serde_json::from_slice(&bytes)
        .map_err(|e| ResolveErr::Unavailable(format!("Invalid GitHub API JSON: {e}")))?;
    if rel.draft || rel.prerelease {
        return Ok(None);
    }
    let Some((ver, is_pre)) = updater::parse_semver(&rel.tag_name) else {
        return Err(ResolveErr::Unavailable(
            "Invalid release tag version".to_owned(),
        ));
    };
    if !updater::candidate(current, ver, is_pre, true) {
        return Ok(None);
    }

    let (_, arch) = target_os_arch();
    let prefer_signed = requires_signed_bundle(config);
    let (chosen, kind) = select_ranked_asset(&rel.assets, |a| a.name.as_str(), arch, prefer_signed)
        .ok_or_else(|| {
            ResolveErr::Unavailable("No matching release asset for current platform".to_owned())
        })?;
    validate_url_origin(&chosen.browser_download_url, allow_custom, custom)
        .map_err(ResolveErr::Unavailable)?;

    let clean_ver = rel.tag_name.trim_start_matches(['v', 'V']).to_owned();
    let signature = if pubkey.is_some() {
        let sig_name = format!("{}.sig", chosen.name);
        let sig_asset = rel
            .assets
            .iter()
            .find(|a| a.name == sig_name)
            .ok_or_else(|| {
                ResolveErr::MissingSignature(format!("Release lacks signature asset {sig_name}"))
            })?;
        let sig_text = fetch_signature_asset(
            client,
            &sig_asset.browser_download_url,
            allow_custom,
            custom,
        )
        .await?;
        verify_signature_metadata(pubkey, Some(&sig_text), &clean_ver, &chosen.name)?;
        Some(sig_text)
    } else {
        None
    };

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
            .ok_or_else(|| ResolveErr::Unavailable("Release lacks SHA256SUMS.txt".to_owned()))?;
        validate_url_origin(&sums_asset.browser_download_url, allow_custom, custom)
            .map_err(ResolveErr::Unavailable)?;
        let (sresp, _) = get_following_allowed_redirects(
            client,
            &sums_asset.browser_download_url,
            &[],
            allow_custom,
            custom,
        )
        .await
        .map_err(ResolveErr::Unavailable)?;
        if !sresp.status().is_success() {
            return Err(ResolveErr::Unavailable(format!(
                "Failed fetching SHA256SUMS.txt: HTTP {}",
                sresp.status().as_u16()
            )));
        }
        let body = read_bounded_text(sresp, MAX_CHECKSUMS_BYTES)
            .await
            .map_err(ResolveErr::Unavailable)?;
        updater::parse_sha256_sums(&body, &chosen.name).ok_or_else(|| {
            ResolveErr::Unavailable(format!(
                "SHA256SUMS.txt has no checksum for {}",
                chosen.name
            ))
        })?
    };

    let notes = fetch_multi_version_notes(client, url, current, ver, allow_custom, custom)
        .await
        .unwrap_or_else(|| updater::clean_release_notes(rel.body.as_deref().unwrap_or("")));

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
        signature,
    }))
}

#[allow(clippy::too_many_arguments)]
async fn try_layer_html(
    client: &reqwest::Client,
    config: &UpdateConfig,
    pubkey: Option<&MinisignPublicKey>,
    url: &str,
    current_str: &str,
    current: [u64; 3],
    allow_custom: bool,
    custom: &[String],
) -> Result<Option<UpdateCandidate>, ResolveErr> {
    let (resp, final_url) = get_following_allowed_redirects(
        client,
        url,
        &[("Accept", "text/html")],
        allow_custom,
        custom,
    )
    .await
    .map_err(ResolveErr::Unavailable)?;
    if !resp.status().is_success() {
        return Err(ResolveErr::Unavailable(format!(
            "GitHub HTML HTTP {}",
            resp.status().as_u16()
        )));
    }
    let html_body = read_bounded_text(resp, MAX_METADATA_BYTES)
        .await
        .map_err(ResolveErr::Unavailable)?;
    let tag = extract_tag_from_url(&final_url)
        .or_else(|| extract_tag_from_html(&html_body))
        .ok_or_else(|| {
            ResolveErr::Unavailable("Unable to determine latest release tag".to_owned())
        })?;
    let Some((ver, is_pre)) = updater::parse_semver(&tag) else {
        return Err(ResolveErr::Unavailable(
            "Invalid release tag in HTML fallback".to_owned(),
        ));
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
    .await
    .map_err(ResolveErr::Unavailable)?;
    let assets_html = if eresp.status().is_success() {
        read_bounded_text(eresp, MAX_METADATA_BYTES)
            .await
            .map_err(ResolveErr::Unavailable)?
    } else {
        html_body
    };

    let links = extract_download_links(&assets_html, origin, &tag);
    let (_, arch) = target_os_arch();
    let prefer_signed = requires_signed_bundle(config);
    let ((chosen_name, chosen_url), kind) =
        select_ranked_asset(&links, |(name, _)| name.as_str(), arch, prefer_signed).ok_or_else(
            || ResolveErr::Unavailable("No matching download link in HTML fallback".to_owned()),
        )?;
    let chosen_name = chosen_name.clone();
    let chosen_url = chosen_url.clone();
    validate_url_origin(&chosen_url, allow_custom, custom).map_err(ResolveErr::Unavailable)?;

    let clean_ver = tag.trim_start_matches(['v', 'V']).to_owned();
    let signature = if pubkey.is_some() {
        let sig_name = format!("{chosen_name}.sig");
        let (_, sig_url) = links
            .iter()
            .find(|(name, _)| *name == sig_name)
            .ok_or_else(|| {
                ResolveErr::MissingSignature(format!("HTML release lacks {sig_name}"))
            })?;
        let sig_text = fetch_signature_asset(client, sig_url, allow_custom, custom).await?;
        verify_signature_metadata(pubkey, Some(&sig_text), &clean_ver, &chosen_name)?;
        Some(sig_text)
    } else {
        None
    };

    let (_, sums_url) = links
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("SHA256SUMS.txt"))
        .ok_or_else(|| ResolveErr::Unavailable("HTML release lacks SHA256SUMS.txt".to_owned()))?;
    validate_url_origin(sums_url, allow_custom, custom).map_err(ResolveErr::Unavailable)?;
    let (sresp, _) = get_following_allowed_redirects(client, sums_url, &[], allow_custom, custom)
        .await
        .map_err(ResolveErr::Unavailable)?;
    if !sresp.status().is_success() {
        return Err(ResolveErr::Unavailable(format!(
            "SHA256SUMS.txt HTTP {}",
            sresp.status().as_u16()
        )));
    }
    let sums_text = read_bounded_text(sresp, MAX_CHECKSUMS_BYTES)
        .await
        .map_err(ResolveErr::Unavailable)?;
    let sha256 = updater::parse_sha256_sums(&sums_text, &chosen_name)
        .ok_or_else(|| ResolveErr::Unavailable(format!("Checksum missing for {chosen_name}")))?;

    Ok(Some(UpdateCandidate {
        version: clean_ver,
        current: current_str.to_owned(),
        notes,
        pub_date: None,
        asset_name: chosen_name,
        download_url: chosen_url,
        sha256,
        total: None,
        release_url: final_url,
        kind,
        signature,
    }))
}

fn derive_manifest_checksums_url(manifest_url: &str, asset_url: &str) -> Option<String> {
    let clean_asset = asset_url.split(['?', '#']).next().unwrap_or(asset_url);
    if let Some((base_dir, _)) = clean_asset
        .contains("/releases/download/")
        .then(|| clean_asset.rsplit_once('/'))
        .flatten()
    {
        return Some(format!("{base_dir}/SHA256SUMS.txt"));
    }
    let clean_manifest = manifest_url
        .split(['?', '#'])
        .next()
        .unwrap_or(manifest_url);
    let scheme_end = clean_manifest.find("://")?;
    let path_start = clean_manifest[scheme_end + 3..].find('/')?;
    let base_dir = clean_manifest.rsplit_once('/').map(|(b, _)| b)?;
    if base_dir.len() < scheme_end + 3 + path_start {
        return None;
    }
    Some(format!("{base_dir}/SHA256SUMS.txt"))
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

impl<'a> VerifySpec<'a> {
    fn for_candidate(cand: &'a UpdateCandidate, pubkey: Option<&'a MinisignPublicKey>) -> Self {
        Self {
            expected_sha256: &cand.sha256,
            expected_size: cand.total,
            pubkey,
            signature: cand.signature.as_deref(),
            expected_version: &cand.version,
            expected_asset_name: &cand.asset_name,
        }
    }
}

async fn verify_artifact(path: &Path, spec: VerifySpec<'_>) -> Result<u64, VerifyErr> {
    let path = path.to_owned();
    let expected_sha256 = spec.expected_sha256.to_owned();
    let expected_size = spec.expected_size;
    let pubkey = spec.pubkey.cloned();
    let signature = spec.signature.map(str::to_owned);
    let expected_version = spec.expected_version.to_owned();
    let expected_asset_name = spec.expected_asset_name.to_owned();
    tokio::task::spawn_blocking(move || {
        verify_file_sync(
            &path,
            VerifySpec {
                expected_sha256: &expected_sha256,
                expected_size,
                pubkey: pubkey.as_ref(),
                signature: signature.as_deref(),
                expected_version: &expected_version,
                expected_asset_name: &expected_asset_name,
            },
        )
    })
    .await
    .map_err(|e| VerifyErr::Io(format!("Update verification task failed: {e}")))?
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(target_os = "macos")]
fn next_prefixed_dir(base_parent: &Path, prefix: &str) -> Result<PathBuf, String> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = base_parent.join(format!("{prefix}{pid}-{seq}"));
        match std::fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Failed creating directory {}: {e}", dir.display())),
        }
    }
    Err(format!(
        "Failed allocating unique directory under {}",
        base_parent.display()
    ))
}

#[cfg(target_os = "macos")]
fn next_staging_dir(base_parent: &Path) -> Result<PathBuf, String> {
    next_prefixed_dir(base_parent, STAGE_DIR_PREFIX)
}

#[cfg(target_os = "macos")]
fn preserve_failed_backup(stage: &Path, install_parent: &Path, backup_app: &Path) -> PathBuf {
    let _ = std::fs::write(
        stage.join(PRESERVE_BACKUP_MARKER),
        b"preserved after update rollback failure\n",
    );
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let pid = std::process::id();
    for _ in 0..64 {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let recovery_dir = install_parent.join(format!("{RECOVERY_BACKUP_PREFIX}{pid}-{seq}"));
        if recovery_dir.exists() {
            continue;
        }
        if std::fs::rename(stage, &recovery_dir).is_ok() {
            if let Ok(rel) = backup_app.strip_prefix(stage) {
                return recovery_dir.join(rel);
            }
            return recovery_dir;
        }
        break;
    }
    backup_app.to_path_buf()
}

#[cfg(target_os = "macos")]
struct DirCleanup(Option<PathBuf>);

#[cfg(target_os = "macos")]
impl DirCleanup {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

#[cfg(target_os = "macos")]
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
    pre_install: Option<(PreInstallCheck, AppHandle)>,
) -> Result<PreparedInstall, InstallErr> {
    #[cfg(target_os = "macos")]
    {
        install_macos(config, candidate, archive_path, pre_install)
    }
    #[cfg(windows)]
    {
        let _ = (config, pre_install);
        install_windows(candidate, archive_path).map_err(InstallErr::Failed)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (config, candidate, archive_path, pre_install);
        Err(InstallErr::Failed(
            "In-place updates are only implemented on macOS and Windows".to_owned(),
        ))
    }
}

#[cfg(any(target_os = "macos", windows))]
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
fn macos_relaunch_script() -> &'static str {
    "i=0; while kill -0 \"$1\" 2>/dev/null && [ \"$i\" -lt 100 ]; do i=$((i+1)); sleep 0.05; done; sleep 0.1; err=$(/usr/bin/open -n \"$2\" 2>&1); rc=$?; if [ \"$rc\" -ne 0 ]; then sleep 0.5; err2=$(/usr/bin/open -n \"$2\" 2>&1); rc=$?; if [ \"$rc\" -ne 0 ]; then if [ -n \"$3\" ]; then printf '%s open -n failed (rc=%s): %s | retry: %s\\n' \"$(date -u +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || echo unknown)\" \"$rc\" \"$err\" \"$err2\" > \"$3\" 2>/dev/null || true; fi; exit \"$rc\"; fi; fi"
}

#[cfg(target_os = "macos")]
fn install_macos(
    config: &UpdateConfig,
    candidate: &UpdateCandidate,
    archive_path: &Path,
    pre_install: Option<(PreInstallCheck, AppHandle)>,
) -> Result<PreparedInstall, InstallErr> {
    use std::os::unix::process::CommandExt;

    let raw_exe = std::env::current_exe().map_err(|e| InstallErr::Failed(e.to_string()))?;
    let exe = std::fs::canonicalize(&raw_exe).unwrap_or(raw_exe);
    let current_app = find_enclosing_app_bundle(&exe).ok_or_else(|| {
        InstallErr::Failed(
            "Current process is not running inside an installed .app bundle".to_owned(),
        )
    })?;
    let raw_app_str = current_app.to_string_lossy();
    if raw_app_str.contains("/Volumes/") || raw_app_str.contains("/AppTranslocation/") {
        return Err(InstallErr::Failed(
            "Cannot replace read-only or translocated .app bundle".to_owned(),
        ));
    }
    let install_parent = current_app.parent().ok_or_else(|| {
        InstallErr::Failed("Current .app bundle has no parent directory".to_owned())
    })?;
    verify_dir_writable(install_parent).map_err(InstallErr::Failed)?;

    let stage_owner = config.bundle_id.unwrap_or(config.bundle_name);
    cleanup_owned_staging_dirs(install_parent, stage_owner);

    // Stage next to current_app so swap stays on the same volume and avoids EXDEV.
    let stage = next_staging_dir(install_parent).map_err(InstallErr::Failed)?;
    let _ = std::fs::write(stage.join(STAGE_OWNER_MARKER), stage_owner);
    let mut cleanup = DirCleanup(Some(stage.clone()));
    let unpack = stage.join("unpack");
    std::fs::create_dir_all(&unpack).map_err(|e| InstallErr::Failed(e.to_string()))?;

    match candidate.kind {
        AssetKind::MacAppTarGz => {
            let status = std::process::Command::new("/usr/bin/tar")
                .args(["-xzf"])
                .arg(archive_path)
                .args(["-C"])
                .arg(&unpack)
                .status()
                .map_err(|e| InstallErr::Failed(format!("Failed spawning tar: {e}")))?;
            if !status.success() {
                return Err(InstallErr::Failed(format!(
                    "tar extract failed ({:?})",
                    status.code()
                )));
            }
        }
        AssetKind::MacDmg => {
            let mnt = stage.join("mnt");
            std::fs::create_dir_all(&mnt).map_err(|e| InstallErr::Failed(e.to_string()))?;
            let attach = std::process::Command::new("/usr/bin/hdiutil")
                .args(["attach", "-nobrowse", "-readonly", "-mountpoint"])
                .arg(&mnt)
                .arg(archive_path)
                .output()
                .map_err(|e| InstallErr::Failed(format!("Failed attaching DMG: {e}")))?;
            if !attach.status.success() {
                return Err(InstallErr::Failed(
                    String::from_utf8_lossy(&attach.stderr).trim().to_owned(),
                ));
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
            copy_res.map_err(InstallErr::Failed)?;
        }
        _ => {
            return Err(InstallErr::Failed(
                "Unsupported macOS bundle kind".to_owned(),
            ));
        }
    }

    let staged_app =
        find_app_bundle_in_dir(&unpack, config.bundle_name).map_err(InstallErr::Failed)?;
    verify_staged_mac_bundle(config, candidate, &current_app, &staged_app)
        .map_err(InstallErr::Failed)?;

    if let Some((ref check, ref app)) = pre_install {
        check(app).map_err(InstallErr::GuardRejected)?;
    }

    let backup_dir = stage.join("backup");
    std::fs::create_dir_all(&backup_dir).map_err(|e| InstallErr::Failed(e.to_string()))?;
    let backup_app = backup_dir.join(
        current_app
            .file_name()
            .unwrap_or_else(|| std::ffi::OsStr::new(config.bundle_name)),
    );
    if let Err(err) = swap_app_bundle_atomically(&staged_app, &current_app, &backup_app) {
        if !current_app.exists() && backup_app.exists() {
            let preserved = preserve_failed_backup(&stage, install_parent, &backup_app);
            cleanup.disarm();
            return Err(InstallErr::Failed(format!(
                "{err}; recovery backup preserved at {}",
                preserved.display()
            )));
        }
        return Err(InstallErr::Failed(err));
    }

    let pid = std::process::id().to_string();
    let relaunch_log = archive_path.parent().map(|d| d.join("relaunch-error.log"));
    let relaunch_target = current_app.clone();
    Ok(PreparedInstall {
        already_swapped: true,
        target_path: current_app,
        relaunch: Box::new(move || {
            if !relaunch_target.exists() {
                return Err(format!(
                    "Updated app bundle not found at {}",
                    relaunch_target.display()
                ));
            }
            if let Some(ref log) = relaunch_log {
                let _ = std::fs::remove_file(log);
            }
            let log_arg = relaunch_log
                .as_deref()
                .map(|p| p.as_os_str())
                .unwrap_or_else(|| std::ffi::OsStr::new(""));
            let mut cmd = std::process::Command::new("/bin/sh");
            cmd.args(["-c", macos_relaunch_script(), "kit-relaunch", &pid])
                .arg(&relaunch_target)
                .arg(log_arg)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            cmd.process_group(0);
            cmd.spawn()
                .map(|_| ())
                .map_err(|e| format!("Failed spawning macOS relaunch helper: {e}"))
        }),
    })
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
enum CodesignTeam {
    Signed(String),
    Unsigned,
    Unavailable,
}

#[cfg(target_os = "macos")]
fn inspect_codesign_team_id(app_dir: &Path) -> CodesignTeam {
    let Ok(out) = std::process::Command::new("/usr/bin/codesign")
        .args(["-dvv"])
        .arg(app_dir)
        .output()
    else {
        return CodesignTeam::Unavailable;
    };
    let stderr = String::from_utf8_lossy(&out.stderr);
    for line in stderr.lines() {
        if let Some(team) = line.strip_prefix("TeamIdentifier=") {
            let trimmed = team.trim();
            if !trimmed.is_empty() && trimmed != "not set" {
                return CodesignTeam::Signed(trimmed.to_owned());
            }
        }
    }
    if out.status.success() || stderr.to_ascii_lowercase().contains("not signed") {
        CodesignTeam::Unsigned
    } else {
        CodesignTeam::Unavailable
    }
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

    // Always verify macOS bundle code signature integrity (including ad-hoc bundles)
    // BEFORE clearing com.apple.quarantine. Publisher identity is authenticated via
    // Minisign (when configured via with_minisign_pubkey) and/or TeamIdentifier below.
    let expected_team = match config.expected_team_id {
        Some(t) => Some(t.to_owned()),
        None => match inspect_codesign_team_id(current_app) {
            CodesignTeam::Signed(t) => Some(t),
            CodesignTeam::Unsigned => None,
            CodesignTeam::Unavailable => {
                return Err(
                    "Unable to inspect current .app code signature; refusing unverified replacement"
                        .to_owned(),
                );
            }
        },
    };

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

    if let Some(team) = expected_team {
        let staged_team = match inspect_codesign_team_id(staged_app) {
            CodesignTeam::Signed(t) => t,
            CodesignTeam::Unsigned => {
                return Err("Updated .app is not signed with a TeamIdentifier".to_owned());
            }
            CodesignTeam::Unavailable => {
                return Err("Unable to inspect updated .app TeamIdentifier".to_owned());
            }
        };
        if staged_team != team {
            return Err(format!(
                "Updated .app TeamIdentifier mismatch: expected {team}, got {staged_team}"
            ));
        }
    }

    let _ = std::process::Command::new("/usr/bin/xattr")
        .args(["-dr", "com.apple.quarantine"])
        .arg(staged_app)
        .status();
    Ok(())
}

#[cfg(target_os = "macos")]
fn try_atomic_swap_macos(staged: &Path, target: &Path) -> Result<bool, String> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    const RENAME_SWAP: std::ffi::c_uint = 0x0000_0002;
    const ERR_NOT_SUP: i32 = 45;
    const ERR_NO_SYS: i32 = 78;
    const ERR_OP_NOT_SUP: i32 = 102;
    unsafe extern "C" {
        fn renamex_np(
            from: *const std::ffi::c_char,
            to: *const std::ffi::c_char,
            flags: std::ffi::c_uint,
        ) -> std::ffi::c_int;
    }

    let from = CString::new(staged.as_os_str().as_bytes())
        .map_err(|e| format!("Invalid staged bundle path: {e}"))?;
    let to = CString::new(target.as_os_str().as_bytes())
        .map_err(|e| format!("Invalid target bundle path: {e}"))?;
    let rc = unsafe { renamex_np(from.as_ptr(), to.as_ptr(), RENAME_SWAP) };
    if rc == 0 {
        return Ok(true);
    }
    let err = std::io::Error::last_os_error();
    if matches!(
        err.raw_os_error(),
        Some(ERR_NOT_SUP | ERR_NO_SYS | ERR_OP_NOT_SUP)
    ) {
        return Ok(false);
    }
    Err(format!("Failed atomically swapping app bundle: {err}"))
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn swap_via_backup_rename<F>(
    staged: &Path,
    target: &Path,
    backup: &Path,
    mut rename_fn: F,
) -> Result<(), String>
where
    F: FnMut(&Path, &Path) -> std::io::Result<()>,
{
    if target.exists() {
        rename_fn(target, backup)
            .map_err(|e| format!("Failed moving current bundle to backup: {e}"))?;
    }
    if let Err(err) = rename_fn(staged, target) {
        let rb_res = backup.exists().then(|| rename_fn(backup, target));
        if let Some(Err(rb_err)) = rb_res {
            return Err(format!(
                "Failed installing updated bundle ({err}); rollback also failed ({rb_err})"
            ));
        }
        return Err(format!("Failed installing updated bundle: {err}"));
    }
    Ok(())
}

#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn swap_app_bundle_atomically(staged: &Path, target: &Path, backup: &Path) -> Result<(), String> {
    if !staged.exists() {
        return Err(format!("Staged bundle not found: {}", staged.display()));
    }
    if target.exists() {
        #[cfg(target_os = "macos")]
        if try_atomic_swap_macos(staged, target)? {
            // Best-effort move so callers inspecting `backup` see the displaced bundle;
            // the new bundle is already atomically live at `target`.
            let _ = std::fs::rename(staged, backup);
            return Ok(());
        }
    }
    swap_via_backup_rename(staged, target, backup, |src, dst| std::fs::rename(src, dst))
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn build_windows_update_script() -> &'static str {
    // Pure ASCII and free of double quotes: all paths (including spaces and CJK characters)
    // are passed via UTF-16 environment variables to avoid Windows PowerShell 5.1 `-Command`
    // trailing-argument binding bugs and command-line quoting hazards.
    r#"$ErrorActionPreference = 'Stop'
$pidToWait = [int]$env:KIT_UPDATE_PID
$installer = $env:KIT_UPDATE_INSTALLER
$relaunch = $env:KIT_UPDATE_RELAUNCH
$installDir = $env:KIT_UPDATE_INSTALL_DIR
$kind = $env:KIT_UPDATE_KIND
$elevate = $env:KIT_UPDATE_ELEVATE -eq '1'
$logPath = $env:KIT_UPDATE_LOG
$expectedSha = $env:KIT_UPDATE_SHA256
function Write-KitLog([string]$msg) {
  if ($logPath) {
    try {
      $line = (Get-Date -Format 'o') + ' ' + $msg + [Environment]::NewLine
      [System.IO.File]::WriteAllText($logPath, $line, [System.Text.Encoding]::UTF8)
    } catch {}
  }
}
function Invoke-KitRelaunch {
  if ($relaunch -and (Test-Path -LiteralPath $relaunch)) {
    try { Start-Process -FilePath $relaunch } catch {
      Write-KitLog ('Relaunch failed: ' + $_.Exception.Message)
      return $false
    }
  }
  return $true
}
if ($logPath -and (Test-Path -LiteralPath $logPath)) {
  try { Remove-Item -LiteralPath $logPath -Force } catch {}
}
$waited = 0
while (Get-Process -Id $pidToWait -ErrorAction SilentlyContinue) {
  if ($waited -ge 150) {
    Write-KitLog ('Timed out waiting for process ' + $pidToWait + ' to exit')
    exit 1
  }
  Start-Sleep -Milliseconds 200
  $waited++
}
Start-Sleep -Milliseconds 300
if (-not (Test-Path -LiteralPath $installer)) {
  Write-KitLog ('Installer not found: ' + $installer)
  $null = Invoke-KitRelaunch
  exit 1
}
if (-not $expectedSha) {
  Write-KitLog 'Missing expected SHA-256 for installer'
  $null = Invoke-KitRelaunch
  exit 1
}
try {
  $actualSha = (Get-FileHash -LiteralPath $installer -Algorithm SHA256).Hash.ToLowerInvariant()
} catch {
  Write-KitLog ('Failed hashing installer: ' + $_.Exception.Message)
  $null = Invoke-KitRelaunch
  exit 1
}
if ($actualSha -ne $expectedSha.ToLowerInvariant()) {
  Write-KitLog ('Installer SHA-256 mismatch before launch: expected ' + $expectedSha + ', got ' + $actualSha)
  $null = Invoke-KitRelaunch
  exit 1
}
try {
  if ($kind -eq 'msi') {
    $q = [char]34
    $msiArgs = '/i ' + $q + $installer + $q + ' /qn /norestart'
    if ($elevate) {
      $proc = Start-Process -FilePath 'msiexec.exe' -ArgumentList $msiArgs -Verb RunAs -Wait -PassThru
    } else {
      $proc = Start-Process -FilePath 'msiexec.exe' -ArgumentList $msiArgs -Wait -PassThru
      if ($proc -and $null -ne $proc.ExitCode -and [int]$proc.ExitCode -eq 1925) {
        $proc = Start-Process -FilePath 'msiexec.exe' -ArgumentList $msiArgs -Verb RunAs -Wait -PassThru
      }
    }
  } else {
    $dirArg = $installDir.TrimEnd('\')
    if ($dirArg.Length -eq 2 -and $dirArg[1] -eq ':') { $dirArg = $dirArg + '\' }
    $nsisArgs = '/S /D=' + $dirArg
    $proc = Start-Process -FilePath $installer -ArgumentList $nsisArgs -Wait -PassThru
  }
} catch {
  Write-KitLog ('Installer launch failed: ' + $_.Exception.Message)
  $null = Invoke-KitRelaunch
  exit 1
}
if (-not $proc -or $null -eq $proc.ExitCode) {
  Write-KitLog 'Installer process handle or exit code was null'
  $null = Invoke-KitRelaunch
  exit 1
}
$code = [int]$proc.ExitCode
if ($code -eq 0 -or ($kind -eq 'msi' -and $code -eq 3010)) {
  if ($code -eq 3010) {
    Write-KitLog 'MSI update installed (exit 3010: reboot required)'
  }
  if (-not (Invoke-KitRelaunch)) { exit 1 }
  exit 0
}
if ($kind -eq 'msi' -and $code -eq 1641) {
  Write-KitLog 'MSI update installed (exit 1641: reboot initiated)'
  exit 0
}
Write-KitLog ('Installer failed with exit code ' + $code)
$null = Invoke-KitRelaunch
exit $code"#
}

#[cfg_attr(not(any(windows, test)), allow(dead_code))]
#[allow(clippy::too_many_arguments)]
fn windows_update_helper_env(
    pid: u32,
    installer: &Path,
    relaunch_exe: &Path,
    install_dir: &Path,
    is_msi: bool,
    elevate: bool,
    log_path: &Path,
    expected_sha256: &str,
) -> [(&'static str, String); 8] {
    [
        ("KIT_UPDATE_PID", pid.to_string()),
        (
            "KIT_UPDATE_INSTALLER",
            installer.to_string_lossy().into_owned(),
        ),
        (
            "KIT_UPDATE_RELAUNCH",
            relaunch_exe.to_string_lossy().into_owned(),
        ),
        (
            "KIT_UPDATE_INSTALL_DIR",
            install_dir.to_string_lossy().into_owned(),
        ),
        (
            "KIT_UPDATE_KIND",
            if is_msi { "msi" } else { "nsis" }.to_owned(),
        ),
        (
            "KIT_UPDATE_ELEVATE",
            if elevate { "1" } else { "0" }.to_owned(),
        ),
        ("KIT_UPDATE_LOG", log_path.to_string_lossy().into_owned()),
        ("KIT_UPDATE_SHA256", expected_sha256.to_owned()),
    ]
}

#[cfg(windows)]
fn install_windows(
    candidate: &UpdateCandidate,
    archive_path: &Path,
) -> Result<PreparedInstall, String> {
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
    let channel = current_windows_channel();
    if !windows_kind_matches_channel(candidate.kind, channel) {
        return Err(format!(
            "Refusing mismatched Windows installer channel ({channel:?}) for asset {}",
            candidate.asset_name
        ));
    }
    let clean_archive = windows::strip_verbatim_prefix(archive_path);
    let log_path = clean_archive
        .parent()
        .unwrap_or(&install_dir)
        .join("windows-update-helper.log");
    let pid = std::process::id();
    let is_msi = candidate.kind == AssetKind::WindowsMsi;
    let elevate = is_msi && verify_dir_writable(&install_dir).is_err();
    let target_path = current_exe.clone();
    let env_vars = windows_update_helper_env(
        pid,
        &clean_archive,
        &current_exe,
        &install_dir,
        is_msi,
        elevate,
        &log_path,
        &candidate.sha256,
    );

    Ok(PreparedInstall {
        already_swapped: false,
        target_path,
        relaunch: Box::new(move || {
            let mut cmd = std::process::Command::new("powershell.exe");
            cmd.args([
                "-NoProfile",
                "-NonInteractive",
                "-WindowStyle",
                "Hidden",
                "-Command",
                build_windows_update_script(),
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(0x0800_0000);
            for (k, v) in env_vars {
                cmd.env(k, v);
            }
            cmd.spawn()
                .map(|_| ())
                .map_err(|e| format!("Failed spawning Windows update helper: {e}"))
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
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

    const TEST_MINISIGN_PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDRBNEEwRjhENzVBMkY3MjUKUldRbDk2SjFqUTlLU3BmRkplNHpqT2VxM094b3Q2WVQ4VS9pRitKK3VTQ09VRzNDNUhSZ2lnbW4K";
    const WRONG_MINISIGN_PUBKEY: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IDREOUQ3RDA0MTM1QTJDOTMKUldTVExGb1RCSDJkVFl3SUZ4Ty9xSS9oNklyaXB6WGNUSjdUdU1LY3M2WnNzaXM3azNMclNEL0MK";
    const TEST_SIG_OLD_VERSION: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRbDk2SjFqUTlLU3FLV2NpcFZyZXhLdWtqNDcya0ZjdXQ2WklMSXgyYjR6aEpxcmJlVEFucXkyVktPZHcrdUhXaVRmWldId1BUNmFidG5lRWMzNG1LNGZ1UERhUjZ5T0FJPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MTk2NTEyCWZpbGU6VGF1cmlLaXRfMC4yLjBfYWFyY2g2NC5hcHAudGFyLmd6CXZlcnNpb246MC4xLjAKYmlPYWFVOVJLcUFGYk9kTWZoWVMybmFuY29yMExDU1dCR3NnZ1B2eDl0VURkM0pJY0VmamFuVTErcmNLUG05Rm1KWXpJWktncjV2OFJyc3AvRVN1QkE9PQo=";
    const TEST_SIG_WRONG_FILE: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRbDk2SjFqUTlLU2hWSElFaGoxZzNmRzc4a1pGbEZMTVNSQU1GK1BCalVSKzNzcnlCalZHUVZPZUFuYmhudjdhS3RzWkJQSkFMK2FidVI4QkhnNkJ6dW9kdlV0emNyWmdjPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MTk2NTEzCWZpbGU6T3RoZXJfMC4yLjBfYWFyY2g2NC5hcHAudGFyLmd6CXZlcnNpb246MC4yLjAKOVVLUXlEbjNsRVdxZDZJSW9mZGZJUU9jaEtmYjhFdDc5V0VGMUl0RGtKbWMxN3JLWlp5SE91MVlkVVFGdUNralR0VENuRW1IdHhKS3BiOVUvM3lFRFE9PQo=";

    fn test_sig_t(asset_name: &str) -> &'static str {
        match asset_name {
            "TauriKit_0.2.0_aarch64.app.tar.gz" => {
                "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRbDk2SjFqUTlLU2w0L3RTcW1oYWZnWnRlV1V6c2xkN1JncGh6eUFGMS85YzRkcVdvMzRwbGFITm05VUxJVzgzUzlwK2U3aTlYT0Iwb3E1QmVRZjRwNmZ4UU10T2g1T3dvPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MTk2NTA1CWZpbGU6VGF1cmlLaXRfMC4yLjBfYWFyY2g2NC5hcHAudGFyLmd6CXZlcnNpb246MC4yLjAKTlh5UGlGNkpRSzNMQXZtZHZmdUNJM05LdkxPUlRnZit5bUJ5VnFEYm8yWXVBeGRpWkMrRFljMmY0KzIxbUFRNHlJMnluMWlDQlROZDFMYndvbDlnQ2c9PQo="
            }
            "TauriKit_0.2.0_x86_64.app.tar.gz" => {
                "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRbDk2SjFqUTlLU3RyU0xObSs3ZXFyTzl2VzJNYzJ3TTkwVjZUQlU1bUd5M3VOK1lXM2Fhem1IV1F3WlBQWEVYbzVLZVhPV0o5UWNQRlpkYlE0clN5TGxhRFRzYjEwN1E0PQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MTk2NTA2CWZpbGU6VGF1cmlLaXRfMC4yLjBfeDg2XzY0LmFwcC50YXIuZ3oJdmVyc2lvbjowLjIuMApqZmxMYnpLdXU4WlZNdVYxK0FkUG1QTzlsSTc3WFlNd2UxdysrQ1M1Y3NXN1dBUGJ3N2xvWWZtYlhOVVBaL3hvd1dZYWVDdXlrQTIyRFlaczJmWTZCUT09Cg=="
            }
            "TauriKit_0.2.0_x64-setup.exe" => {
                "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRbDk2SjFqUTlLU2paeW1SaGM0bXFwcUdYSm1FQkVLbXRFQTY1MkZsTWdpMUN2TFBORnBRakQ4UTBndlBQV2NuWkh5SHU5NDNjUHhiaXZrenVnR0Jrend5NDA4ZzZENGdjPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MTk2NTA2CWZpbGU6VGF1cmlLaXRfMC4yLjBfeDY0LXNldHVwLmV4ZQl2ZXJzaW9uOjAuMi4wCmgwalBXcVJxM0VUWXVkaXJoS01yQ1hvSVF6eTJxYXo4bEFqZFUzd0JqbVBmczhBSmlxM0pyNkZBZ21WWnh1N1BSYzljV2E2dnVNOFVGa21sS09zQkNBPT0K"
            }
            "TauriKit_0.2.0_arm64-setup.exe" => {
                "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRbDk2SjFqUTlLU2hMTEF2eHJGNWp2SXdYQmd5cGJjeDg0b3RidXdGdU5XM0ZxZXp6KzFBMWdXa1A4dWU2OXdqT0o1bXRWUW1mZ1hJSFU4Qm1abFRSODgrREtuZjdIU0FrPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MTk2NTA2CWZpbGU6VGF1cmlLaXRfMC4yLjBfYXJtNjQtc2V0dXAuZXhlCXZlcnNpb246MC4yLjAKcy83V3A4R1pJTm44N0pwNlQ0TVp4aUxaNlNYeVRXNGNBaTluWExaU1RMRmVTclh4YllzODFCbXdCWURHbW9iY3JCMnlVaktGbzlIb0RucjlzTTNmQlE9PQo="
            }
            other => panic!("unexpected test asset {other}"),
        }
    }

    fn test_sig_h(asset_name: &str) -> &'static str {
        match asset_name {
            "TauriKit_0.2.0_aarch64.app.tar.gz" => {
                "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRbDk2SjFqUTlLU3QrUUFSWTk0aW5ENm53Wk5PeE9ZNnpLR3VLakFLdDl6TEVkVFZmN3JPaVdpVG5ua2huVWJGZXYxVUc4alJFYmlEdmVPcFRKeXhhdWpiNURuYnFnTHdJPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MTk2NTA3CWZpbGU6VGF1cmlLaXRfMC4yLjBfYWFyY2g2NC5hcHAudGFyLmd6CXZlcnNpb246MC4yLjAKbnhQRFFadFE5OE93L25SQmt6ZFh5UXVjWjBBVmlIZS9zWXVhYnhtK1JLazBDWUVHVDBnakEwd0g0cnJzbHVHOXB1THJSYXk1bnF3Z080dHdaUEVTQnc9PQo="
            }
            "TauriKit_0.2.0_x86_64.app.tar.gz" => {
                "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRbDk2SjFqUTlLU3VPd0hMakRCQ1NQU01NWXdza1JHOUNXQTBVcW0xQVNNb0lnOUlabnVIeERiRnhiZHFBZHdXdWIrZFhQb3N2UmlQQ2ZWaE4wMkdxcVZJaW81c2pwSWd3PQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MTk2NTA3CWZpbGU6VGF1cmlLaXRfMC4yLjBfeDg2XzY0LmFwcC50YXIuZ3oJdmVyc2lvbjowLjIuMApHQ2FocWRIUGx3ekt6dDlyYVlqTCtlT3VPT3ZSMDNCUTZVbFpyUGNFenRBQjRWSldPQzlGQjVrbEtNMXMyVDFXdHU0RVFSQ0xwek1rdEtES0hPcTZDdz09Cg=="
            }
            "TauriKit_0.2.0_x64-setup.exe" => {
                "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRbDk2SjFqUTlLU25saldGZUVkMkR2V0hINUNHYUwrcmZ5QmZSY3dRSDV6cXM2K3lzMm1mU1FQVjFXaG44anVpY0N6bUowNytFVmw1ZmlZQ2xVY3lOc1BZTFF6ZFlBblE4PQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MTk2NTA4CWZpbGU6VGF1cmlLaXRfMC4yLjBfeDY0LXNldHVwLmV4ZQl2ZXJzaW9uOjAuMi4wCmZMZUF6SGgwY0g3b2p3M01xZTc1L0FKSkdKeWRheDFuVGxmQVhvNThmOEFtck42OERhSU1pQ2pPdFdVQkN4S3hSU0diV2xxTWJpUFBUWVRJQ0RXSEJBPT0K"
            }
            "TauriKit_0.2.0_arm64-setup.exe" => {
                "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRbDk2SjFqUTlLU21vWC9nNVVBM2p0aStienJJN0JtTzBXL1dpOHdmZlVxS3lMZmcyRUtYM0xpVC9HKzJZZHNCMGFrMllHbTlKRjBtR1REZW5NVWpENTV3czNvUEtvendJPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MTk2NTA4CWZpbGU6VGF1cmlLaXRfMC4yLjBfYXJtNjQtc2V0dXAuZXhlCXZlcnNpb246MC4yLjAKVXcwN3R4L3RRK1BVMTFZUm9YcktKdC9SUjM2UzdzVldmVHpFaHUreHpOUndWNWU2YW1lYnZJZDNoWDZ5R3h5aVFtZWxaeDcrNEpOTndpRzVuR2d4Q0E9PQo="
            }
            other => panic!("unexpected test asset {other}"),
        }
    }

    fn test_sig_c(asset_name: &str) -> &'static str {
        match asset_name {
            "TauriKit_0.2.0_aarch64.app.tar.gz" => {
                "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRbDk2SjFqUTlLU2lYakh3dG5JS2NOTDd5SUNsNkd4Nm0rM1hyenRxVUhFUFAzNXJEU1Ird0xtaWVLMnpOdll3TmJVQkNpdFhFQ0xxc2p5bEFtd3V3anB3TGFhNVVOd2c4PQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MTk2NTA5CWZpbGU6VGF1cmlLaXRfMC4yLjBfYWFyY2g2NC5hcHAudGFyLmd6CXZlcnNpb246MC4yLjAKajdBUEhVTk04dDlhMmNDdm1uME51VmV1WDA5UkFRRkdIR0VIRVM4L1U1MlFiZGYrWTRwdW01czlCZHZJQWQ4bnhvSFRZUE9OaVBxZ1JYWlNadTQyQXc9PQo="
            }
            "TauriKit_0.2.0_x86_64.app.tar.gz" => {
                "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRbDk2SjFqUTlLU2oxZERYTnBqbmNKV2hZK1ZDQkdzMjBTYzZxSktidWFaRWwzaUlvcGZjUWh5MjFUMUtQK1FXTzhGdWc2L29wQW1Wc0tFTEhwUmlBaVpQWWZaTDQ1RWc0PQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MTk2NTA5CWZpbGU6VGF1cmlLaXRfMC4yLjBfeDg2XzY0LmFwcC50YXIuZ3oJdmVyc2lvbjowLjIuMAoybHhaMmZmL3poN1FjY2l2QXhKY1MyWGV5M0xDTG8wM25XWUw3czNlelk1a1Y4VnVGVXpuQzhxVjRmYlJNQWFHUDFkWEF2c3RPeElwRE9abXZ6V21EUT09Cg=="
            }
            "TauriKit_0.2.0_x64-setup.exe" => {
                "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRbDk2SjFqUTlLU3NkTk9TUUFSb3lWUXY0eVFIS1lvcW5oNzBOV1hCUEtEaEYvTis3Unpqalc5Y0U3dlNKbGJNbGdHVTRHVzN5TkM3NGwvdXVmbWhYdmFsU0tiMXl6VmdZPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MTk2NTEwCWZpbGU6VGF1cmlLaXRfMC4yLjBfeDY0LXNldHVwLmV4ZQl2ZXJzaW9uOjAuMi4wClc0UG9JSkRkVnNLUnJIZFZ6Smw5SGxjYm9ZM2cyYWtGVGJKOUFleDlacllFN1RUaDFubkRVcFU1ODc0U1hsWDVMMWRLUTRHR2czQmVsSkFSd0RHZURBPT0K"
            }
            "TauriKit_0.2.0_arm64-setup.exe" => {
                "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRbDk2SjFqUTlLU2k0WkR6YmZ0WXlrRTZOTnEzRnUxYVZYWkUwQTAvR2hlUk52b21ZODJRSjIydHVyUXpHakJMZ2dCWUhNR1RaVk1waHlZRXdKSWJrd21pWWIyQ3dXdUE0PQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MTk2NTEwCWZpbGU6VGF1cmlLaXRfMC4yLjBfYXJtNjQtc2V0dXAuZXhlCXZlcnNpb246MC4yLjAKYk1hV3p2TjMyeEUrVFA3NUNVWDdmdm5hTXUvSm1lbG8xMzdYUW5YczZCUTkxcFNCVlJZQi8vSXNpRXJucnFjUHVlRnJjN0dsUUltT1djeUJ2dHhCQ1E9PQo="
            }
            other => panic!("unexpected test asset {other}"),
        }
    }

    fn test_sig_r(asset_name: &str) -> &'static str {
        match asset_name {
            "TauriKit_0.2.0_aarch64.app.tar.gz" => {
                "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRbDk2SjFqUTlLU21ubFArYlFTbmhsZXNhU21hcURJeVdvQVZDdkt6WG9hckJPM1RUQU1aSk95VVR2cytQOFk2U2lmc0p0VE1Nd2w3aFB3OVI2MUZVTW02WGlGdkpMYmdBPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MTk2NTExCWZpbGU6VGF1cmlLaXRfMC4yLjBfYWFyY2g2NC5hcHAudGFyLmd6CXZlcnNpb246MC4yLjAKcGVWRUdHdk1hcFV0VmtzNnAyNGJUMG1tZmpsYTA2NXFaWFdoWHpFcTdCK3E4d1Z0THdQZFV1S2lIc1l1dkRPRldvRHNnN1grSUFVcVN5UGdDN1huQWc9PQo="
            }
            "TauriKit_0.2.0_x86_64.app.tar.gz" => {
                "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRbDk2SjFqUTlLU2tuTnhhZGVhVSt5YkR6b21jT2FLRmlwOWN2M3lUTEN2N0VVeXMzVjN5NTRmblhRQUJsUUxwcTdoYys1MGFYc0MwdG9ZWG9oU1J6cVZ0YVNmYTVvRWdVPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MTk2NTExCWZpbGU6VGF1cmlLaXRfMC4yLjBfeDg2XzY0LmFwcC50YXIuZ3oJdmVyc2lvbjowLjIuMApYUVl0aHBhU3V4SjMzV2lja0RwK1A1VzB5Tm41MzNjdENpRTkxWjJsOTRXTVlIcDNKNlgxWCtMNW1sdUkzNExlWW1hZFFpaDRDUzBrUGorV1Q0cTFBdz09Cg=="
            }
            "TauriKit_0.2.0_x64-setup.exe" => {
                "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRbDk2SjFqUTlLU3YxQnE4WXErSWgxWmNNdUlBdjNFYkRLU0lTMUthTzRTY3NhUE9Va3pUb09DeUxIbFUyNFhPR3JlZjdQckdZVm9PeEVyM2pxK2t0cWR5THNwNzBnOHdzPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MTk2NTEyCWZpbGU6VGF1cmlLaXRfMC4yLjBfeDY0LXNldHVwLmV4ZQl2ZXJzaW9uOjAuMi4wCmxZZ0RkREMzdDVPdWJLLys2dkFwVnlIc3pEVDc0MkhPL0pReHlQVnlna2kraEh5bE40eWcxY1UwOG5wbENEajNZbk5FMnJWRGk4bzFZdUJEQWhQNEFBPT0K"
            }
            "TauriKit_0.2.0_arm64-setup.exe" => {
                "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVRbDk2SjFqUTlLU2pyU0Rtc2tRNktiYUZlWlNCYWlub2NQdkdyaldwZForelBIeGJLdnBlZVVuUjFVR21ReTBEVVBycnV3T0FLUFpQNGlic3JqS3J3eXFXdDJWMkpXNXdVPQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk4MTk2NTEyCWZpbGU6VGF1cmlLaXRfMC4yLjBfYXJtNjQtc2V0dXAuZXhlCXZlcnNpb246MC4yLjAKc0g1NVJRblhrQTRpejlYMGVlZURYQmRiNEZKQmlnQkVobUljK09iaGdTZ1A0Ny82akZ6TUFXVzZhWWVLYzlJNWRnU2dTR1FwNU9lTVJ0YUd5VDBOREE9PQo="
            }
            other => panic!("unexpected test asset {other}"),
        }
    }

    fn signed_mgr() -> ManagerState {
        ManagerState::new(dummy_config())
            .with_minisign_pubkey(TEST_MINISIGN_PUBKEY)
            .unwrap()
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
                    r#"{{"tag_name":"v0.2.0","prerelease":false,"draft":false,"body":"Notes\n\n**Full Changelog**: x","assets":[{{"name":"{asset_name_owned}","browser_download_url":"{base}/dl/{asset_name_owned}","size":{},"digest":"sha256:{payload_sha_handler}"}},{{"name":"{asset_name_owned}.sig","browser_download_url":"{base}/dl/{asset_name_owned}.sig"}}]}}"#,
                    full_payload.len()
                );
                return (
                    200,
                    vec![("Content-Type", "application/json".into())],
                    body.into_bytes(),
                );
            }
            if path == format!("/dl/{asset_name_owned}.sig") {
                return (
                    200,
                    vec![("Content-Type", "text/plain".into())],
                    test_sig_t(&asset_name_owned).as_bytes().to_vec(),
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

        let mgr = signed_mgr();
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
        let staged = root.join("staged.app");
        let missing_staged = root.join("missing.app");
        std::fs::create_dir_all(&current).unwrap();
        std::fs::create_dir_all(&staged).unwrap();
        std::fs::write(current.join("marker.txt"), "v1").unwrap();
        std::fs::write(staged.join("marker.txt"), "v2").unwrap();

        // 1. Missing staged bundle fails before touching current
        let res = swap_app_bundle_atomically(&missing_staged, &current, &backup);
        assert!(res.is_err());
        assert_eq!(
            std::fs::read_to_string(current.join("marker.txt")).unwrap(),
            "v1"
        );

        // 2. Real backup move succeeds, staged->target fails, rollback restores current v1
        let mut step = 0usize;
        let res = swap_via_backup_rename(&staged, &current, &backup, |src, dst| {
            step += 1;
            if step == 2 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "simulated rename failure",
                ));
            }
            std::fs::rename(src, dst)
        });
        assert!(res.is_err());
        assert!(!res.unwrap_err().contains("rollback also failed"));
        assert_eq!(
            std::fs::read_to_string(current.join("marker.txt")).unwrap(),
            "v1"
        );
        assert!(!backup.exists());

        // 3. Real backup move succeeds, staged->target AND backup->target rollback both fail
        let mut step2 = 0usize;
        let res2 = swap_via_backup_rename(&staged, &current, &backup, |src, dst| {
            step2 += 1;
            if step2 >= 2 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "simulated double failure",
                ));
            }
            std::fs::rename(src, dst)
        });
        let err2 = res2.unwrap_err();
        assert!(err2.contains("rollback also failed"), "got {err2}");
        assert!(!current.exists());
        assert_eq!(
            std::fs::read_to_string(backup.join("marker.txt")).unwrap(),
            "v1"
        );

        // 4. Restore current and verify happy-path swap puts v2 in place and v1 in backup
        std::fs::rename(&backup, &current).unwrap();
        swap_app_bundle_atomically(&staged, &current, &backup).unwrap();
        assert_eq!(
            std::fs::read_to_string(current.join("marker.txt")).unwrap(),
            "v2"
        );
        assert_eq!(
            std::fs::read_to_string(backup.join("marker.txt")).unwrap(),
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
                    r#"<ul><li><a href="/Hxgh/tauri-kit/releases/download/v0.2.0/{asset_owned}">asset</a></li><li><a href="/Hxgh/tauri-kit/releases/download/v0.2.0/{asset_owned}.sig">sig</a></li><li><a href="/Hxgh/tauri-kit/releases/download/v0.2.0/SHA256SUMS.txt">sums</a></li></ul>"#
                );
                return (200, vec![("Content-Type", "text/html".into())], html.into_bytes());
            }
            if path == format!("/Hxgh/tauri-kit/releases/download/v0.2.0/{asset_owned}.sig") {
                return (
                    200,
                    vec![("Content-Type", "text/plain".into())],
                    test_sig_h(&asset_owned).as_bytes().to_vec(),
                );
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

        let mgr = signed_mgr();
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
        assert!(matches!(
            after_silent_err,
            UpdateState::UpToDate {
                checked_at: 100,
                ..
            }
        ));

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
                            let sig_c = test_sig_c(&asset_owned);
                            (
                                200,
                                format!(
                                    r#"{{"version":"0.2.0","platforms":{{"darwin-aarch64":{{"url":"{base}/dl/{asset_owned}","sha256":"{sha_h}","size":{},"signature":"{sig_c}"}},"darwin-x86_64":{{"url":"{base}/dl/{asset_owned}","sha256":"{sha_h}","size":{},"signature":"{sig_c}"}},"windows-x86_64":{{"url":"{base}/dl/{asset_owned}","sha256":"{sha_h}","size":{},"signature":"{sig_c}"}},"windows-aarch64":{{"url":"{base}/dl/{asset_owned}","sha256":"{sha_h}","size":{},"signature":"{sig_c}"}}}}}}"#,
                                    payload_clone.len(),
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

        let temp_dir =
            std::env::temp_dir().join(format!("tauri_kit_concurrent_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();

        let mgr = signed_mgr();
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
            matches!(
                snap,
                UpdateState::Downloading { .. } | UpdateState::Ready { .. }
            ),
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
            download_url:
                "https://github.com/Hxgh/tauri-kit/releases/download/v0.2.0/App_0.2.0.dmg".into(),
            sha256: "a".repeat(64),
            total: Some(1024),
            release_url: "https://github.com/Hxgh/tauri-kit/releases/latest".into(),
            kind: AssetKind::MacDmg,
            signature: None,
        };
        {
            let mut guard = mgr.inner.lock().await;
            guard.state = available_state(&cand);
            guard.candidate = Some(cand);
        }
        let blocker =
            std::env::temp_dir().join(format!("tauri_kit_file_blocker_{}", std::process::id()));
        std::fs::write(&blocker, b"not a directory").unwrap();
        let res = start_download_with_sink(
            &mgr,
            &EndpointConfig::default(),
            blocker.clone(),
            Arc::new(|_| {}),
        )
        .await;
        assert!(res.is_err());
        assert!(matches!(
            mgr.snapshot().await,
            UpdateState::Available { .. }
        ));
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
            assert_eq!(
                picked.map(|(s, k)| (s.as_str(), k)),
                Some((assets[1].as_str(), AssetKind::MacDmg))
            );

            let picked_unsigned = select_ranked_asset(&assets, |s| s.as_str(), arch, Some(false));
            assert_eq!(
                picked_unsigned.map(|(s, k)| (s.as_str(), k)),
                Some((assets[0].as_str(), AssetKind::MacAppTarGz))
            );
        }
        #[cfg(windows)]
        {
            let assets = vec![
                format!("App_0.2.0_{arch}-setup.exe"),
                format!("App_0.2.0_{arch}.msi"),
            ];
            let picked = select_ranked_asset(&assets, |s| s.as_str(), arch, Some(true));
            assert!(picked.is_some());
        }
    }

    #[test]
    fn windows_channel_classification_and_manifest_keys() {
        let msi_rec = WindowsUninstallRecord {
            display_name: Some("Demo App".into()),
            install_location: Some(r"C:\Program Files\Demo App\".into()),
            display_icon: None,
            uninstall_string: Some(r"MsiExec.exe /X{1234}".into()),
            windows_installer: Some(1),
        };
        let nsis_rec = WindowsUninstallRecord {
            display_name: Some("Demo App".into()),
            install_location: None,
            display_icon: Some(r#""C:\TestData\Demo App\demo.exe",0"#.into()),
            uninstall_string: Some(r#""C:\TestData\Demo App\uninstall.exe""#.into()),
            windows_installer: None,
        };
        assert_eq!(
            classify_windows_channel_from_signals(
                r"\\?\C:\Program Files\Demo App\demo.exe",
                false,
                std::slice::from_ref(&msi_rec),
            ),
            WindowsInstallChannel::Msi
        );
        assert_eq!(
            classify_windows_channel_from_signals(
                r"C:\TestData\Demo App\demo.exe",
                false,
                std::slice::from_ref(&nsis_rec),
            ),
            WindowsInstallChannel::Nsis
        );
        assert_eq!(
            classify_windows_channel_from_signals(r"C:\TestData\Demo App\demo.exe", true, &[],),
            WindowsInstallChannel::Nsis
        );
        let msi_name_only = WindowsUninstallRecord {
            display_name: Some("Demo App".into()),
            install_location: None,
            display_icon: None,
            uninstall_string: Some("msiexec /i {ABCD}".into()),
            windows_installer: None,
        };
        assert_eq!(
            classify_windows_channel_from_signals(
                r"C:\Program Files\Demo App\demo.exe",
                false,
                &[msi_name_only],
            ),
            WindowsInstallChannel::Msi
        );
        // Conflicting records in the same directory break ties via uninstall.exe presence
        let conflict_nsis = WindowsUninstallRecord {
            install_location: Some(r"C:\Program Files\Demo App".into()),
            uninstall_string: Some(r"C:\Program Files\Demo App\uninstall.exe".into()),
            ..Default::default()
        };
        assert_eq!(
            classify_windows_channel_from_signals(
                r"C:\Program Files\Demo App\demo.exe",
                false,
                &[conflict_nsis.clone(), msi_rec.clone()],
            ),
            WindowsInstallChannel::Msi
        );
        assert_eq!(
            classify_windows_channel_from_signals(
                r"C:\Program Files\Demo App\demo.exe",
                true,
                &[msi_rec, conflict_nsis],
            ),
            WindowsInstallChannel::Nsis
        );
        assert_eq!(
            classify_windows_channel_from_signals(r"D:\Portable\demo.exe", false, &[]),
            WindowsInstallChannel::Unknown
        );

        let msi_keys = windows_manifest_keys_for_channel("x86_64", WindowsInstallChannel::Msi);
        assert!(msi_keys.contains(&"windows-x86_64-msi"));
        assert!(!msi_keys.contains(&"windows-x86_64"));
        assert!(!msi_keys.contains(&"windows-x86_64-nsis"));
        assert!(!windows_kind_matches_channel(
            AssetKind::WindowsNsis,
            WindowsInstallChannel::Msi
        ));
        assert!(windows_kind_matches_channel(
            AssetKind::WindowsMsi,
            WindowsInstallChannel::Msi
        ));
        assert!(windows_kind_matches_channel(
            AssetKind::WindowsNsis,
            WindowsInstallChannel::Nsis
        ));
        assert!(!windows_kind_matches_channel(
            AssetKind::WindowsMsi,
            WindowsInstallChannel::Nsis
        ));
    }

    #[test]
    fn windows_helper_script_avoids_args_and_backticks_and_preserves_unicode_env() {
        let script = build_windows_update_script();
        assert!(script.is_ascii());
        assert!(!script.contains('`'));
        assert!(!script.contains('"'));
        assert!(!script.contains("$args["));
        assert!(script.contains("/qn /norestart"));
        assert!(script.contains("3010"));
        assert!(script.contains("1641"));
        assert!(script.contains("1925"));
        assert!(script.contains("$null -eq $proc.ExitCode"));
        assert!(script.contains("KIT_UPDATE_SHA256"));
        assert!(script.contains("Get-FileHash"));

        let expected_sha = "a".repeat(64);
        let env = windows_update_helper_env(
            42,
            Path::new(r"C:\TestData\测试 用户\App 1.0.msi"),
            Path::new(r"C:\Program Files\示例 应用\app.exe"),
            Path::new(r"C:\Program Files\示例 应用"),
            true,
            true,
            Path::new(r"C:\TestData\测试 用户\helper.log"),
            &expected_sha,
        );
        assert_eq!(env[0], ("KIT_UPDATE_PID", "42".to_owned()));
        assert_eq!(
            env[1],
            (
                "KIT_UPDATE_INSTALLER",
                r"C:\TestData\测试 用户\App 1.0.msi".to_owned()
            )
        );
        assert_eq!(env[4], ("KIT_UPDATE_KIND", "msi".to_owned()));
        assert_eq!(env[5], ("KIT_UPDATE_ELEVATE", "1".to_owned()));
        assert_eq!(env[7], ("KIT_UPDATE_SHA256", expected_sha));
    }

    #[test]
    fn cleanup_preserves_recovery_backups_and_marked_stage_dirs() {
        let root =
            std::env::temp_dir().join(format!("tauri_kit_cleanup_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let disposable = root.join("stage-123-0");
        let disposable_hidden = root.join(".kit-stage-123-1");
        let marked_stage = root.join("stage-123-2");
        let recovery = root.join(".kit-recovery-backup-123-0");
        let legacy_bak = root.join(".bak-old");
        let failed_bak = root.join("backup-failed-123");
        for d in [
            &disposable,
            &disposable_hidden,
            &marked_stage,
            &recovery,
            &legacy_bak,
            &failed_bak,
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(marked_stage.join(PRESERVE_BACKUP_MARKER), b"keep").unwrap();

        cleanup_updates_dir(&root, "1.0.0");

        assert!(!disposable.exists());
        assert!(!disposable_hidden.exists());
        assert!(marked_stage.exists());
        assert!(recovery.exists());
        assert!(legacy_bak.exists());
        assert!(failed_bak.exists());

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn post_install_guard_defers_exit_only_after_swap() {
        assert_eq!(
            resolve_post_install_guard(Ok(()), false),
            Ok(PostInstallGuardOutcome::Proceed)
        );
        assert_eq!(
            resolve_post_install_guard(Err("dirty".into()), false),
            Err("dirty".into())
        );
        assert_eq!(
            resolve_post_install_guard(Err("dirty".into()), true),
            Ok(PostInstallGuardOutcome::DeferExitRestartRequired)
        );
    }

    #[test]
    fn manifest_checksums_url_avoids_cdn_redirect_target() {
        assert_eq!(
            derive_manifest_checksums_url(
                "https://github.com/Hxgh/tauri-kit/releases/latest/download/latest.json",
                "https://github.com/Hxgh/tauri-kit/releases/download/v0.2.0/App_0.2.0.dmg?foo=1",
            )
            .as_deref(),
            Some("https://github.com/Hxgh/tauri-kit/releases/download/v0.2.0/SHA256SUMS.txt")
        );
        assert_eq!(
            derive_manifest_checksums_url(
                "https://github.com/Hxgh/tauri-kit/releases/download/v0.2.0/latest.json",
                "https://objects.githubusercontent.com/github-production-release-asset/abc/App_0.2.0.dmg",
            )
            .as_deref(),
            Some("https://github.com/Hxgh/tauri-kit/releases/download/v0.2.0/SHA256SUMS.txt")
        );
        assert_eq!(
            derive_manifest_checksums_url("https://example.com", "https://example.com/app.dmg"),
            None
        );
    }

    #[tokio::test]
    async fn http_416_rename_failure_reports_download_error() {
        let (asset_name, _) = test_archive_name_and_key();
        let payload = vec![b'R'; 1024];
        let payload_sha = sha256_hex(&payload);
        let asset_owned = asset_name.to_owned();
        let asset_for_server = asset_owned.clone();
        let base_url = spawn_http_server(move |path, _| {
            if path == format!("/dl/{asset_for_server}") {
                return (
                    416,
                    vec![("Content-Range", "bytes */1024".into())],
                    Vec::new(),
                );
            }
            (404, vec![], Vec::new())
        })
        .await;

        let temp_dir =
            std::env::temp_dir().join(format!("tauri_kit_416_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&temp_dir);
        std::fs::create_dir_all(&temp_dir).unwrap();
        let (final_p, part_p, meta_p) = part_paths(&temp_dir, asset_name);
        tokio::fs::write(&part_p, &payload).await.unwrap();
        write_part_meta(
            &meta_p,
            &PartMeta {
                version: "0.2.0".into(),
                sha256: payload_sha.clone(),
                etag: None,
                total: Some(payload.len() as u64),
            },
        )
        .await
        .unwrap();
        // Make final_p a non-empty directory so rename(&part_p, &final_p) fails deterministically
        std::fs::create_dir_all(final_p.join("blocker")).unwrap();
        std::fs::write(final_p.join("blocker").join("x"), b"x").unwrap();

        let mgr = signed_mgr();
        let cand = UpdateCandidate {
            version: "0.2.0".into(),
            current: "0.1.0".into(),
            notes: String::new(),
            pub_date: None,
            asset_name: asset_name.to_owned(),
            download_url: format!("{base_url}/dl/{asset_owned}"),
            sha256: payload_sha,
            total: Some(payload.len() as u64),
            release_url: format!("{base_url}/releases/latest"),
            kind: if asset_name.ends_with(".msi") {
                AssetKind::WindowsMsi
            } else if asset_name.ends_with(".exe") {
                AssetKind::WindowsNsis
            } else {
                AssetKind::MacAppTarGz
            },
            signature: Some(test_sig_r(asset_name).to_owned()),
        };
        let (cancel_tx, mut cancel_rx) = watch::channel(false);
        {
            let mut guard = mgr.inner.lock().await;
            guard.candidate = Some(cand.clone());
            guard.cancel_tx = Some(cancel_tx);
            guard.download_gen = 1;
            guard.state = UpdateState::Downloading {
                version: "0.2.0".into(),
                downloaded: payload.len() as u64,
                total: Some(payload.len() as u64),
                speed_bps: 0,
            };
        }
        run_download_task(
            DownloadCtx {
                mgr: mgr.clone(),
                candidate: cand,
                dir: temp_dir.clone(),
                allow_custom_origin: true,
                download_gen: 1,
                sink: Arc::new(|_| {}),
            },
            &mut cancel_rx,
            payload.len() as u64,
        )
        .await;

        assert!(matches!(
            mgr.snapshot().await,
            UpdateState::Error {
                stage: ErrorStage::Download,
                ..
            }
        ));
        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn minisign_pubkey_rejects_empty_and_invalid() {
        assert!(
            ManagerState::new(dummy_config())
                .with_minisign_pubkey("")
                .is_err()
        );
        assert!(
            ManagerState::new(dummy_config())
                .with_minisign_pubkey("   ")
                .is_err()
        );
        assert!(
            ManagerState::new(dummy_config())
                .with_minisign_pubkey("not-base64!")
                .is_err()
        );
        let bad = base64::engine::general_purpose::STANDARD.encode(b"not a minisign key");
        assert!(
            ManagerState::new(dummy_config())
                .with_minisign_pubkey(&bad)
                .is_err()
        );
        assert!(
            ManagerState::new(dummy_config())
                .with_minisign_pubkey(TEST_MINISIGN_PUBKEY)
                .is_ok()
        );
    }

    #[tokio::test]
    async fn minisign_verifies_valid_and_rejects_tampering_wrong_key_old_version_and_wrong_file() {
        let asset = "TauriKit_0.2.0_aarch64.app.tar.gz";
        let payload = vec![b'T'; 128 * 1024];
        let payload_sha = sha256_hex(&payload);
        let valid_sig = test_sig_t(asset);
        let pk = decode_minisign_pubkey(TEST_MINISIGN_PUBKEY).unwrap();
        let wrong_pk = decode_minisign_pubkey(WRONG_MINISIGN_PUBKEY).unwrap();

        let dir = std::env::temp_dir().join(format!("tauri_kit_ms_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(asset);
        tokio::fs::write(&file, &payload).await.unwrap();

        // Valid signature + matching SHA-256 + matching version + matching file
        let ok = verify_artifact(
            &file,
            VerifySpec {
                expected_sha256: &payload_sha,
                expected_size: Some(payload.len() as u64),
                pubkey: Some(&pk),
                signature: Some(valid_sig),
                expected_version: "0.2.0",
                expected_asset_name: asset,
            },
        )
        .await;
        assert!(matches!(ok, Ok(sz) if sz == payload.len() as u64));

        // Wrong public key
        assert!(
            verify_artifact(
                &file,
                VerifySpec {
                    expected_sha256: &payload_sha,
                    expected_size: Some(payload.len() as u64),
                    pubkey: Some(&wrong_pk),
                    signature: Some(valid_sig),
                    expected_version: "0.2.0",
                    expected_asset_name: asset,
                },
            )
            .await
            .is_err()
        );

        // Old version signature masquerading as newer version (0.1.0 signed, 0.2.0 claimed)
        assert!(
            verify_artifact(
                &file,
                VerifySpec {
                    expected_sha256: &payload_sha,
                    expected_size: Some(payload.len() as u64),
                    pubkey: Some(&pk),
                    signature: Some(TEST_SIG_OLD_VERSION),
                    expected_version: "0.2.0",
                    expected_asset_name: asset,
                },
            )
            .await
            .is_err()
        );

        // Wrong filename binding
        assert!(
            verify_artifact(
                &file,
                VerifySpec {
                    expected_sha256: &payload_sha,
                    expected_size: Some(payload.len() as u64),
                    pubkey: Some(&pk),
                    signature: Some(TEST_SIG_WRONG_FILE),
                    expected_version: "0.2.0",
                    expected_asset_name: asset,
                },
            )
            .await
            .is_err()
        );

        // Both payload AND declared SHA-256 replaced together (defeats SHA-only, stopped by Minisign)
        let mut tampered = payload.clone();
        tampered[0] ^= 0xff;
        let tampered_sha = sha256_hex(&tampered);
        tokio::fs::write(&file, &tampered).await.unwrap();
        assert!(
            verify_artifact(
                &file,
                VerifySpec {
                    expected_sha256: &tampered_sha,
                    expected_size: Some(tampered.len() as u64),
                    pubkey: Some(&pk),
                    signature: Some(valid_sig),
                    expected_version: "0.2.0",
                    expected_asset_name: asset,
                },
            )
            .await
            .is_err()
        );

        // Missing signature when pubkey is configured fails closed
        assert!(
            verify_artifact(
                &file,
                VerifySpec {
                    expected_sha256: &tampered_sha,
                    expected_size: Some(tampered.len() as u64),
                    pubkey: Some(&pk),
                    signature: None,
                    expected_version: "0.2.0",
                    expected_asset_name: asset,
                },
            )
            .await
            .is_err()
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn minisign_invalid_manifest_signature_stops_without_layer_fallback() {
        let (asset_name, _) = test_archive_name_and_key();
        let payload = vec![b'T'; 128 * 1024];
        let payload_sha = sha256_hex(&payload);
        let asset_owned = asset_name.to_owned();
        let api_hits = Arc::new(AtomicU64::new(0));
        let api_hits_h = Arc::clone(&api_hits);
        let base_ref = Arc::new(Mutex::new(String::new()));
        let base_h = Arc::clone(&base_ref);
        let sha_h = payload_sha.clone();
        let base_url = spawn_http_server(move |path, _| {
            let base = base_h.try_lock().map(|g| g.clone()).unwrap_or_default();
            if path == "/latest.json" {
                let body = format!(
                    r#"{{"version":"0.2.0","platforms":{{"darwin-aarch64":{{"url":"{base}/dl/{asset_owned}","sha256":"{sha_h}","size":{},"signature":"bad-sig"}},"darwin-x86_64":{{"url":"{base}/dl/{asset_owned}","sha256":"{sha_h}","size":{},"signature":"bad-sig"}},"windows-x86_64":{{"url":"{base}/dl/{asset_owned}","sha256":"{sha_h}","size":{},"signature":"bad-sig"}},"windows-aarch64":{{"url":"{base}/dl/{asset_owned}","sha256":"{sha_h}","size":{},"signature":"bad-sig"}}}}}}"#,
                    payload.len(),
                    payload.len(),
                    payload.len(),
                    payload.len()
                );
                return (
                    200,
                    vec![("Content-Type", "application/json".into())],
                    body.into_bytes(),
                );
            }
            if path == "/api/latest" {
                api_hits_h.fetch_add(1, Ordering::SeqCst);
            }
            (404, vec![], Vec::new())
        })
        .await;
        *base_ref.lock().await = base_url.clone();

        let mgr = signed_mgr();
        let endpoints = EndpointConfig {
            manifest_url: Some(format!("{base_url}/latest.json")),
            api_url: Some(format!("{base_url}/api/latest")),
            html_url: Some(format!("{base_url}/releases/latest")),
            allow_custom_origin: true,
        };
        let state =
            check_for_updates_with_sink(&mgr, &endpoints, "0.1.0", None, false, Arc::new(|_| {}))
                .await;
        assert!(matches!(
            state,
            UpdateState::Error {
                stage: ErrorStage::Check,
                ..
            }
        ));
        assert_eq!(api_hits.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn minisign_missing_signature_fails_closed_without_sha_fallback() {
        let (asset_name, _) = test_archive_name_and_key();
        let payload = vec![b'T'; 128 * 1024];
        let payload_sha = sha256_hex(&payload);
        let asset_owned = asset_name.to_owned();
        let base_ref = Arc::new(Mutex::new(String::new()));
        let base_h = Arc::clone(&base_ref);
        let sha_h = payload_sha.clone();
        let base_url = spawn_http_server(move |path, _| {
            let base = base_h.try_lock().map(|g| g.clone()).unwrap_or_default();
            if path == "/latest.json" {
                let body = format!(
                    r#"{{"version":"0.2.0","platforms":{{"darwin-aarch64":{{"url":"{base}/dl/{asset_owned}","sha256":"{sha_h}","size":{}}},"darwin-x86_64":{{"url":"{base}/dl/{asset_owned}","sha256":"{sha_h}","size":{}}},"windows-x86_64":{{"url":"{base}/dl/{asset_owned}","sha256":"{sha_h}","size":{}}},"windows-aarch64":{{"url":"{base}/dl/{asset_owned}","sha256":"{sha_h}","size":{}}}}}}}"#,
                    payload.len(),
                    payload.len(),
                    payload.len(),
                    payload.len()
                );
                return (
                    200,
                    vec![("Content-Type", "application/json".into())],
                    body.into_bytes(),
                );
            }
            if path == "/api/latest" {
                let body = format!(
                    r#"{{"tag_name":"v0.2.0","prerelease":false,"draft":false,"assets":[{{"name":"{asset_owned}","browser_download_url":"{base}/dl/{asset_owned}","size":{},"digest":"sha256:{sha_h}"}}]}}"#,
                    payload.len()
                );
                return (
                    200,
                    vec![("Content-Type", "application/json".into())],
                    body.into_bytes(),
                );
            }
            (404, vec![], Vec::new())
        })
        .await;
        *base_ref.lock().await = base_url.clone();

        let mgr = signed_mgr();
        let endpoints = EndpointConfig {
            manifest_url: Some(format!("{base_url}/latest.json")),
            api_url: Some(format!("{base_url}/api/latest")),
            html_url: Some(format!("{base_url}/releases/latest")),
            allow_custom_origin: true,
        };
        let state =
            check_for_updates_with_sink(&mgr, &endpoints, "0.1.0", None, false, Arc::new(|_| {}))
                .await;
        match state {
            UpdateState::Error {
                stage: ErrorStage::Check,
                message,
                ..
            } => assert!(
                message.to_ascii_lowercase().contains("signature"),
                "expected signature error, got {message}"
            ),
            other => panic!("expected Check error for missing signature, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn verify_cached_artifact_rejects_and_removes_tampered_cache() {
        let (asset_name, _) = test_archive_name_and_key();
        let payload = vec![b'T'; 128 * 1024];
        let payload_sha = sha256_hex(&payload);
        let dir = std::env::temp_dir().join(format!("tauri_kit_cached_ms_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cached_path = dir.join(asset_name);
        tokio::fs::write(&cached_path, &payload).await.unwrap();

        let payload_for_srv = payload.clone();
        let asset_for_srv = asset_name.to_owned();
        let base_url = spawn_http_server(move |path, _| {
            if path == format!("/dl/{asset_for_srv}") {
                return (200, vec![], payload_for_srv.clone());
            }
            (404, vec![], Vec::new())
        })
        .await;

        let mgr = signed_mgr();
        let cand = UpdateCandidate {
            version: "0.2.0".into(),
            current: "0.1.0".into(),
            notes: String::new(),
            pub_date: None,
            asset_name: asset_name.to_owned(),
            download_url: format!("{base_url}/dl/{asset_name}"),
            sha256: payload_sha,
            total: Some(payload.len() as u64),
            release_url: format!("{base_url}/releases/latest"),
            kind: AssetKind::MacAppTarGz,
            signature: Some(test_sig_t(asset_name).to_owned()),
        };
        {
            let mut guard = mgr.inner.lock().await;
            guard.candidate = Some(cand.clone());
            guard.cached = Some(CachedArtifact {
                candidate: cand,
                path: cached_path.clone(),
                size: payload.len() as u64,
            });
            guard.state = UpdateState::Ready {
                version: "0.2.0".into(),
                size: payload.len() as u64,
                notes: String::new(),
                pub_date: None,
                asset_name: asset_name.to_owned(),
                release_url: String::new(),
            };
        }
        assert_eq!(
            verify_cached_artifact(&mgr, asset_name).await.unwrap(),
            payload.len() as u64
        );

        let mut tampered = payload.clone();
        tampered[42] ^= 0x01;
        tokio::fs::write(&cached_path, &tampered).await.unwrap();
        assert!(verify_cached_artifact(&mgr, asset_name).await.is_err());
        assert!(!cached_path.exists());
        assert!(matches!(
            mgr.snapshot().await,
            UpdateState::Error {
                stage: ErrorStage::Download,
                ..
            }
        ));

        // Corrupt-cache transition unblocks immediate re-download back to Ready
        let endpoints = EndpointConfig {
            allow_custom_origin: true,
            ..Default::default()
        };
        let sink: StateSink = Arc::new(|_| {});
        let started = start_download_with_sink(&mgr, &endpoints, dir.clone(), Arc::clone(&sink))
            .await
            .unwrap();
        assert!(
            matches!(
                started,
                UpdateState::Downloading { .. } | UpdateState::Ready { .. }
            ),
            "expected download to start, got {started:?}"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let final_state = loop {
            let st = mgr.snapshot().await;
            if !matches!(st, UpdateState::Downloading { .. }) || Instant::now() >= deadline {
                break st;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        assert!(
            matches!(final_state, UpdateState::Ready { .. }),
            "expected Ready after re-download, got {final_state:?}"
        );
        assert_eq!(
            verify_cached_artifact(&mgr, asset_name).await.unwrap(),
            payload.len() as u64
        );

        // RestartRequired must not be overwritten by start_download_with_sink
        {
            let mut guard = mgr.inner.lock().await;
            guard.state = UpdateState::RestartRequired {
                version: "0.2.0".into(),
            };
        }
        let guarded = start_download_with_sink(&mgr, &endpoints, dir.clone(), sink)
            .await
            .unwrap();
        assert!(matches!(guarded, UpdateState::RestartRequired { .. }));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cleanup_owned_staging_dirs_removes_only_matching_unmarked_dirs() {
        let root =
            std::env::temp_dir().join(format!("tauri_kit_owned_stage_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let owned = root.join(".kit-stage-100-0");
        let foreign = root.join(".kit-stage-100-1");
        let unmarked = root.join(".kit-stage-100-2");
        let preserved = root.join(".kit-stage-100-3");
        let recovery = root.join(".kit-recovery-backup-100-0");
        for d in [&owned, &foreign, &unmarked, &preserved, &recovery] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(owned.join(STAGE_OWNER_MARKER), "io.example.mine").unwrap();
        std::fs::write(foreign.join(STAGE_OWNER_MARKER), "io.example.other").unwrap();
        std::fs::write(preserved.join(STAGE_OWNER_MARKER), "io.example.mine").unwrap();
        std::fs::write(preserved.join(PRESERVE_BACKUP_MARKER), "keep").unwrap();
        std::fs::write(recovery.join(STAGE_OWNER_MARKER), "io.example.mine").unwrap();

        cleanup_owned_staging_dirs(&root, "io.example.mine");
        assert!(!owned.exists());
        assert!(foreign.exists());
        assert!(unmarked.exists());
        assert!(preserved.exists());
        assert!(recovery.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn minisign_matrix_preserves_team_id_and_unsigned_policy() {
        let mut team_cfg = dummy_config();
        team_cfg.expected_team_id = Some("ABCDE12345");
        assert_eq!(requires_signed_bundle(&team_cfg), Some(true));

        let (_, arch) = target_os_arch();
        #[cfg(target_os = "macos")]
        {
            let assets = vec![format!("App_0.2.0_{arch}-unsigned.app.tar.gz")];
            // TeamID required -> reject -unsigned even when Minisign pubkey is configured
            assert!(select_ranked_asset(&assets, |s| s.as_str(), arch, Some(true)).is_none());
            // Ad-hoc (no TeamID) -> allow -unsigned asset (still authenticated by Minisign)
            assert!(select_ranked_asset(&assets, |s| s.as_str(), arch, Some(false)).is_some());
        }
        let _ = arch;
    }
}
