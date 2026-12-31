use crate::{
    commands,
    kit::{
        lifecycle,
        shell::{DesktopConfig, ShellState},
        update::{self, ManagerState, UpdateConfig},
    },
};
use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};
use tauri::{
    AppHandle, Emitter, Manager, RunEvent,
    image::Image,
    menu::{CheckMenuItem, MenuBuilder},
};
use tokio::sync::{Mutex as AsyncMutex, watch};
use vobo_core::{VoboCore, compiler::Topology, engine::SubprocessEngine, store::Store};
use vobo_proto::{CoreCommand, CoreConfig, CoreReply, CoreStatus, DefaultChannelConfig, Mode, RunState};

pub const ID: &str = "io.vobo.client";
#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct Preferences {
    pub tray: bool,
    pub autostart: bool,
    pub header: String,
    pub language: String,
    pub theme: String,
    pub scale: String,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            tray: true,
            autostart: false,
            header: "standard".into(),
            language: "auto".into(),
            theme: "system".into(),
            scale: "md".into(),
        }
    }
}
pub struct Desk {
    pub shell: Arc<ShellState>,
    pub store: Store,
    pub prefs: Mutex<Preferences>,
    pub prefs_lock: Arc<AsyncMutex<()>>,
    pub locale: Mutex<String>,
    pub updater: ManagerState,
    pub core: Arc<AsyncMutex<VoboCore<SubprocessEngine>>>,
    pub config: watch::Receiver<CoreConfig>,
    pub status: watch::Receiver<CoreStatus>,
    pub display: watch::Receiver<serde_json::Value>,
    pub closing: AtomicBool,
}
impl Desk {
    fn effective_locale(&self) -> String {
        let language = self.prefs.lock().unwrap().language.clone();
        if language == "auto" {
            self.locale.lock().unwrap().clone()
        } else {
            language
        }
    }

    pub fn preferences(&self) -> Preferences {
        self.prefs.lock().unwrap().clone()
    }
    pub async fn execute(&self, command: CoreCommand) -> Result<CoreReply, String> {
        let mut core = self.core.lock().await;
        if self.closing.load(Ordering::Acquire) {
            return Err("Closing".into());
        }
        let start_if_stopped = matches!(
            &command,
            CoreCommand::Apply(c)
                if c.default_channel.enabled
                    || c.residential_channels.iter().any(|r| r.enabled)
        );
        match core.execute(command).await.map_err(|e| e.to_string())? {
            CoreReply::Error(e) => Err(e),
            reply => {
                if start_if_stopped
                    && core.status().state == RunState::Stopped
                    && let CoreReply::Error(e) = core
                        .execute(CoreCommand::Start)
                        .await
                        .map_err(|e| e.to_string())?
                {
                    return Err(e);
                }
                Ok(reply)
            }
        }
    }
}

fn sidecar() -> std::io::Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name(format!("mihomo{}", std::env::consts::EXE_SUFFIX)))
}
fn icon(status: &CoreStatus) -> Image<'static> {
    crate::tray_icon::render(crate::tray_icon::state(status))
}

fn set_tray_icon(app: &AppHandle, visual: crate::tray_icon::TrayState) {
    if let Some(tray) = app.tray_by_id("main") {
        let _ = tray.set_icon_with_as_template(
            Some(crate::tray_icon::render(visual)),
            cfg!(target_os = "macos"),
        );
    }
}

pub fn tray(
    app: &AppHandle,
    p: &Preferences,
    d: &DefaultChannelConfig,
    status: &CoreStatus,
) -> tauri::Result<()> {
    let state = app.state::<Desk>();
    let proxy_on = status.state != RunState::Stopped && d.enabled;
    let (show, quit, tip, proxy_label, smart, global, direct) = if state.effective_locale() == "en"
    {
        (
            "Show window",
            "Quit",
            "Vobo",
            if d.take_system_proxy {
                "Proxy"
            } else {
                "Proxy (port only)"
            },
            "Smart",
            "Global",
            "Direct",
        )
    } else {
        (
            "显示窗口",
            "退出",
            "伏波",
            if d.take_system_proxy {
                "代理"
            } else {
                "代理（仅本地端口）"
            },
            "智能",
            "全局",
            "直连",
        )
    };
    state.shell.setup_tray(
        app,
        icon(status),
        p.tray,
        Some(show),
        Some(quit),
    )?;
    if let Some(tray) = app.tray_by_id("main") {
        let proxy_item =
            CheckMenuItem::with_id(app, "proxy", proxy_label, true, proxy_on, None::<&str>)?;
        let m_smart = CheckMenuItem::with_id(
            app,
            "mode:smart",
            smart,
            true,
            d.mode == Mode::Smart,
            None::<&str>,
        )?;
        let m_global = CheckMenuItem::with_id(
            app,
            "mode:global",
            global,
            true,
            d.mode == Mode::Global,
            None::<&str>,
        )?;
        let m_direct = CheckMenuItem::with_id(
            app,
            "mode:direct",
            direct,
            true,
            d.mode == Mode::Direct,
            None::<&str>,
        )?;
        let menu = MenuBuilder::new(app)
            .text("show", show)
            .separator()
            .item(&proxy_item)
            .separator()
            .item(&m_smart)
            .item(&m_global)
            .item(&m_direct)
            .separator()
            .text("quit", quit)
            .build()?;
        tray.set_menu(Some(menu))?;
        tray.set_tooltip(Some(tip))?;
        let _ = tray.set_icon_with_as_template(Some(icon(status)), cfg!(target_os = "macos"));
    }
    Ok(())
}

pub fn sync_menu(app: &AppHandle) -> Result<(), String> {
    let state = app.state::<Desk>();
    let d = state.config.borrow().default_channel.clone();
    let status = state.status.borrow().clone();
    tray(app, &state.preferences(), &d, &status).map_err(|e| e.to_string())
}

fn setup(
    app: &AppHandle,
    instance: lifecycle::SingleInstance,
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = app.path().app_data_dir()?;
    let store = if Store::has_legacy_files(&dir) {
        let legacy_key = crate::vault::read_existing_key(&app.config().identifier)?;
        let store = Store::plain_with_legacy(&dir, legacy_key)?;
        store.migrate_all_legacy()?;
        store
    } else {
        Store::new(&dir)?
    };
    let mut prefs: Preferences = store.load("preferences.json")?;
    let current_exe = std::env::current_exe().ok();
    if current_exe
        .as_deref()
        .is_some_and(lifecycle::is_valid_installed_exe)
    {
        #[cfg(target_os = "macos")]
        {
            prefs.autostart = crate::kit::macos::reconcile_launch_agent(
                ID,
                prefs.autostart,
                current_exe.as_deref(),
                &["--autostart"],
            );
        }
        #[cfg(windows)]
        {
            prefs.autostart = crate::kit::windows::reconcile_run_key(
                "Vobo",
                prefs.autostart,
                current_exe.as_deref(),
                &["--autostart"],
            );
        }
    }
    let shell = ShellState::new(
        DesktopConfig {
            window_label: "main",
            toolbar_id: "io.vobo.toolbar",
            tray_id: "main",
            default_size: (860, 620),
            min_size: (390, 540),
            max_size: (7680, 4320),
            tray_show_label: "显示窗口",
            tray_quit_label: "退出",
            tooltip: "伏波",
            separate_core: false,
        },
        prefs.tray,
        dir.join("window.json"),
    );
    shell.with_compact_header(prefs.header == "compact");
    let mut core = VoboCore::new(
        store.clone(),
        SubprocessEngine::new(sidecar()?, dir.join("channels")),
        Topology::MultiProcess,
    )?;
    core.set_rule_baseline(app.path().resource_dir()?.join("rules"))?;
    let mut configs = core.subscribe_config();
    let d = core.config().default_channel.clone();
    let resume = d.enabled || core.config().residential_channels.iter().any(|c| c.enabled);
    let mut rx = core.subscribe();
    let (display_tx, display) = watch::channel(core.display_status());
    let core = Arc::new(AsyncMutex::new(core));
    if let Ok(path) = update::updates_dir(app) {
        update::cleanup_updates_dir(&path, env!("CARGO_PKG_VERSION"));
    }
    let lang = ["LC_ALL", "LANG"]
        .into_iter()
        .filter_map(|k| std::env::var(k).ok())
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    let locale = if lang.to_ascii_lowercase().starts_with("en") {
        "en"
    } else {
        "zh-CN"
    };
    app.manage(Desk {
        shell: shell.clone(),
        store,
        prefs: Mutex::new(prefs.clone()),
        prefs_lock: Arc::new(AsyncMutex::new(())),
        locale: Mutex::new(locale.into()),
        core: core.clone(),
        config: configs.clone(),
        status: rx.clone(),
        display,
        closing: AtomicBool::new(false),
        updater: ManagerState::new(UpdateConfig {
            repo: "Hxgh/vobo",
            bundle_name: "Vobo.app",
            bundle_id: Some(ID),
            expected_team_id: None,
            user_agent: concat!("vobo/", env!("CARGO_PKG_VERSION")),
        })
        .with_minisign_pubkey(include_str!("../update.key.pub"))
        .expect("valid embedded update public key"),
    });
    let initial_status = rx.borrow().clone();
    tray(app, &prefs, &d, &initial_status)?;
    if lifecycle::show_on_launch(
        std::env::args().any(|a| a == "--autostart"),
        prefs.tray,
        false,
    ) {
        shell.open_or_focus(app)?;
    } else {
        #[cfg(target_os = "macos")]
        app.set_activation_policy(tauri::ActivationPolicy::Accessory)?;
    }
    // Route catchable process signals through Tauri so the same blocking
    // shutdown path also restores the system proxy on terminal/logout exits.
    #[cfg(unix)]
    {
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            use tokio::signal::unix::{SignalKind, signal};
            if let (Ok(mut term), Ok(mut interrupt)) = (
                signal(SignalKind::terminate()),
                signal(SignalKind::interrupt()),
            ) {
                tokio::select! {_ = term.recv()=>{}, _ = interrupt.recv()=>{}}
                handle.state::<Desk>().shell.request_quit(&handle);
            }
        });
    }
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        while configs.changed().await.is_ok() {
            let config = configs.borrow_and_update().clone();
            let _ = handle.emit_to("main", "core-config", &config);
            if let Err(e) = sync_menu(&handle) {
                report(&handle, e)
            }
        }
    });
    let handle = app.clone();
    instance.attach_focus(move || {
        let _ = shell.open_or_focus(&handle);
    });
    #[cfg(windows)]
    {
        let handle = app.clone();
        crate::kit::windows::watch_taskbar_theme(move || {
            let h = handle.clone();
            let _ = handle.run_on_main_thread(move || {
                let status = h.state::<Desk>().status.borrow().clone();
                set_tray_icon(&h, crate::tray_icon::state(&status));
            });
        });
    }
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        if resume && let Err(e) = handle.state::<Desk>().execute(CoreCommand::Start).await {
            report(&handle, e);
        }
        let _schedule = VoboCore::schedule(&core);
        let mut last = None;
        let mut last_visual = None;
        let mut last_stopped = Some(rx.borrow().state == RunState::Stopped);
        let mut anim: Option<tauri::async_runtime::JoinHandle<()>> = None;
        while rx.changed().await.is_ok() {
            let status = rx.borrow_and_update().clone();
            let stopped = status.state == RunState::Stopped;
            if last_stopped != Some(stopped) {
                last_stopped = Some(stopped);
                if let Err(e) = sync_menu(&handle) {
                    report(&handle, e);
                }
            }
            let visual = crate::tray_icon::state(&status);
            let starting = matches!(visual, crate::tray_icon::TrayState::Starting { .. });
            if starting {
                if anim.is_none() && !crate::tray_icon::reduce_motion() {
                    let tick_handle = handle.clone();
                    anim = Some(tauri::async_runtime::spawn(async move {
                        let mut step = 0u8;
                        let mut interval = tokio::time::interval(std::time::Duration::from_millis(300));
                        loop {
                            interval.tick().await;
                            set_tray_icon(&tick_handle, crate::tray_icon::TrayState::Starting { step });
                            step = step.wrapping_add(1);
                        }
                    }));
                } else if anim.is_none() && last_visual != Some(visual) {
                    set_tray_icon(&handle, visual);
                }
            } else {
                if let Some(task) = anim.take() {
                    task.abort();
                }
                if last_visual != Some(visual) {
                    set_tray_icon(&handle, visual);
                }
            }
            last_visual = Some(visual);
            // Expose labels, never raw node parameters (which may include credentials).
            let view = core.lock().await.display_status();
            if last.as_ref() == Some(&view) {
                continue;
            }
            display_tx.send_replace(view.clone());
            let _ = handle.emit_to("main", "core-status", &view);
            last = Some(view);
        }
        if let Some(task) = anim.take() {
            task.abort();
        }
    });
    Ok(())
}

fn report(app: &AppHandle, error: String) {
    let _ = app.emit("desk-error", &error);
    if app.get_webview_window("main").is_none() {
        let _ = app.state::<Desk>().shell.open_or_focus(app);
    }
}
fn menu(app: &AppHandle, event: tauri::menu::MenuEvent) {
    let action = event.id().as_ref().to_owned();
    if !matches!(
        action.as_str(),
        "proxy" | "mode:smart" | "mode:global" | "mode:direct"
    ) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<Desk>();
        let mut core = state.core.lock().await;
        if state.closing.load(Ordering::Acquire) {
            return;
        }
        let mut config = core.config().clone();
        let start_if_stopped = match action.as_str() {
            "proxy" => {
                let proxy_on =
                    core.status().state != RunState::Stopped && config.default_channel.enabled;
                config.default_channel.enabled = !proxy_on;
                config.default_channel.enabled
            }
            "mode:smart" => {
                config.default_channel.mode = Mode::Smart;
                false
            }
            "mode:global" => {
                config.default_channel.mode = Mode::Global;
                false
            }
            "mode:direct" => {
                config.default_channel.mode = Mode::Direct;
                false
            }
            _ => return,
        };
        let result: Result<CoreReply, String> = match core
            .execute(CoreCommand::Apply(Box::new(config)))
            .await
            .map_err(|e| e.to_string())
        {
            Ok(CoreReply::Error(e)) => Err(e),
            Ok(_) if start_if_stopped && core.status().state == RunState::Stopped => {
                match core
                    .execute(CoreCommand::Start)
                    .await
                    .map_err(|e| e.to_string())
                {
                    Ok(CoreReply::Error(e)) => Err(e),
                    other => other,
                }
            }
            other => other,
        };
        drop(core);
        if let Err(e) = result {
            report(&app, e.to_string());
        }
        let _ = sync_menu(&app);
    });
}
pub fn run() {
    let context = tauri::generate_context!();
    let dir = dirs::data_dir()
        .expect("app data")
        .join(&context.config().identifier);
    let Some(instance) =
        lifecycle::SingleInstance::acquire(&dir.join("instance.port"), "vobo-focus-v1")
    else {
        return;
    };
    tauri::Builder::default()
        .setup(move |app| setup(app.handle(), instance))
        .on_menu_event(menu)
        .invoke_handler(tauri::generate_handler![
            commands::core_command,
            commands::get_status,
            commands::get_preferences,
            commands::save_preferences,
            commands::set_locale,
            commands::suggest_port,
            commands::get_window_size,
            commands::reset_window,
            commands::autostart_supported,
            commands::open_url,
            commands::sync_snap_button,
            commands::update_state,
            commands::check_update,
            commands::download_update,
            commands::pause_update,
            commands::cancel_update,
            commands::install_update,
            commands::decode_qr
        ])
        .build(context)
        .expect("build Vobo")
        .run(|app, event| {
            if let Some(state) = app.try_state::<Desk>() {
                state.shell.handle_run_event(app, &event);
                if matches!(event, RunEvent::Exit) {
                    state.closing.store(true, Ordering::Release);
                    if let Err(e) = state.core.blocking_lock().stop() {
                        eprintln!("Vobo shutdown: {e}");
                    }
                }
            }
        });
}
