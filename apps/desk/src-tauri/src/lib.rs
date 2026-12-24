#[cfg(desktop)]
// Upstream kit still calls ring::default_provider (deprecated in rustls 0.23.48).
#[allow(deprecated, dead_code)]
mod kit {
    pub mod lifecycle;
    pub mod macos;
    pub mod shell;
    pub mod update;
    pub mod updater;
    pub mod window;
    pub mod windows;
}
#[cfg(desktop)]
mod commands;
#[cfg(desktop)]
mod desktop;
#[cfg(desktop)]
pub use desktop::run;

#[cfg(desktop)]
mod vault;
