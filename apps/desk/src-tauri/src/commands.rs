use crate::{
    desktop::{Desk, Preferences, sync_menu},
    kit::{
        lifecycle,
        update::{self, UpdateState},
        windows,
    },
};
use std::sync::atomic::Ordering;
use tauri::{AppHandle, State};
use zelu_proto::{CoreCommand, CoreReply};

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
    if matches!(
        command,
        CoreCommand::Start | CoreCommand::Stop | CoreCommand::Status
    ) {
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
    let old = state.preferences();
    if old.autostart != prefs.autostart {
        let path = std::env::current_exe().map_err(|e| e.to_string())?;
        if !lifecycle::is_valid_installed_exe(&path) {
            return Err("Install Zelu before enabling launch at login".into());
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
                windows::set_run_key("Zelu", &path, &["--autostart"], prefs.autostart)?;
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
    if let Err(e) = core.stop() {
        state.closing.store(false, Ordering::Release);
        return Err(e.to_string());
    }
    drop(core);
    let result = update::install_update(&app, &state.updater).await;
    if result.is_err() {
        state.closing.store(false, Ordering::Release);
        state.execute(CoreCommand::Start).await?;
    }
    result
}
#[test]
fn skip_configured_and_occupied() {
    assert_eq!(available(&[7898, 7900], |p| p != 7899), Some(7901));
}
