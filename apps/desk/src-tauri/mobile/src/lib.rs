use serde_json::{Value, json};
use tauri::{
    Manager, Runtime,
    plugin::{Builder, PluginHandle, TauriPlugin},
};

pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("vobo")
        .setup(|app, api| {
            let plugin = api.register_android_plugin("io.vobo.bridge", "VoboPlugin")?;
            app.manage(plugin);
            Ok(())
        })
        .build()
}

pub async fn request<R: Runtime>(
    app: &tauri::AppHandle<R>,
    request: Value,
    launch: bool,
) -> Result<Value, String> {
    app.state::<PluginHandle<R>>()
        .run_mobile_plugin_async("request", json!({ "request": request, "launch": launch }))
        .await
        .map_err(|_| String::from("VPN unavailable"))
}

pub async fn background<R: Runtime>(app: &tauri::AppHandle<R>) -> Result<(), String> {
    app.state::<PluginHandle<R>>()
        .run_mobile_plugin_async::<Value>("moveToBack", json!({}))
        .await
        .map(|_| ())
        .map_err(|_| "VPN unavailable".into())
}

pub async fn add_tile<R: Runtime>(app: &tauri::AppHandle<R>) -> Result<String, String> {
    let reply = app
        .state::<PluginHandle<R>>()
        .run_mobile_plugin_async::<Value>("addTile", json!({}))
        .await
        .map_err(|_| String::from("Quick tile unavailable"))?;
    Ok(reply["status"].as_str().unwrap_or("dismissed").to_string())
}

pub async fn set_theme<R: Runtime>(app: &tauri::AppHandle<R>, mode: &str) -> Result<(), String> {
    app.state::<PluginHandle<R>>()
        .run_mobile_plugin_async::<Value>("setTheme", json!({ "mode": mode }))
        .await
        .map(|_| ())
        .map_err(|_| String::from("Theme unavailable"))
}
