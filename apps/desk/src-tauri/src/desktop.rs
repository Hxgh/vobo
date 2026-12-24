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
use zelu_core::{ZeluCore, compiler::Topology, engine::SubprocessEngine, store::Store};
use zelu_proto::{CoreCommand, CoreConfig, CoreReply, CoreStatus, RunState};

#[cfg(target_os = "macos")]
pub const ID: &str = "io.zelu.client";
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
            language: "zh-CN".into(),
            theme: "system".into(),
            scale: "md".into(),
        }
    }
}
pub struct Desk {
    pub shell: Arc<ShellState>,
    pub store: Store,
    pub prefs: Mutex<Preferences>,
    pub updater: ManagerState,
    pub core: Arc<AsyncMutex<ZeluCore<SubprocessEngine>>>,
    pub config: watch::Receiver<CoreConfig>,
    pub status: watch::Receiver<CoreStatus>,
    pub display: watch::Receiver<serde_json::Value>,
    pub closing: AtomicBool,
}
impl Desk {
    pub fn preferences(&self) -> Preferences {
        self.prefs.lock().unwrap().clone()
    }
    pub async fn execute(&self, command: CoreCommand) -> Result<CoreReply, String> {
        let mut core = self.core.lock().await;
        if self.closing.load(Ordering::Acquire) {
            return Err("Closing".into());
        }
        match core.execute(command).await.map_err(|e| e.to_string())? {
            CoreReply::Error(e) => Err(e),
            reply => Ok(reply),
        }
    }
}

fn sidecar() -> std::io::Result<PathBuf> {
    Ok(std::env::current_exe()?.with_file_name(format!("mihomo{}", std::env::consts::EXE_SUFFIX)))
}
fn icon(status: &CoreStatus) -> tauri::Result<Image<'static>> {
    let ch = &status.default_channel;
    let active = Image::from_bytes(include_bytes!("../icons/tray-active.png"))?;
    if ch.running && !ch.locked {
        return Ok(active);
    }
    if ch.running || status.state == RunState::Starting {
        let mut rgba = active.rgba().to_vec();
        for pixel in rgba.chunks_exact_mut(4) {
            pixel[3] = ((pixel[3] as u16) * 7 / 10) as u8;
        }
        return Ok(Image::new_owned(rgba, active.width(), active.height()));
    }
    Image::from_bytes(include_bytes!("../icons/tray-idle.png"))
}

pub fn tray(app: &AppHandle, p: &Preferences, enabled: bool, proxy: bool) -> tauri::Result<()> {
    let state = app.state::<Desk>();
    let (show, quit, tip, default, system) = if p.language == "en" {
        (
            "Show window",
            "Quit",
            "Zelu",
            "Default proxy",
            "System proxy",
        )
    } else {
        ("显示窗口", "退出", "择流", "默认代理", "系统代理")
    };
    state.shell.setup_tray(
        app,
        icon(&state.status.borrow())?,
        p.tray,
        Some(show),
        Some(quit),
    )?;
    if let Some(tray) = app.tray_by_id("main") {
        let a = CheckMenuItem::with_id(app, "default", default, true, enabled, None::<&str>)?;
        let b = CheckMenuItem::with_id(app, "system", system, true, proxy, None::<&str>)?;
        let menu = MenuBuilder::new(app)
            .text("show", show)
            .separator()
            .item(&a)
            .item(&b)
            .separator()
            .text("quit", quit)
            .build()?;
        tray.set_menu(Some(menu))?;
        tray.set_tooltip(Some(tip))?;
    }
    Ok(())
}

pub fn sync_menu(app: &AppHandle) -> Result<(), String> {
    let state = app.state::<Desk>();
    let d = state.config.borrow().default_channel.clone();
    tray(app, &state.preferences(), d.enabled, d.take_system_proxy).map_err(|e| e.to_string())
}

fn setup(
    app: &AppHandle,
    instance: lifecycle::SingleInstance,
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = app.path().app_data_dir()?;
    let store = Store::encrypted(&dir, crate::vault::key(&app.config().identifier)?)?;
    let mut prefs: Preferences = store.load("preferences.json")?;
    #[cfg(target_os = "macos")]
    {
        prefs.autostart = crate::kit::macos::launch_agent_enabled(ID);
    }
    #[cfg(windows)]
    {
        prefs.autostart = crate::kit::windows::run_key_enabled("Zelu");
    }
    let shell = ShellState::new(
        DesktopConfig {
            window_label: "main",
            toolbar_id: "io.zelu.toolbar",
            tray_id: "main",
            default_size: (430, 740),
            min_size: (360, 540),
            max_size: (7680, 4320),
            tray_show_label: "显示窗口",
            tray_quit_label: "退出",
            tooltip: "择流",
            separate_core: false,
        },
        prefs.tray,
        dir.join("window.json"),
    );
    shell.with_compact_header(prefs.header == "compact");
    let mut core = ZeluCore::new(
        store.clone(),
        SubprocessEngine::new(sidecar()?, dir.join("channels")),
        Topology::MultiProcess,
    )?;
    core.set_rule_baseline(app.path().resource_dir()?.join("rules"))?;
    let mut configs = core.subscribe_config();
    let d = core.config().default_channel.clone();
    let resume = d.enabled || core.config().residential_channels.iter().any(|c| c.enabled);
    let mut rx = core.subscribe();
    let (display_tx, display) = watch::channel(serde_json::to_value(core.status())?);
    let core = Arc::new(AsyncMutex::new(core));
    if let Ok(path) = update::updates_dir(app) {
        update::cleanup_updates_dir(&path, env!("CARGO_PKG_VERSION"));
    }
    app.manage(Desk {
        shell: shell.clone(),
        store,
        prefs: Mutex::new(prefs.clone()),
        core: core.clone(),
        config: configs.clone(),
        status: rx.clone(),
        display,
        closing: AtomicBool::new(false),
        updater: ManagerState::new(UpdateConfig {
            repo: "Hxgh/zelu",
            bundle_name: "Zelu.app",
            bundle_id: Some(ID),
            expected_team_id: None,
            user_agent: concat!("zelu/", env!("CARGO_PKG_VERSION")),
        }),
    });
    tray(app, &prefs, d.enabled, d.take_system_proxy)?;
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
    let handle = app.clone();
    tauri::async_runtime::spawn(async move {
        if resume && let Err(e) = handle.state::<Desk>().execute(CoreCommand::Start).await {
            report(&handle, e);
        }
        let _schedule = ZeluCore::schedule(&core);
        let mut last = None;
        while rx.changed().await.is_ok() {
            let status = rx.borrow_and_update().clone();
            if last.as_ref() == Some(&status) {
                continue;
            }
            // Expose labels, never raw node parameters (which may include credentials).
            let mut view = serde_json::json!(status);
            {
                let guard = core.lock().await;
                let nodes = guard.nodes();
                let label = |ch: &mut serde_json::Value| {
                    if let Some(node) = nodes
                        .iter()
                        .find(|n| ch["current_node"].as_str() == Some(&n.id))
                    {
                        ch["current_node"] = serde_json::json!(node.name);
                        ch["region_name"] = serde_json::json!(node.region_name);
                    }
                };
                label(&mut view["default_channel"]);
                if let Some(rows) = view["residential_channels"].as_array_mut() {
                    for row in rows {
                        label(row);
                    }
                }
                if let Some(ms) = status.default_channel.latency_ms {
                    view["default_channel"]["tier"] =
                        serde_json::json!(zelu_core::selector::tier(ms, &guard.config().policy));
                }
            }
            display_tx.send_replace(view.clone());
            let _ = handle.emit_to("main", "core-status", &view);
            if let (Some(tray), Ok(img)) = (handle.tray_by_id("main"), icon(&status)) {
                let _ = tray.set_icon_with_as_template(Some(img), cfg!(target_os = "macos"));
            }
            last = Some(status);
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
    let system = match event.id().as_ref() {
        "default" => false,
        "system" => true,
        _ => return,
    };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let state = app.state::<Desk>();
        let mut core = state.core.lock().await;
        if state.closing.load(Ordering::Acquire) {
            return;
        }
        let mut config = core.config().clone();
        let d = &mut config.default_channel;
        if system {
            d.take_system_proxy = !d.take_system_proxy;
        } else {
            d.enabled = !d.enabled;
        }
        let result = core.execute(CoreCommand::Apply(Box::new(config))).await;
        drop(core);
        if let Err(e) = result {
            report(&app, e.to_string());
            let _ = sync_menu(&app);
        }
    });
}
pub fn run() {
    let context = tauri::generate_context!();
    let dir = dirs::data_dir()
        .expect("app data")
        .join(&context.config().identifier);
    let Some(instance) =
        lifecycle::SingleInstance::acquire(&dir.join("instance.port"), "zelu-focus-v1")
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
            commands::suggest_port,
            commands::sync_snap_button,
            commands::update_state,
            commands::check_update,
            commands::download_update,
            commands::pause_update,
            commands::cancel_update,
            commands::install_update
        ])
        .build(context)
        .expect("build Zelu")
        .run(|app, event| {
            if let Some(state) = app.try_state::<Desk>() {
                state.shell.handle_run_event(app, &event);
                if matches!(event, RunEvent::Exit) {
                    state.closing.store(true, Ordering::Release);
                    if let Err(e) = state.core.blocking_lock().stop() {
                        eprintln!("Zelu shutdown: {e}");
                    }
                }
            }
        });
}
