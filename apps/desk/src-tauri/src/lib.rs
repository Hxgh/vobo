#[cfg(desktop)]
// Upstream kit still calls ring::default_provider (deprecated in rustls 0.23.48),
// some kit parameters are used only on one desktop platform, and its Windows
// adapter trips style lints. kit/ is synced from tauri-kit and must not be edited.
#[allow(deprecated, dead_code, unused_variables)]
#[allow(clippy::manual_div_ceil, clippy::collapsible_if)]
mod kit {
    pub mod lifecycle;
    pub mod macos;
    pub mod shell;
    pub mod update;
    pub mod update_verify;
    pub mod updater;
    pub mod window;
    pub mod windows;
}
#[cfg(desktop)]
mod commands;
#[cfg(desktop)]
mod desktop;
#[cfg(desktop)]
mod tray_icon;
#[cfg(desktop)]
pub use desktop::run;

#[cfg(desktop)]
mod vault;
mod qr;

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "android")]
pub use android::run;
