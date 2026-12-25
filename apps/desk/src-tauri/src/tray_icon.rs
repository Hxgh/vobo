use tauri::image::Image;
use vobo_proto::{CoreStatus, RunState};

/// Visual state rendered into the system tray / menu bar split-fork mark.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayState {
    Idle,
    Starting { step: u8 },
    Active,
    Degraded,
}

/// Maps CoreStatus into a tray visual state without dropping residential-only runs.
pub fn state(status: &CoreStatus) -> TrayState {
    if status.state == RunState::Stopped {
        return TrayState::Idle;
    }
    if status.state == RunState::Starting {
        return TrayState::Starting { step: 0 };
    }
    let any_failed = (status.default_channel.locked
        && status.default_channel.locked_reason.is_some())
        || status
            .residential_channels
            .iter()
            .any(|ch| ch.locked && ch.locked_reason.is_some());
    if status.state == RunState::Degraded || any_failed {
        return TrayState::Degraded;
    }
    let any_verifying = (status.default_channel.running
        && status.default_channel.locked
        && status.default_channel.locked_reason.is_none())
        || status
            .residential_channels
            .iter()
            .any(|ch| ch.running && ch.locked && ch.locked_reason.is_none());
    if any_verifying {
        return TrayState::Starting { step: 0 };
    }
    let any_active = (status.default_channel.running && !status.default_channel.locked)
        || status
            .residential_channels
            .iter()
            .any(|ch| ch.running && !ch.locked);
    if any_active {
        TrayState::Active
    } else {
        TrayState::Idle
    }
}

/// Per-branch opacity (primary, isolated) keeping the A1 split-fork silhouette intact.
fn branch_alphas(visual: TrayState, light_ink: bool) -> [u8; 2] {
    match visual {
        TrayState::Active => [255, 255],
        TrayState::Idle => {
            let a = if light_ink { 132 } else { 122 };
            [a, a]
        }
        // Keep the primary trunk bright and dim the isolated branch on fault.
        TrayState::Degraded => [255, 72],
        TrayState::Starting { step } => {
            let isolated = [92u8, 174, 255, 174][(step % 4) as usize];
            [255, isolated]
        }
    }
}

// Convex decomposition of the 64x64 A1 split-fork mark (stroke-width 9, butt cap, miter join).
const PRIMARY_QUADS: [[(f32, f32); 4]; 3] = [
    [(8.0, 27.5), (20.136, 27.5), (23.864, 36.5), (8.0, 36.5)],
    [(20.136, 27.5), (36.136, 11.5), (39.864, 20.5), (23.864, 36.5)],
    [(36.136, 11.5), (56.0, 11.5), (56.0, 20.5), (39.864, 20.5)],
];

const ISOLATED_QUADS: [[(f32, f32); 4]; 2] = [
    [(33.182, 36.818), (39.864, 43.5), (36.136, 52.5), (26.818, 43.182)],
    [(39.864, 43.5), (56.0, 43.5), (56.0, 52.5), (36.136, 52.5)],
];

fn point_in_quad(px: f32, py: f32, quad: [(f32, f32); 4]) -> bool {
    let mut pos = false;
    let mut neg = false;
    for i in 0..4 {
        let (x1, y1) = quad[i];
        let (x2, y2) = quad[(i + 1) % 4];
        let cross = (x2 - x1) * (py - y1) - (y2 - y1) * (px - x1);
        if cross > 0.0 {
            pos = true;
        } else if cross < 0.0 {
            neg = true;
        }
        if pos && neg {
            return false;
        }
    }
    true
}

/// Coverage (0.0..=1.0) via 4x4 supersampling, keeping the mark centered to match 28px at 36px.
fn coverage(x: usize, y: usize, size: usize, quads: &[[(f32, f32); 4]]) -> f32 {
    let scale = (size as f32 * (28.0 / 36.0)) / 48.0;
    let half = size as f32 * 0.5;
    let mut hits = 0u32;
    for sy in 0..4 {
        let wy = ((y as f32 + (sy as f32 + 0.5) * 0.25) - half) / scale + 32.0;
        for sx in 0..4 {
            let wx = ((x as f32 + (sx as f32 + 0.5) * 0.25) - half) / scale + 32.0;
            if quads.iter().any(|q| point_in_quad(wx, wy, *q)) {
                hits += 1;
            }
        }
    }
    hits as f32 / 16.0
}

fn rasterize(visual: TrayState, size: usize, rgb: [u8; 3], light_ink: bool) -> Vec<u8> {
    let mut rgba = vec![0u8; size * size * 4];
    let [primary_alpha, isolated_alpha] = branch_alphas(visual, light_ink);
    for y in 0..size {
        for x in 0..size {
            let c_primary = coverage(x, y, size, &PRIMARY_QUADS);
            let c_isolated = coverage(x, y, size, &ISOLATED_QUADS);
            let a = (c_primary * primary_alpha as f32)
                .max(c_isolated * isolated_alpha as f32)
                .round()
                .clamp(0.0, 255.0) as u8;
            if a == 0 {
                continue;
            }
            let i = (y * size + x) * 4;
            rgba[i] = rgb[0];
            rgba[i + 1] = rgb[1];
            rgba[i + 2] = rgb[2];
            rgba[i + 3] = a;
        }
    }
    rgba
}

#[cfg(windows)]
fn windows_size() -> usize {
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSMICON};
    // SAFETY: GetSystemMetrics has no preconditions.
    let raw = unsafe { GetSystemMetrics(SM_CXSMICON) };
    if raw <= 0 { 32 } else { (raw as usize).clamp(16, 64) }
}

#[cfg(windows)]
fn windows_light_taskbar() -> bool {
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
    let key: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize\0"
        .encode_utf16()
        .collect();
    let value: Vec<u16> = "SystemUsesLightTheme\0".encode_utf16().collect();
    let mut data: u32 = 0;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: key/value are NUL-terminated UTF-16 buffers; data/size match RRF_RT_REG_DWORD.
    let err = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            (&mut data as *mut u32).cast(),
            &mut size,
        )
    };
    err == 0 && data != 0
}

pub fn render(visual: TrayState) -> Image<'static> {
    #[cfg(windows)]
    let (size, rgb, light_ink) = {
        let light = windows_light_taskbar();
        let rgb = if light { [17, 21, 19] } else { [248, 250, 252] };
        (windows_size(), rgb, !light)
    };
    #[cfg(not(windows))]
    let (size, rgb, light_ink) = (36usize, [0u8, 0, 0], false);
    let rgba = rasterize(visual, size, rgb, light_ink);
    Image::new_owned(rgba, size as u32, size as u32)
}

#[cfg(target_os = "macos")]
pub fn reduce_motion() -> bool {
    use objc2::msg_send;
    use objc2::runtime::{AnyClass, AnyObject};
    let Some(cls) = AnyClass::get(c"NSWorkspace") else {
        return false;
    };
    // SAFETY: NSWorkspace.sharedWorkspace and accessibilityDisplayShouldReduceMotion are AppKit selectors.
    unsafe {
        let ws: *mut AnyObject = msg_send![cls, sharedWorkspace];
        if ws.is_null() {
            return false;
        }
        msg_send![ws, accessibilityDisplayShouldReduceMotion]
    }
}

#[cfg(not(target_os = "macos"))]
pub fn reduce_motion() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use vobo_proto::ChannelStatus;

    #[test]
    fn state_distinguishes_residential_and_locked() {
        let mut status = CoreStatus {
            state: RunState::Running,
            ..Default::default()
        };
        assert_eq!(state(&status), TrayState::Idle);
        status.residential_channels.push(ChannelStatus {
            id: "r1".into(),
            running: true,
            locked: false,
            ..Default::default()
        });
        assert_eq!(state(&status), TrayState::Active);
        status.residential_channels[0].locked = true;
        assert_eq!(state(&status), TrayState::Starting { step: 0 });
        status.residential_channels[0].locked_reason = Some(vobo_proto::DiagnosticLayer::Residential);
        assert_eq!(state(&status), TrayState::Degraded);
        // Abnormal channel exit with locked_reason stays Degraded even if running is false.
        status.residential_channels[0].running = false;
        assert_eq!(state(&status), TrayState::Degraded);
        // Stopped global state always wins over stale channel flags.
        status.state = RunState::Stopped;
        assert_eq!(state(&status), TrayState::Idle);
        // Starting takes precedence over channel lock flags.
        status.state = RunState::Starting;
        assert_eq!(state(&status), TrayState::Starting { step: 0 });
        status.state = RunState::Degraded;
        status.residential_channels.clear();
        assert_eq!(state(&status), TrayState::Degraded);
    }

    #[test]
    fn rasterize_keeps_split_gap_and_distinct_alphas() {
        let active = rasterize(TrayState::Active, 36, [0, 0, 0], false);
        let idle = rasterize(TrayState::Idle, 36, [0, 0, 0], false);
        let verifying = rasterize(TrayState::Starting { step: 0 }, 36, [0, 0, 0], false);
        let degraded = rasterize(TrayState::Degraded, 36, [0, 0, 0], false);
        let px = |buf: &[u8], x: usize, y: usize| buf[(y * 36 + x) * 4 + 3];
        // Trunk (left-center), upper branch (right-top), lower branch (right-bottom).
        assert_eq!(px(&active, 8, 18), 255);
        assert_eq!(px(&active, 27, 9), 255);
        assert_eq!(px(&active, 27, 27), 255);
        // Disconnect gap between primary diagonal and isolated branch stays transparent.
        assert_eq!(px(&active, 15, 21), 0);
        assert_eq!(px(&idle, 8, 18), 122);
        assert_eq!(px(&idle, 27, 27), 122);
        assert_eq!(px(&verifying, 8, 18), 255);
        assert_eq!(px(&verifying, 27, 27), 92);
        assert_eq!(px(&degraded, 8, 18), 255);
        assert_eq!(px(&degraded, 27, 9), 255);
        assert_eq!(px(&degraded, 27, 27), 72);
    }

    #[test]
    fn rasterize_is_symmetrically_centered() {
        let active = rasterize(TrayState::Active, 36, [0, 0, 0], false);
        let (mut min_x, mut max_x, mut min_y, mut max_y) = (36, 0, 36, 0);
        for y in 0..36 {
            for x in 0..36 {
                if active[(y * 36 + x) * 4 + 3] > 0 {
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
            }
        }
        assert_eq!(min_x, 35 - max_x);
        assert_eq!(min_y, 35 - max_y);
    }
}
