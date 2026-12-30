#[cfg(target_os = "macos")]
use crate::kit::macos;
#[cfg(windows)]
use crate::kit::windows;
use crate::kit::{lifecycle, window};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::ThreadId;
use tauri::image::Image;
use tauri::menu::{MenuBuilder, MenuItem, MenuItemKind, PredefinedMenuItem, SubmenuBuilder};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, RunEvent, WebviewWindowBuilder, WindowEvent};

pub struct DesktopConfig {
    pub window_label: &'static str,
    pub toolbar_id: &'static str,
    pub tray_id: &'static str,
    pub default_size: (u32, u32),
    pub min_size: (u32, u32),
    pub max_size: (u32, u32),
    pub tray_show_label: &'static str,
    pub tray_quit_label: &'static str,
    pub tooltip: &'static str,
    pub separate_core: bool,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct WindowBounds {
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub width: u32,
    pub height: u32,
    pub maximized: Option<bool>,
}

#[derive(Clone, Copy, Debug, Serialize)]
pub struct WindowSizeSnapshot {
    pub width: u32,
    pub height: u32,
    pub default_width: u32,
    pub default_height: u32,
    pub maximized: bool,
    pub is_default: bool,
}

/// Custom IDs are handled by the host's menu listener; "show" and "quit" are reserved.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrayEntry {
    Item {
        id: String,
        label: String,
        enabled: bool,
    },
    Submenu {
        id: String,
        label: String,
        items: Vec<TrayEntry>,
    },
    Separator,
}

impl TrayEntry {
    fn build(&self, app: &AppHandle) -> tauri::Result<MenuItemKind<tauri::Wry>> {
        Ok(match self {
            Self::Item { id, label, enabled } => MenuItemKind::MenuItem(MenuItem::with_id(
                app,
                id.as_str(),
                label,
                *enabled,
                None::<&str>,
            )?),
            Self::Submenu { id, label, items } => {
                let mut submenu = SubmenuBuilder::with_id(app, id.as_str(), label);
                for item in items {
                    submenu = submenu.item(&item.build(app)?);
                }
                MenuItemKind::Submenu(submenu.build()?)
            }
            Self::Separator => MenuItemKind::Predefined(PredefinedMenuItem::separator(app)?),
        })
    }
}

#[derive(Clone)]
struct TrayItems {
    show: MenuItem<tauri::Wry>,
    quit: MenuItem<tauri::Wry>,
}

pub struct ShellState {
    cfg: DesktopConfig,
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    main_tid: OnceLock<ThreadId>,
    explicit_quit: AtomicBool,
    tray_enabled: AtomicBool,
    ready: AtomicBool,
    compact_header: AtomicBool,
    bounds_path: PathBuf,
    bounds: Mutex<WindowBounds>,
    tray_items: Arc<Mutex<Option<TrayItems>>>,
    #[cfg_attr(not(windows), allow(dead_code))]
    tray_template: Mutex<Option<(Vec<u8>, u32, u32)>>,
    #[cfg_attr(not(windows), allow(dead_code))]
    tray_watcher_started: AtomicBool,
}

impl ShellState {
    pub fn new(cfg: DesktopConfig, tray_enabled: bool, bounds_path: PathBuf) -> Arc<Self> {
        let mut initial = WindowBounds {
            x: None,
            y: None,
            width: cfg.default_size.0,
            height: cfg.default_size.1,
            maximized: Some(false),
        };
        if let Some(saved) = std::fs::read(&bounds_path)
            .ok()
            .and_then(|raw| serde_json::from_slice::<WindowBounds>(&raw).ok())
            .filter(|s| window::is_valid_size(s.width, s.height, cfg.min_size, cfg.max_size))
        {
            initial = saved;
        }
        let main_tid = OnceLock::new();
        let _ = main_tid.set(std::thread::current().id());
        Arc::new(Self {
            cfg,
            main_tid,
            explicit_quit: AtomicBool::new(false),
            tray_enabled: AtomicBool::new(tray_enabled),
            ready: AtomicBool::new(false),
            compact_header: AtomicBool::new(false),
            bounds_path,
            bounds: Mutex::new(initial),
            tray_items: Arc::new(Mutex::new(None)),
            tray_template: Mutex::new(None),
            tray_watcher_started: AtomicBool::new(false),
        })
    }

    #[allow(dead_code)]
    pub fn with_compact_header(self: &Arc<Self>, compact: bool) -> &Arc<Self> {
        self.compact_header.store(compact, Ordering::SeqCst);
        self
    }

    #[allow(dead_code)]
    pub fn is_compact_header(&self) -> bool {
        self.compact_header.load(Ordering::Relaxed)
    }

    #[allow(dead_code)]
    pub fn set_compact_header(&self, app: &AppHandle, compact: bool) -> tauri::Result<()> {
        self.compact_header.store(compact, Ordering::SeqCst);
        let label = self.cfg.window_label;
        let toolbar_id = self.cfg.toolbar_id;
        self.run_main(app, move |a| {
            #[cfg(target_os = "macos")]
            if let Some(win) = a.get_webview_window(label) {
                macos::unified_with_options(&win, toolbar_id, compact)?;
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (a, label, toolbar_id, compact);
            Ok(())
        })
        .unwrap_or(Ok(()))
    }

    #[allow(dead_code)]
    pub fn is_tray_enabled(&self) -> bool {
        self.tray_enabled.load(Ordering::Relaxed)
    }

    #[allow(dead_code)]
    pub fn is_explicit_quit(&self) -> bool {
        self.explicit_quit.load(Ordering::Relaxed)
    }

    pub fn request_quit(&self, app: &AppHandle) {
        self.explicit_quit.store(true, Ordering::SeqCst);
        app.exit(0);
    }

    pub fn setup_tray(
        self: &Arc<Self>,
        app: &AppHandle,
        icon: Image<'static>,
        enabled: bool,
        show_label: Option<&str>,
        quit_label: Option<&str>,
    ) -> tauri::Result<()> {
        self.tray_enabled.store(enabled, Ordering::SeqCst);
        let exists = app.tray_by_id(self.cfg.tray_id).is_some();
        if !enabled {
            if exists {
                let _ = app.remove_tray_by_id(self.cfg.tray_id);
            }
            if let Ok(mut items) = self.tray_items.lock() {
                *items = None;
            }
            return Ok(());
        }

        let show_txt = show_label.unwrap_or(self.cfg.tray_show_label);
        let quit_txt = quit_label.unwrap_or(self.cfg.tray_quit_label);
        if exists {
            self.update_tray_labels(app, show_txt, quit_txt, Some(self.cfg.tooltip));
            return Ok(());
        }

        let show_item = MenuItem::with_id(app, "show", show_txt, true, None::<&str>)?;
        let quit_item = MenuItem::with_id(app, "quit", quit_txt, true, None::<&str>)?;
        let menu = MenuBuilder::new(app)
            .item(&show_item)
            .separator()
            .item(&quit_item)
            .build()?;

        if let Ok(mut items) = self.tray_items.lock() {
            *items = Some(TrayItems {
                show: show_item,
                quit: quit_item,
            });
        }

        #[cfg(windows)]
        let (tray_icon, used_template) = if windows::is_monochrome_black_rgba(icon.rgba()) {
            let raw = (icon.rgba().to_vec(), icon.width(), icon.height());
            let sz = windows::tray_icon_size();
            let tinted =
                windows::tint_tray_template(&raw.0, raw.1, raw.2, windows::taskbar_is_light(), sz);
            if let Ok(mut tpl) = self.tray_template.lock() {
                *tpl = Some(raw);
            }
            (Image::new_owned(tinted, sz as u32, sz as u32), true)
        } else {
            if let Ok(mut tpl) = self.tray_template.lock() {
                *tpl = None;
            }
            (icon, false)
        };
        #[cfg(not(windows))]
        let tray_icon = icon;

        let me_menu = Arc::clone(self);
        let me_click = Arc::clone(self);
        TrayIconBuilder::with_id(self.cfg.tray_id)
            .icon(tray_icon)
            .icon_as_template(cfg!(target_os = "macos"))
            .tooltip(self.cfg.tooltip)
            .menu(&menu)
            .show_menu_on_left_click(false)
            .on_menu_event(move |app_h, e| match e.id().as_ref() {
                "show" => {
                    let _ = me_menu.open_or_focus(app_h);
                }
                "quit" => {
                    me_menu.request_quit(app_h);
                }
                _ => {}
            })
            .on_tray_icon_event(move |tray, event| {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = event
                {
                    let _ = me_click.open_or_focus(tray.app_handle());
                }
            })
            .build(app)?;

        #[cfg(windows)]
        if used_template && !self.tray_watcher_started.swap(true, Ordering::SeqCst) {
            let weak = Arc::downgrade(self);
            let app_h = app.clone();
            windows::watch_taskbar_theme(move || {
                let Some(me) = weak.upgrade() else {
                    return;
                };
                if !me.tray_enabled.load(Ordering::Relaxed) {
                    return;
                }
                let tpl = me
                    .tray_template
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone();
                let Some((bytes, w, h)) = tpl else {
                    return;
                };
                let tray_id = me.cfg.tray_id;
                let sz = windows::tray_icon_size();
                let tinted =
                    windows::tint_tray_template(&bytes, w, h, windows::taskbar_is_light(), sz);
                let _ = me.run_main(&app_h, move |a| {
                    if let Some(tray) = a.tray_by_id(tray_id) {
                        let _ = tray.set_icon(Some(Image::new_owned(tinted, sz as u32, sz as u32)));
                    }
                });
            });
        }
        Ok(())
    }

    pub fn update_tray_labels(
        &self,
        app: &AppHandle,
        show_label: &str,
        quit_label: &str,
        tooltip: Option<&str>,
    ) {
        let items = self
            .tray_items
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(pair) = items {
            let _ = pair.show.set_text(show_label);
            let _ = pair.quit.set_text(quit_label);
        }
        if let Some((tip, tray)) = tooltip.zip(app.tray_by_id(self.cfg.tray_id)) {
            let _ = tray.set_tooltip(Some(tip));
        }
    }

    /// Replace only the entries between "show" and the separator before "quit".
    #[allow(dead_code)]
    pub fn update_tray_extras(&self, app: &AppHandle, entries: &[TrayEntry]) -> tauri::Result<()> {
        let tray_id = self.cfg.tray_id;
        let items = Arc::clone(&self.tray_items);
        let mut entries = entries.to_vec();
        entries.push(TrayEntry::Separator);
        entries.dedup_by(|a, b| matches!((a, b), (TrayEntry::Separator, TrayEntry::Separator)));
        self.run_main(app, move |app| {
            let Some(tray) = app.tray_by_id(tray_id) else {
                return Ok(());
            };
            let pair = items.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let Some(pair) = pair else {
                return Ok(());
            };
            let mut menu = MenuBuilder::new(app).item(&pair.show);
            for entry in entries {
                menu = menu.item(&entry.build(app)?);
            }
            tray.set_menu(Some(menu.item(&pair.quit).build()?))
        })
        .unwrap_or(Ok(()))
    }

    pub fn current_size(&self) -> WindowSizeSnapshot {
        let guard = self.bounds.lock().unwrap_or_else(|e| e.into_inner());
        let maximized = guard.maximized.unwrap_or(false);
        WindowSizeSnapshot {
            width: guard.width,
            height: guard.height,
            default_width: self.cfg.default_size.0,
            default_height: self.cfg.default_size.1,
            maximized,
            is_default: !maximized
                && window::is_default_size(guard.width, guard.height, self.cfg.default_size),
        }
    }

    pub fn open_or_focus(self: &Arc<Self>, app: &AppHandle) -> tauri::Result<()> {
        let me = Arc::clone(self);
        self.run_main(app, move |a| me.open_or_focus_on_main(a))
            .unwrap_or(Err(tauri::Error::WindowNotFound))
    }

    fn open_or_focus_on_main(self: &Arc<Self>, app: &AppHandle) -> tauri::Result<()> {
        #[cfg(target_os = "macos")]
        {
            let _ = app.set_activation_policy(tauri::ActivationPolicy::Regular);
            let _ = app.show();
        }

        if let Some(win) = app.get_webview_window(self.cfg.window_label) {
            if win.is_minimized().unwrap_or(false) {
                let _ = win.unminimize();
            }
            let _ = win.show();
            let _ = win.set_focus();
            #[cfg(target_os = "macos")]
            let _ = macos::unified_with_options(
                &win,
                self.cfg.toolbar_id,
                self.compact_header.load(Ordering::Relaxed),
            );
            return Ok(());
        }

        let mut win_cfg = app
            .config()
            .app
            .windows
            .iter()
            .find(|w| w.label == self.cfg.window_label)
            .cloned()
            .ok_or(tauri::Error::WindowNotFound)?;
        win_cfg.center = false;

        self.ready.store(false, Ordering::SeqCst);
        let (rect, should_maximize) = self.compute_restored_rect(app);

        let win = WebviewWindowBuilder::from_config(app, &win_cfg)?
            .visible(false)
            .inner_size(f64::from(rect.width), f64::from(rect.height))
            .position(f64::from(rect.x), f64::from(rect.y))
            .build()?;

        #[cfg(target_os = "macos")]
        let _ = macos::unified_with_options(
            &win,
            self.cfg.toolbar_id,
            self.compact_header.load(Ordering::Relaxed),
        );
        #[cfg(windows)]
        windows::configure_webview(&win);

        let me = Arc::clone(self);
        let app_handle = app.clone();
        let win_for_events = win.clone();
        win.on_window_event(move |event| match event {
            WindowEvent::Resized(size) => {
                #[cfg(target_os = "macos")]
                macos::refresh(&win_for_events);
                if !me.ready.load(Ordering::Relaxed)
                    || !win_for_events.is_visible().unwrap_or(false)
                    || win_for_events.is_minimized().unwrap_or(false)
                    || win_for_events.is_fullscreen().unwrap_or(false)
                {
                    return;
                }
                if win_for_events.is_maximized().unwrap_or(false) {
                    me.update_maximized(true);
                    let snap = me.current_size();
                    let _ = app_handle.emit("window-size-changed", snap);
                    return;
                }
                let scale = win_for_events.scale_factor().unwrap_or(1.0);
                let logical = size.to_logical::<u32>(scale);
                let pos = win_for_events
                    .outer_position()
                    .ok()
                    .map(|p| p.to_logical::<i32>(scale));
                me.record_geometry(
                    pos.map(|p| (p.x, p.y)),
                    logical.width,
                    logical.height,
                    false,
                );
                let snap = me.current_size();
                let _ = app_handle.emit("window-size-changed", snap);
            }
            WindowEvent::Moved(pos) => {
                if !me.ready.load(Ordering::Relaxed)
                    || !win_for_events.is_visible().unwrap_or(false)
                    || win_for_events.is_minimized().unwrap_or(false)
                    || win_for_events.is_maximized().unwrap_or(false)
                    || win_for_events.is_fullscreen().unwrap_or(false)
                {
                    return;
                }
                let scale = win_for_events.scale_factor().unwrap_or(1.0);
                let logical = pos.to_logical::<i32>(scale);
                me.record_position(logical.x, logical.y);
            }
            WindowEvent::Focused(true) => {
                #[cfg(target_os = "macos")]
                macos::refresh(&win_for_events);
            }
            WindowEvent::CloseRequested { .. } => {
                me.capture_window_bounds(&win_for_events);
                let tray_alive = me.tray_enabled.load(Ordering::Relaxed);
                let explicit = me.explicit_quit.load(Ordering::Relaxed);
                match lifecycle::close(explicit, me.cfg.separate_core, tray_alive) {
                    lifecycle::Close::Quit => {
                        me.explicit_quit.store(true, Ordering::SeqCst);
                    }
                    lifecycle::Close::DestroyWindow | lifecycle::Close::ExitUi => {
                        me.ready.store(false, Ordering::SeqCst);
                        #[cfg(target_os = "macos")]
                        let _ =
                            app_handle.set_activation_policy(tauri::ActivationPolicy::Accessory);
                    }
                }
            }
            _ => {}
        });

        if should_maximize {
            let _ = win.maximize();
        }
        let _ = win.show();
        let _ = win.set_focus();
        self.ready.store(true, Ordering::SeqCst);
        #[cfg(target_os = "macos")]
        macos::refresh(&win);
        Ok(())
    }

    pub fn toggle_window(self: &Arc<Self>, app: &AppHandle) {
        let is_active = app
            .get_webview_window(self.cfg.window_label)
            .is_some_and(|win| {
                win.is_visible().unwrap_or(false)
                    && !win.is_minimized().unwrap_or(false)
                    && win.is_focused().unwrap_or(false)
            });
        if is_active {
            if let Some(win) = app.get_webview_window(self.cfg.window_label) {
                self.capture_window_bounds(&win);
                if self.is_tray_enabled() {
                    let _ = win.close();
                } else {
                    let _ = win.minimize();
                }
            }
            return;
        }
        let _ = self.open_or_focus(app);
    }

    pub fn reset_window_size(&self, app: &AppHandle) -> tauri::Result<WindowSizeSnapshot> {
        let work = app
            .get_webview_window(self.cfg.window_label)
            .and_then(|win| win.current_monitor().ok().flatten())
            .or_else(|| app.primary_monitor().ok().flatten())
            .map(monitor_to_work_rect)
            .unwrap_or(window::Rect {
                x: 0,
                y: 0,
                width: 1440,
                height: 900,
            });
        let centered = window::center_in_work(self.cfg.default_size, work);
        {
            let mut guard = self.bounds.lock().unwrap_or_else(|e| e.into_inner());
            *guard = WindowBounds {
                x: Some(centered.x),
                y: Some(centered.y),
                width: centered.width,
                height: centered.height,
                maximized: Some(false),
            };
        }
        self.save_bounds();

        self.ready.store(false, Ordering::SeqCst);
        let label = self.cfg.window_label;
        let _ = self.run_main(app, move |a| {
            if let Some(win) = a.get_webview_window(label) {
                if win.is_maximized().unwrap_or(false) {
                    let _ = win.unmaximize();
                }
                let _ = win.set_size(tauri::LogicalSize::new(
                    f64::from(centered.width),
                    f64::from(centered.height),
                ));
                let _ = win.set_position(tauri::LogicalPosition::new(
                    f64::from(centered.x),
                    f64::from(centered.y),
                ));
                #[cfg(target_os = "macos")]
                macos::refresh(&win);
            }
        });
        self.ready.store(true, Ordering::SeqCst);

        let snap = self.current_size();
        let _ = app.emit("window-size-changed", snap);
        Ok(snap)
    }

    fn capture_window_bounds(&self, win: &tauri::WebviewWindow) {
        if win.is_minimized().unwrap_or(false) || win.is_fullscreen().unwrap_or(false) {
            return;
        }
        if win.is_maximized().unwrap_or(false) {
            self.update_maximized(true);
            return;
        }
        let scale = win.scale_factor().unwrap_or(1.0);
        let Ok(size) = win.inner_size() else {
            return;
        };
        let logical = size.to_logical::<u32>(scale);
        let pos = win
            .outer_position()
            .ok()
            .map(|p| p.to_logical::<i32>(scale))
            .map(|p| (p.x, p.y));
        self.record_geometry(pos, logical.width, logical.height, false);
    }

    pub fn handle_run_event(self: &Arc<Self>, app: &AppHandle, event: &RunEvent) {
        #[cfg(not(target_os = "macos"))]
        let _ = app;
        match event {
            RunEvent::ExitRequested { api, code, .. } => {
                if code.is_none()
                    && self.tray_enabled.load(Ordering::Relaxed)
                    && !self.explicit_quit.load(Ordering::Relaxed)
                {
                    api.prevent_exit();
                }
            }
            #[cfg(target_os = "macos")]
            RunEvent::Reopen {
                has_visible_windows,
                ..
            } => {
                if !has_visible_windows {
                    let _ = self.open_or_focus(app);
                }
            }
            _ => {}
        }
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

    fn compute_restored_rect(&self, app: &AppHandle) -> (window::Rect, bool) {
        let saved = *self.bounds.lock().unwrap_or_else(|e| e.into_inner());
        let monitors: Vec<window::Rect> = app
            .available_monitors()
            .unwrap_or_default()
            .into_iter()
            .map(monitor_to_work_rect)
            .collect();
        let primary = app
            .primary_monitor()
            .ok()
            .flatten()
            .map(monitor_to_work_rect);
        window::compute_restore(
            window::Bounds {
                x: saved.x,
                y: saved.y,
                width: saved.width,
                height: saved.height,
                maximized: saved.maximized.unwrap_or(false),
            },
            &monitors,
            primary,
            self.cfg.min_size,
        )
    }

    fn update_maximized(&self, maximized: bool) {
        if let Ok(mut guard) = self.bounds.lock() {
            guard.maximized = Some(maximized);
        }
        self.save_bounds();
    }

    fn record_position(&self, x: i32, y: i32) {
        if let Ok(mut guard) = self.bounds.lock() {
            guard.x = Some(x);
            guard.y = Some(y);
        }
        self.save_bounds();
    }

    fn record_geometry(&self, pos: Option<(i32, i32)>, width: u32, height: u32, maximized: bool) {
        if !window::is_valid_size(width, height, self.cfg.min_size, self.cfg.max_size) {
            return;
        }
        if let Ok(mut guard) = self.bounds.lock() {
            if let Some((x, y)) = pos {
                guard.x = Some(x);
                guard.y = Some(y);
            }
            guard.width = width;
            guard.height = height;
            guard.maximized = Some(maximized);
        }
        self.save_bounds();
    }

    fn save_bounds(&self) {
        let snapshot = *self.bounds.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(dir) = self.bounds_path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(bytes) = serde_json::to_vec_pretty(&snapshot) {
            let tmp = self.bounds_path.with_extension("json.tmp");
            if std::fs::write(&tmp, &bytes).is_ok() {
                let _ = std::fs::rename(&tmp, &self.bounds_path);
            } else {
                let _ = std::fs::write(&self.bounds_path, &bytes);
            }
        }
    }
}

fn monitor_to_work_rect(m: tauri::Monitor) -> window::Rect {
    let scale = m.scale_factor().max(0.5);
    let wa = m.work_area();
    let pos = wa.position.to_logical::<i32>(scale);
    let size = wa.size.to_logical::<u32>(scale);
    window::Rect {
        x: pos.x,
        y: pos.y,
        width: size.width.max(1),
        height: size.height.max(1),
    }
}
