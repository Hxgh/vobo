use crate::kit::{macos, shortcuts};
use serde::Serialize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::ThreadId;
use std::time::{Duration, Instant};
use tauri::AppHandle;
use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

#[derive(Clone, Debug, Serialize)]
pub struct ShortcutStatus {
    pub requested: String,
    pub active: String,
    pub valid: bool,
    pub conflict: bool,
    pub error: Option<String>,
    pub conflict_source: Option<String>,
    pub conflict_reason: Option<String>,
    pub suggested_shortcut: Option<String>,
    pub resolved_from: Option<String>,
}

pub type ToggleCallback = Arc<dyn Fn(&AppHandle) + Send + Sync>;

struct HotkeyInner {
    requested: String,
    active: String,
    paused: Option<String>,
    error: Option<String>,
    conflict_source: Option<String>,
    conflict_reason: Option<String>,
    suggested_shortcut: Option<String>,
    resolved_from: Option<String>,
    defaults: Vec<String>,
    last_trigger: Option<Instant>,
    on_toggle: Option<ToggleCallback>,
}

pub struct ShortcutRuntime {
    recording: AtomicBool,
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    main_tid: OnceLock<ThreadId>,
    op_lock: Mutex<()>,
    inner: Mutex<HotkeyInner>,
}

impl ShortcutRuntime {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            recording: AtomicBool::new(false),
            main_tid: OnceLock::new(),
            op_lock: Mutex::new(()),
            inner: Mutex::new(HotkeyInner {
                requested: String::new(),
                active: String::new(),
                paused: None,
                error: None,
                conflict_source: None,
                conflict_reason: None,
                suggested_shortcut: None,
                resolved_from: None,
                defaults: Vec::new(),
                last_trigger: None,
                on_toggle: None,
            }),
        })
    }

    pub fn status(&self) -> ShortcutStatus {
        let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        status_from(&guard)
    }

    #[allow(dead_code)]
    pub fn check(self: &Arc<Self>, app: &AppHandle, raw: &str) -> Result<ShortcutStatus, String> {
        let _op = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("empty".to_owned());
        }
        let canonical =
            shortcuts::normalize(trimmed, cfg!(target_os = "macos")).map_err(str::to_owned)?;
        let (active, paused, defaults) = {
            let guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (
                guard.active.clone(),
                guard.paused.clone(),
                guard.defaults.clone(),
            )
        };
        if canonical == active || paused.as_deref() == Some(canonical.as_str()) {
            return Ok(ShortcutStatus {
                requested: canonical,
                active,
                valid: true,
                conflict: false,
                error: None,
                conflict_source: None,
                conflict_reason: None,
                suggested_shortcut: None,
                resolved_from: None,
            });
        }
        let probe_key = canonical.clone();
        let (outcome, suggested) = self
            .run_main(app, move |a| {
                let detail = probe_candidate_on_main(a, &probe_key);
                let suggested = matches!(detail, macos::ProbeDetail::Conflict { .. })
                    .then(|| first_available_on_main(a, &defaults, &probe_key))
                    .flatten();
                (detail, suggested)
            })
            .unwrap_or((macos::ProbeDetail::Unavailable, None));
        match outcome {
            macos::ProbeDetail::Available => Ok(ShortcutStatus {
                requested: canonical,
                active,
                valid: true,
                conflict: false,
                error: None,
                conflict_source: None,
                conflict_reason: None,
                suggested_shortcut: None,
                resolved_from: None,
            }),
            macos::ProbeDetail::Conflict { source, reason } => Ok(ShortcutStatus {
                suggested_shortcut: suggested,
                requested: canonical,
                active,
                valid: false,
                conflict: true,
                error: Some("conflict".to_owned()),
                conflict_source: Some(source.to_owned()),
                conflict_reason: Some(reason.unwrap_or_else(|| "occupied".to_owned())),
                resolved_from: None,
            }),
            macos::ProbeDetail::Unavailable => Err("unavailable".to_owned()),
        }
    }

    pub fn init(
        self: &Arc<Self>,
        app: &AppHandle,
        saved_key: &str,
        auto_fallback: bool,
        defaults: &[&str],
        on_toggle: Arc<dyn Fn(&AppHandle) + Send + Sync>,
    ) -> ShortcutStatus {
        let _op = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
        let _ = self.main_tid.set(std::thread::current().id());
        let owned_defaults: Vec<String> = defaults.iter().map(|s| (*s).to_owned()).collect();
        let trimmed = saved_key.trim();

        {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.defaults = owned_defaults.clone();
            guard.on_toggle = Some(on_toggle);
            if trimmed.is_empty() {
                guard.requested.clear();
                guard.active.clear();
                guard.paused = None;
                guard.error = None;
                guard.conflict_source = None;
                guard.conflict_reason = None;
                guard.suggested_shortcut = None;
                guard.resolved_from = None;
                return status_from(&guard);
            }
        }

        let canonical = shortcuts::normalize(trimmed, cfg!(target_os = "macos"))
            .unwrap_or_else(|_| trimmed.to_owned());
        let fallback_list = if auto_fallback {
            owned_defaults.clone()
        } else {
            Vec::new()
        };
        let canonical_probe = canonical.clone();
        let defaults_for_suggest = owned_defaults;
        let me = Arc::clone(self);

        let (result, primary_conflict, suggested) = self
            .run_main(app, move |a| {
                let refs: Vec<&str> = fallback_list.iter().map(String::as_str).collect();
                let mut primary_conflict: Option<macos::ProbeDetail> = None;
                let res = shortcuts::register(&canonical_probe, None, &refs, |cand| {
                    match probe_candidate_on_main(a, cand) {
                        macos::ProbeDetail::Available => {}
                        detail @ macos::ProbeDetail::Conflict { .. } => {
                            if cand == canonical_probe && primary_conflict.is_none() {
                                primary_conflict = Some(detail);
                            }
                            return Err(shortcuts::Failure::Conflict);
                        }
                        macos::ProbeDetail::Unavailable => {
                            return Err(shortcuts::Failure::Unavailable);
                        }
                    }
                    me.bind_raw(a, cand)
                })
                .map(str::to_owned);
                let suggested = matches!(res, Err(shortcuts::Failure::Conflict))
                    .then(|| first_available_on_main(a, &defaults_for_suggest, &canonical_probe))
                    .flatten();
                (res, primary_conflict, suggested)
            })
            .unwrap_or((Err(shortcuts::Failure::Unavailable), None, None));

        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.requested = canonical.clone();
        match result {
            Ok(accepted) => {
                guard.resolved_from = (accepted != canonical).then_some(canonical);
                guard.active = accepted;
                guard.error = None;
                guard.conflict_source = None;
                guard.conflict_reason = None;
                guard.suggested_shortcut = None;
            }
            Err(shortcuts::Failure::Conflict) => {
                guard.active.clear();
                guard.error = Some("conflict".to_owned());
                guard.resolved_from = None;
                set_conflict_details(&mut guard, &canonical, primary_conflict.as_ref());
                guard.suggested_shortcut = suggested;
            }
            Err(shortcuts::Failure::Unavailable) => {
                guard.active.clear();
                guard.error = Some("unavailable".to_owned());
                guard.conflict_source = None;
                guard.conflict_reason = None;
                guard.suggested_shortcut = None;
                guard.resolved_from = None;
            }
        }
        status_from(&guard)
    }

    pub fn begin_recording(self: &Arc<Self>, app: &AppHandle) {
        let _op = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.recording.store(true, Ordering::SeqCst);
        let to_pause = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.active.is_empty() {
                None
            } else {
                let prev = guard.active.clone();
                if guard.paused.is_none() {
                    guard.paused = Some(prev.clone());
                }
                Some(prev)
            }
        };
        if let Some(key) = to_pause {
            let _ = self.run_main(app, move |a| {
                let _ = a.global_shortcut().unregister(key.as_str());
            });
        }
    }

    pub fn end_recording(self: &Arc<Self>, app: &AppHandle) {
        let _op = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.recording.store(false, Ordering::SeqCst);
        self.restore_paused_if_needed(app);
    }

    pub fn apply(self: &Arc<Self>, app: &AppHandle, raw: &str) -> Result<ShortcutStatus, String> {
        let _op = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.recording.store(false, Ordering::SeqCst);
        let trimmed = raw.trim();

        if trimmed.is_empty() {
            let old = {
                let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                let old = guard
                    .paused
                    .take()
                    .or_else(|| (!guard.active.is_empty()).then(|| guard.active.clone()));
                guard.requested.clear();
                guard.active.clear();
                guard.error = None;
                guard.conflict_source = None;
                guard.conflict_reason = None;
                guard.suggested_shortcut = None;
                guard.resolved_from = None;
                old
            };
            if let Some(key) = old {
                let _ = self.run_main(app, move |a| {
                    let _ = a.global_shortcut().unregister(key.as_str());
                });
            }
            return Ok(self.status());
        }

        let canonical = match shortcuts::normalize(trimmed, cfg!(target_os = "macos")) {
            Ok(k) => k,
            Err(code) => {
                self.restore_paused_if_needed(app);
                return Err(code.to_owned());
            }
        };

        if let Some(reason) = shortcuts::hard_system_conflict(&canonical, cfg!(target_os = "macos"))
        {
            self.restore_paused_if_needed(app);
            return Err(format!("conflict:{reason}"));
        }

        let (was_paused, old_active, defaults) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (
                guard.paused.take(),
                guard.active.clone(),
                guard.defaults.clone(),
            )
        };

        if canonical == old_active {
            if let Some(paused_key) = was_paused {
                let me = Arc::clone(self);
                let defaults_c = defaults;
                let res = self
                    .run_main(app, move |a| me.restore_key_on_main(a, &paused_key, &defaults_c))
                    .unwrap_or(Err((
                        shortcuts::Failure::Unavailable,
                        macos::ProbeDetail::Unavailable,
                        None,
                    )));
                if let Err((failure, detail, suggested)) = res {
                    self.record_restore_failure(&canonical, failure, Some(&detail), suggested);
                    return Err(match failure {
                        shortcuts::Failure::Conflict => format_conflict_error(&detail),
                        shortcuts::Failure::Unavailable => "unavailable".to_owned(),
                    });
                }
            }
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.requested = canonical;
            guard.error = None;
            guard.conflict_source = None;
            guard.conflict_reason = None;
            guard.suggested_shortcut = None;
            guard.resolved_from = None;
            return Ok(status_from(&guard));
        }

        let canonical_probe = canonical.clone();
        let old_for_main = old_active.clone();
        let was_paused_flag = was_paused.is_some();
        let defaults_c = defaults.clone();
        let me = Arc::clone(self);

        let (outcome, rollback_err) = self
            .run_main(app, move |a| {
                match probe_candidate_on_main(a, &canonical_probe) {
                    macos::ProbeDetail::Available => {}
                    detail @ macos::ProbeDetail::Conflict { .. } => {
                        return (Err(format_conflict_error(&detail)), None);
                    }
                    macos::ProbeDetail::Unavailable => return (Err("unavailable".to_owned()), None),
                }
                if !old_for_main.is_empty() && !was_paused_flag {
                    let _ = a.global_shortcut().unregister(old_for_main.as_str());
                }
                match me.bind_raw(a, &canonical_probe) {
                    Ok(()) => (Ok(()), None),
                    Err(err) => {
                        let detail = (err == shortcuts::Failure::Conflict)
                            .then(|| probe_candidate_on_main(a, &canonical_probe));
                        let err_str = match err {
                            shortcuts::Failure::Conflict => detail
                                .as_ref()
                                .map(format_conflict_error)
                                .unwrap_or_else(|| "conflict".to_owned()),
                            shortcuts::Failure::Unavailable => "unavailable".to_owned(),
                        };
                        let rb = if !old_for_main.is_empty() && !was_paused_flag {
                            me.restore_key_on_main(a, &old_for_main, &defaults_c).err()
                        } else {
                            None
                        };
                        (Err(err_str), rb)
                    }
                }
            })
            .unwrap_or((Err("unavailable".to_owned()), None));

        match outcome {
            Ok(()) => {
                let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                guard.requested = canonical.clone();
                guard.active = canonical;
                guard.error = None;
                guard.conflict_source = None;
                guard.conflict_reason = None;
                guard.suggested_shortcut = None;
                guard.resolved_from = None;
                Ok(status_from(&guard))
            }
            Err(err) => {
                if let Some((failure, detail, suggested)) = rollback_err {
                    self.record_restore_failure(&old_active, failure, Some(&detail), suggested);
                } else if let Some(paused_key) = was_paused {
                    let me2 = Arc::clone(self);
                    let probe = paused_key.clone();
                    let rb = self
                        .run_main(app, move |a| me2.restore_key_on_main(a, &probe, &defaults))
                        .unwrap_or(Err((
                            shortcuts::Failure::Unavailable,
                            macos::ProbeDetail::Unavailable,
                            None,
                        )));
                    if let Err((failure, detail, suggested)) = rb {
                        self.record_restore_failure(&paused_key, failure, Some(&detail), suggested);
                    }
                }
                Err(err)
            }
        }
    }

    pub fn restore_default(self: &Arc<Self>, app: &AppHandle) -> Result<ShortcutStatus, String> {
        let _op = self.op_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.recording.store(false, Ordering::SeqCst);
        let defaults = {
            self.inner
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .defaults
                .clone()
        };
        let Some(first) = defaults.first().cloned() else {
            self.restore_paused_if_needed(app);
            return Err("unavailable".to_owned());
        };
        let (old_active, was_paused) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (guard.active.clone(), guard.paused.take())
        };
        let restore_target = was_paused
            .clone()
            .or_else(|| (!old_active.is_empty()).then(|| old_active.clone()));
        let was_paused_flag = was_paused.is_some();
        let old_for_main = old_active.clone();
        let restore_for_main = restore_target.clone();
        let me = Arc::clone(self);

        let (res, rollback_err) = self
            .run_main(app, move |a| {
                let refs: Vec<&str> = defaults.iter().map(String::as_str).collect();
                if !old_for_main.is_empty() && !was_paused_flag {
                    let _ = a.global_shortcut().unregister(old_for_main.as_str());
                }
                match shortcuts::register(&first, None, &refs, |cand| {
                    match probe_candidate_on_main(a, cand) {
                        macos::ProbeDetail::Available => {}
                        macos::ProbeDetail::Conflict { .. } => {
                            return Err(shortcuts::Failure::Conflict);
                        }
                        macos::ProbeDetail::Unavailable => {
                            return Err(shortcuts::Failure::Unavailable);
                        }
                    }
                    me.bind_raw(a, cand)
                }) {
                    Ok(accepted) => (Ok(accepted.to_owned()), None),
                    Err(e) => {
                        let rb = restore_for_main
                            .as_deref()
                            .and_then(|prev| me.restore_key_on_main(a, prev, &defaults).err());
                        let err_str = match e {
                            shortcuts::Failure::Conflict => "conflict".to_owned(),
                            shortcuts::Failure::Unavailable => "unavailable".to_owned(),
                        };
                        (Err(err_str), rb)
                    }
                }
            })
            .unwrap_or_else(|| {
                (
                    Err("unavailable".to_owned()),
                    restore_target.as_deref().map(|_| {
                        (
                            shortcuts::Failure::Unavailable,
                            macos::ProbeDetail::Unavailable,
                            None,
                        )
                    }),
                )
            });

        match res {
            Ok(accepted) => {
                let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
                guard.resolved_from = None;
                guard.requested = accepted.clone();
                guard.active = accepted;
                guard.error = None;
                guard.conflict_source = None;
                guard.conflict_reason = None;
                guard.suggested_shortcut = None;
                Ok(status_from(&guard))
            }
            Err(err) => {
                if let Some((failure, detail, suggested)) = rollback_err {
                    let key = was_paused.as_deref().unwrap_or(old_active.as_str());
                    self.record_restore_failure(key, failure, Some(&detail), suggested);
                }
                Err(err)
            }
        }
    }

    fn restore_paused_if_needed(self: &Arc<Self>, app: &AppHandle) {
        let (paused, defaults) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            (guard.paused.take(), guard.defaults.clone())
        };
        if let Some(key) = paused {
            let me = Arc::clone(self);
            let probe = key.clone();
            let res = self
                .run_main(app, move |a| me.restore_key_on_main(a, &probe, &defaults))
                .unwrap_or(Err((
                    shortcuts::Failure::Unavailable,
                    macos::ProbeDetail::Unavailable,
                    None,
                )));
            if let Err((failure, detail, suggested)) = res {
                self.record_restore_failure(&key, failure, Some(&detail), suggested);
            }
        }
    }

    fn restore_key_on_main(
        self: &Arc<Self>,
        a: &AppHandle,
        key: &str,
        defaults: &[String],
    ) -> Result<(), (shortcuts::Failure, macos::ProbeDetail, Option<String>)> {
        match self.bind_raw(a, key) {
            Ok(()) => Ok(()),
            Err(err) => {
                let detail = probe_candidate_on_main(a, key);
                let suggested = (err == shortcuts::Failure::Conflict)
                    .then(|| first_available_on_main(a, defaults, key))
                    .flatten();
                Err((err, detail, suggested))
            }
        }
    }

    fn record_restore_failure(
        &self,
        key: &str,
        failure: shortcuts::Failure,
        detail: Option<&macos::ProbeDetail>,
        suggested: Option<String>,
    ) {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.active.clear();
        guard.resolved_from = None;
        match failure {
            shortcuts::Failure::Conflict => {
                guard.error = Some("conflict".to_owned());
                set_conflict_details(&mut guard, key, detail);
                guard.suggested_shortcut = suggested;
            }
            shortcuts::Failure::Unavailable => {
                guard.error = Some("unavailable".to_owned());
                guard.conflict_source = None;
                guard.conflict_reason = None;
                guard.suggested_shortcut = None;
            }
        }
    }

    fn bind_raw(self: &Arc<Self>, app: &AppHandle, key: &str) -> Result<(), shortcuts::Failure> {
        let me = Arc::clone(self);
        app.global_shortcut()
            .on_shortcut(key, move |app_h, _, event| {
                if event.state != ShortcutState::Pressed {
                    return;
                }
                if me.recording.load(Ordering::Relaxed) {
                    return;
                }
                let cb = {
                    let mut guard = me.inner.lock().unwrap_or_else(|e| e.into_inner());
                    let now = Instant::now();
                    if guard
                        .last_trigger
                        .is_some_and(|prev| now.duration_since(prev) < Duration::from_millis(220))
                    {
                        return;
                    }
                    guard.last_trigger = Some(now);
                    guard.on_toggle.clone()
                };
                if let Some(cb) = cb {
                    cb(app_h);
                }
            })
            .map_err(|e| {
                let msg = e.to_string().to_ascii_lowercase();
                if msg.contains("already") || msg.contains("registereventhotkey failed") {
                    shortcuts::Failure::Conflict
                } else {
                    shortcuts::Failure::Unavailable
                }
            })
    }

    fn run_main<T: Send + 'static>(
        &self,
        app: &AppHandle,
        f: impl FnOnce(&AppHandle) -> T + Send + 'static,
    ) -> Option<T> {
        let on_main = {
            #[cfg(target_os = "macos")]
            {
                unsafe extern "C" {
                    fn pthread_main_np() -> i32;
                }
                unsafe { pthread_main_np() != 0 }
            }
            #[cfg(not(target_os = "macos"))]
            {
                self.main_tid
                    .get()
                    .is_some_and(|id| *id == std::thread::current().id())
            }
        };
        if on_main {
            return Some(f(app));
        }
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let app_clone = app.clone();
        if app
            .run_on_main_thread(move || {
                let out = f(&app_clone);
                let _ = tx.send(out);
            })
            .is_err()
        {
            return None;
        }
        rx.recv().ok()
    }
}

fn first_available_on_main(
    app: &AppHandle,
    defaults: &[String],
    excluding: &str,
) -> Option<String> {
    defaults
        .iter()
        .find(|cand| {
            cand.as_str() != excluding
                && matches!(
                    probe_candidate_on_main(app, cand),
                    macos::ProbeDetail::Available
                )
        })
        .cloned()
}

fn probe_candidate_on_main(app: &AppHandle, canonical: &str) -> macos::ProbeDetail {
    if let Some(reason) = shortcuts::hard_system_conflict(canonical, cfg!(target_os = "macos")) {
        return macos::ProbeDetail::Conflict {
            source: "system",
            reason: Some(reason.to_owned()),
        };
    }
    #[cfg(target_os = "macos")]
    {
        let _ = app;
        macos::probe_hotkey_detail(canonical)
    }
    #[cfg(not(target_os = "macos"))]
    {
        match app.global_shortcut().register(canonical) {
            Ok(()) => {
                let _ = app.global_shortcut().unregister(canonical);
                macos::ProbeDetail::Available
            }
            Err(e) => {
                let msg = e.to_string().to_ascii_lowercase();
                if msg.contains("already") || msg.contains("hotkey") {
                    macos::ProbeDetail::Conflict {
                        source: "hotkey",
                        reason: None,
                    }
                } else {
                    macos::ProbeDetail::Unavailable
                }
            }
        }
    }
}

fn format_conflict_error(detail: &macos::ProbeDetail) -> String {
    match detail {
        macos::ProbeDetail::Conflict {
            reason: Some(reason),
            ..
        } => format!("conflict:{reason}"),
        _ => "conflict".to_owned(),
    }
}

fn set_conflict_details(
    guard: &mut HotkeyInner,
    key: &str,
    detail: Option<&macos::ProbeDetail>,
) {
    if let Some(macos::ProbeDetail::Conflict { source, reason }) = detail {
        guard.conflict_source = Some((*source).to_owned());
        guard.conflict_reason = Some(reason.clone().unwrap_or_else(|| "occupied".to_owned()));
    } else if let Some(reason) = shortcuts::hard_system_conflict(key, cfg!(target_os = "macos")) {
        guard.conflict_source = Some("system".to_owned());
        guard.conflict_reason = Some(reason.to_owned());
    } else {
        guard.conflict_source = Some("hotkey".to_owned());
        guard.conflict_reason = Some("occupied".to_owned());
    }
}

fn status_from(guard: &HotkeyInner) -> ShortcutStatus {
    let disabled = guard.requested.is_empty();
    let conflict = guard.error.as_deref() == Some("conflict");
    let suggested_shortcut = conflict
        .then(|| guard.suggested_shortcut.clone())
        .flatten();
    ShortcutStatus {
        requested: guard.requested.clone(),
        active: guard.active.clone(),
        valid: disabled || !guard.active.is_empty(),
        conflict,
        error: guard.error.clone(),
        conflict_source: guard.conflict_source.clone(),
        conflict_reason: guard.conflict_reason.clone(),
        suggested_shortcut,
        resolved_from: guard.resolved_from.clone(),
    }
}
