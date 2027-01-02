use crate::{
    desktop::{Desk, Preferences, sync_menu},
    kit::{
        lifecycle,
        shell::WindowSizeSnapshot,
        update::{self, UpdateState},
        windows,
    },
};
use std::sync::atomic::Ordering;
use tauri::{AppHandle, State};
use vobo_proto::{CoreCommand, CoreReply, RunState};

#[tauri::command]
pub fn get_status(state: State<'_, Desk>) -> serde_json::Value {
    state.display.borrow().clone()
}

#[tauri::command]
pub async fn core_command(
    state: State<'_, Desk>,
    command: CoreCommand,
) -> Result<CoreReply, String> {
    if matches!(command, CoreCommand::GetConfig) {
        return Ok(CoreReply::Config(Box::new(state.config.borrow().clone())));
    }
    if matches!(command, CoreCommand::Status) {
        return Err("Unsupported operation".into());
    }
    state.execute(command).await
}
#[tauri::command]
pub fn get_preferences(state: State<'_, Desk>) -> Preferences {
    state.preferences()
}

#[tauri::command]
pub async fn save_preferences(
    app: AppHandle,
    state: State<'_, Desk>,
    mut prefs: Preferences,
) -> Result<Preferences, String> {
    let _guard = state.prefs_lock.lock().await;
    if state.closing.load(Ordering::Acquire) {
        return Err("Closing".into());
    }
    let old = state.preferences();
    if old.autostart != prefs.autostart {
        let path = std::env::current_exe().map_err(|e| e.to_string())?;
        if prefs.autostart && !lifecycle::is_valid_installed_exe(&path) {
            return Err("Install Vobo before enabling launch at login".into());
        }
        #[cfg(target_os = "macos")]
        {
            prefs.autostart = crate::kit::macos::set_launch_agent(
                crate::desktop::ID,
                &path,
                &["--autostart"],
                prefs.autostart,
            )?;
        }
        #[cfg(windows)]
        {
            prefs.autostart =
                windows::set_run_key("Vobo", &path, &["--autostart"], prefs.autostart)?;
        }
    }
    state
        .store
        .save("preferences.json", &prefs)
        .map_err(|e| e.to_string())?;
    *state.prefs.lock().unwrap() = prefs.clone();
    if old.header != prefs.header {
        state
            .shell
            .set_compact_header(&app, prefs.header == "compact")
            .map_err(|e| e.to_string())?;
    }
    if old.tray != prefs.tray || old.language != prefs.language {
        sync_menu(&app)?;
    }
    Ok(prefs)
}
#[tauri::command]
pub fn set_locale(app: AppHandle, state: State<'_, Desk>, locale: String) -> Result<(), String> {
    if !matches!(locale.as_str(), "zh-CN" | "en") {
        return Err("Invalid locale".into());
    }
    *state.locale.lock().unwrap() = locale;
    sync_menu(&app)
}
#[tauri::command]
pub fn decode_qr(width: u32, height: u32, luma: Vec<u8>) -> Result<String, String> {
    crate::qr::decode_luma(width, height, &luma)
}
fn available(used: &[u16], free: impl Fn(u16) -> bool) -> Option<u16> {
    (7898..=u16::MAX).find(|p| !used.contains(p) && free(*p))
}
#[tauri::command]
pub async fn suggest_port(state: State<'_, Desk>) -> Result<u16, String> {
    let config = state.config.borrow().clone();
    let mut used = vec![config.default_channel.port];
    used.extend(config.residential_channels.iter().map(|c| c.port));
    available(&used, |p| {
        std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, p)).is_ok()
    })
    .ok_or_else(|| "No available port".into())
}
#[tauri::command]
pub fn sync_snap_button(
    window: tauri::WebviewWindow,
    visible: bool,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) {
    windows::sync_snap_button(&window, visible, x, y, width, height)
}
#[tauri::command]
pub async fn update_state(state: State<'_, Desk>) -> Result<UpdateState, String> {
    Ok(state.updater.snapshot().await)
}
#[tauri::command]
pub async fn check_update(
    app: AppHandle,
    state: State<'_, Desk>,
    silent: bool,
) -> Result<UpdateState, String> {
    Ok(update::check_for_updates(&app, &state.updater, silent).await)
}
#[tauri::command]
pub async fn download_update(
    app: AppHandle,
    state: State<'_, Desk>,
) -> Result<UpdateState, String> {
    update::start_download(&app, &state.updater).await
}
#[tauri::command]
pub async fn pause_update(app: AppHandle, state: State<'_, Desk>) -> Result<UpdateState, String> {
    Ok(update::pause_download(&app, &state.updater).await)
}
#[tauri::command]
pub async fn cancel_update(app: AppHandle, state: State<'_, Desk>) -> Result<UpdateState, String> {
    Ok(update::cancel_download(&app, &state.updater).await)
}
#[tauri::command]
pub async fn install_update(app: AppHandle, state: State<'_, Desk>) -> Result<UpdateState, String> {
    if state.closing.swap(true, Ordering::AcqRel) {
        return Err("Closing".into());
    }
    let mut core = state.core.lock().await;
    let was_running = core.status().state != RunState::Stopped;
    let stopped = core.stop();
    drop(core);
    let result = match stopped {
        Ok(()) => update::install_update(&app, &state.updater).await,
        Err(e) => Err(e.to_string()),
    };
    match &result {
        Err(_) | Ok(UpdateState::Error { .. }) => {
            state.closing.store(false, Ordering::Release);
            if was_running {
                state.execute(CoreCommand::Start).await?;
            }
        }
        Ok(UpdateState::RestartRequired { .. }) => state.closing.store(false, Ordering::Release),
        _ => {}
    }
    result
}
#[tauri::command]
pub fn get_window_size(state: State<'_, Desk>) -> WindowSizeSnapshot {
    state.shell.current_size()
}
#[tauri::command]
pub fn reset_window(app: AppHandle, state: State<'_, Desk>) -> Result<WindowSizeSnapshot, String> {
    state.shell.reset_window_size(&app).map_err(|e| e.to_string())
}
#[tauri::command]
pub fn autostart_supported() -> bool {
    std::env::current_exe()
        .ok()
        .as_deref()
        .is_some_and(lifecycle::is_valid_installed_exe)
}
#[tauri::command]
pub fn open_url(url: String) -> Result<(), String> {
    if !url.starts_with("https://github.com/Hxgh/vobo") {
        return Err("Unsupported URL".into());
    }
    #[cfg(target_os = "macos")]
    {
        crate::kit::macos::open_url(&url)
    }
    #[cfg(windows)]
    {
        windows::open_url(&url)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        Err("Unsupported platform".into())
    }
}
#[test]
fn skip_configured_and_occupied() {
    assert_eq!(available(&[7898, 7900], |p| p != 7899), Some(7901));
}
