//! The macOS-style menu bar along the top edge, beside the notch.
//!
//! It lives in its own window ("menubar") that never takes activation, so the
//! app it names stays in front, and that sits just above the desktop, below
//! every ordinary window: maximized windows cover it. While one of its menus
//! is open it is raised above everything so the menu isn't hidden.

use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{GetSysColor, COLOR_BACKGROUND};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetClassNameW, GetForegroundWindow, GetWindow, GetWindowLongW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, IsZoomed, PostMessageW,
    SetWindowPos, ShowWindow, WindowFromPoint, GA_ROOT, GWL_EXSTYLE, GW_HWNDNEXT, GW_HWNDPREV,
    HWND_NOTOPMOST, HWND_TOPMOST, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, WM_CLOSE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETDESKWALLPAPER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

pub const SETTING_KEY: &str = "bloom-menubar-enabled";
/// Window height in CSS px: the 30px bar plus room for its menus.
const WINDOW_HEIGHT: f64 = 520.0;
const FOREGROUND_POLL: Duration = Duration::from_millis(250);
/// Height of the bar itself in CSS px (keep in sync with BAR_HEIGHT in MenuBar.tsx).
const BAR_HEIGHT: f64 = 30.0;
/// How often the wallpaper is checked for a change; measuring only follows one.
const WALLPAPER_POLL: Duration = Duration::from_secs(2);

static LAST_FOREGROUND: AtomicIsize = AtomicIsize::new(-1);
/// True while a menu holds the bar above everything.
static RAISED: AtomicBool = AtomicBool::new(false);
/// The bar's window, for the mouse hook, which runs on its own thread.
static BAR_HWND: AtomicIsize = AtomicIsize::new(0);
static APP: OnceLock<AppHandle> = OnceLock::new();
/// The wallpaper last measured (its path, change time, size and the screen
/// it fills) and the brightness under the bar, from 0 (black) to 1 (white).
static WALLPAPER: Mutex<Option<(String, f64)>> = Mutex::new(None);

#[derive(Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ForegroundApp {
    /// 0 for the desktop, which has no window actions.
    pub hwnd: isize,
    pub name: String,
    pub path: String,
    pub maximized: bool,
}

pub fn enabled(app: &AppHandle) -> bool {
    crate::utils::get_setting_str(app, SETTING_KEY).as_deref() == Some("true")
}

fn window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window("menubar")
}

/// Full width of the notch's monitor, from its top edge.
fn place(app: &AppHandle, win: &WebviewWindow) {
    let monitor = app
        .get_webview_window("main")
        .and_then(|main| main.current_monitor().ok().flatten())
        .or_else(|| win.primary_monitor().ok().flatten());
    let Some(monitor) = monitor else {
        return;
    };
    let position = monitor.position();
    let size = monitor.size();
    let height = (WINDOW_HEIGHT * monitor.scale_factor()).round() as u32;
    let _ = win.set_position(tauri::PhysicalPosition::new(position.x, position.y));
    let _ = win.set_size(tauri::PhysicalSize::new(size.width, height));
}

fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..len.max(0) as usize])
}

/// Puts the bar just above the desktop (Progman and the WorkerW windows that
/// host the wallpaper and icons), below every ordinary window.
fn sink(hwnd: HWND) {
    unsafe {
        let Ok(desktop) =
            windows::Win32::UI::WindowsAndMessaging::FindWindowW(w!("Progman"), PCWSTR::null())
        else {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            );
            return;
        };
        let mut below = desktop;
        let above = loop {
            let Ok(prev) = GetWindow(below, GW_HWNDPREV) else {
                break None;
            };
            if prev == hwnd || class_name(prev) == "WorkerW" {
                below = prev;
                continue;
            }
            break Some(prev);
        };
        let topmost = |h: HWND| (GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0) != 0;
        // With no ordinary window above the desktop, the top of the
        // non-topmost band is already the right place.
        let after = match above {
            Some(window) if !topmost(window) => window,
            _ => HWND_NOTOPMOST,
        };
        let _ = SetWindowPos(
            hwnd,
            Some(after),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
        );
    }
}

/// True when the bar has to be put back just above the desktop: Show desktop
/// (Win+D, or minimizing the last window) raises the desktop over it, and a
/// menu that closed without telling the backend can leave it topmost.
fn needs_sink(hwnd: HWND) -> bool {
    unsafe {
        if (GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0) != 0 {
            return true;
        }
        let Ok(desktop) =
            windows::Win32::UI::WindowsAndMessaging::FindWindowW(w!("Progman"), PCWSTR::null())
        else {
            return false;
        };
        // Walking down from the bar must reach the desktop.
        let mut next = hwnd;
        for _ in 0..8192 {
            match GetWindow(next, GW_HWNDNEXT) {
                Ok(window) if !window.0.is_null() => {
                    if window == desktop {
                        return false;
                    }
                    next = window;
                }
                _ => return true,
            }
        }
        false
    }
}

/// Until the page sends its own region, only the bar's strip takes input, so
/// the transparent rest of the window never swallows clicks at the top of
/// the screen.
fn bar_region(win: &WebviewWindow) {
    use windows::Win32::Graphics::Gdi::{CreateRectRgn, DeleteObject, SetWindowRgn};
    let (Ok(hwnd), Ok(size), Ok(scale)) = (win.hwnd(), win.outer_size(), win.scale_factor()) else {
        return;
    };
    unsafe {
        let region = CreateRectRgn(0, 0, size.width as i32, (30.0 * scale).ceil() as i32);
        if SetWindowRgn(hwnd, Some(region), true) == 0 {
            let _ = DeleteObject(region.into());
        }
    }
}

fn show(app: &AppHandle) {
    let Some(win) = window(app) else {
        return;
    };
    place(app, &win);
    bar_region(&win);
    let _ = win.show();
    if let Ok(hwnd) = win.hwnd() {
        // Showing rebuilds the extended style with the click-through bit
        // (see setup); the bar takes clicks.
        crate::utils::set_click_through(hwnd, false);
        // A tool window: never in Alt+Tab or the taskbar.
        crate::utils::update_window_ex_style(hwnd, |ex| {
            (ex | windows::Win32::UI::WindowsAndMessaging::WS_EX_TOOLWINDOW.0)
                & !windows::Win32::UI::WindowsAndMessaging::WS_EX_APPWINDOW.0
        });
        sink(hwnd);
    }
}

/// Fits the bar to its monitor again after a display change (resolution,
/// scale, monitors plugged in or out).
pub fn reposition(app: &AppHandle) {
    if !enabled(app) {
        return;
    }
    let Some(win) = window(app) else {
        return;
    };
    if win.is_visible().unwrap_or(false) {
        place(app, &win);
        if let Ok(hwnd) = win.hwnd() {
            if !RAISED.load(Ordering::Relaxed) {
                sink(hwnd);
            }
        }
    }
}

/// Called by the low-level mouse hook on every button press. The bar can't
/// see a press outside its window, so an open menu would stay open (and the
/// bar above every window) after a click elsewhere in the same app; this
/// closes it.
pub fn press(point: POINT) {
    if !RAISED.load(Ordering::Relaxed) {
        return;
    }
    let bar = BAR_HWND.load(Ordering::Relaxed);
    if bar == 0 {
        return;
    }
    let target = unsafe { GetAncestor(WindowFromPoint(point), GA_ROOT) };
    if target.0 as isize == bar {
        return;
    }
    // Cleared here so the watchdog puts the bar back even if the page never
    // answers.
    RAISED.store(false, Ordering::Relaxed);
    if let Some(app) = APP.get().cloned() {
        // Off the hook thread: a low-level hook must return quickly.
        std::thread::spawn(move || {
            let _ = app.emit_to("menubar", "menubar-dismiss", ());
        });
    }
}

pub fn setup(app: &AppHandle) {
    let _ = APP.set(app.clone());
    if let Some(win) = window(app) {
        if let Ok(hwnd) = win.hwnd() {
            BAR_HWND.store(hwnd.0 as isize, Ordering::Relaxed);
        }
        // Like the notch and the dock: sized first, then made layered through
        // tao's ignore-cursor flag while still hidden. Every style rebuild then
        // keeps it layered, so its region stays transparent. Making it
        // layered later, while visible, puts Windows in LWA_ALPHA mode, which
        // paints a light backing under the transparent parts of the bar.
        place(app, &win);
        let _ = win.set_ignore_cursor_events(true);
        crate::utils::watch_layered_surface(&win);
    }
    if enabled(app) {
        show(app);
    }
    let handle = app.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(FOREGROUND_POLL);
        if crate::state::SHUTTING_DOWN.load(Ordering::Relaxed) {
            return;
        }
        if !enabled(&handle) {
            LAST_FOREGROUND.store(-1, Ordering::Relaxed);
            continue;
        }
        if !RAISED.load(Ordering::Relaxed) {
            if let Some(hwnd) = window(&handle).and_then(|win| win.hwnd().ok()) {
                if unsafe { IsWindowVisible(hwnd).as_bool() } && needs_sink(hwnd) {
                    sink(hwnd);
                }
            }
        }
        let Some(app) = foreground_app() else {
            continue;
        };
        // Only the window and its maximized state are tracked here; the name
        // comes with them.
        let key = app.hwnd ^ ((app.maximized as isize) << 62);
        if LAST_FOREGROUND.swap(key, Ordering::Relaxed) != key {
            let _ = handle.emit_to("menubar", "menubar-foreground", app);
        }
    });
    let handle = app.clone();
    std::thread::spawn(move || loop {
        if crate::state::SHUTTING_DOWN.load(Ordering::Relaxed) {
            return;
        }
        if enabled(&handle) {
            update_wallpaper_brightness(&handle);
        }
        std::thread::sleep(WALLPAPER_POLL);
    });
}

/// The current wallpaper image, or None for a solid colour background. A
/// wallpaper whose source file is gone (a slideshow, Spotlight, a deleted
/// picture) is still on disk as the shell's transcoded copy.
fn wallpaper_path() -> Option<PathBuf> {
    let mut buf = [0u16; 520];
    unsafe {
        SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            buf.len() as u32,
            Some(buf.as_mut_ptr().cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .ok()?;
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    if len == 0 {
        return None;
    }
    let path = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
    if path.is_file() {
        return Some(path);
    }
    let transcoded = PathBuf::from(std::env::var_os("APPDATA")?)
        .join(r"Microsoft\Windows\Themes\TranscodedWallpaper");
    transcoded.is_file().then_some(transcoded)
}

/// Perceived brightness of an sRGB colour, from 0 to 1.
fn luma(r: u8, g: u8, b: u8) -> f64 {
    (0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64) / 255.0
}

/// Mean brightness of what a wallpaper shown with "Fill" puts under the top
/// `strip` px of a `width` × `height` screen: the image is scaled to cover
/// the screen and centred, and what overflows is cropped. Other fit modes
/// differ little along the top edge. Samples a grid rather than every pixel.
pub fn top_strip_brightness(image: &image::RgbImage, width: f64, height: f64, strip: f64) -> f64 {
    let (iw, ih) = (image.width() as f64, image.height() as f64);
    if iw < 1.0 || ih < 1.0 || width <= 0.0 || height <= 0.0 {
        return 0.0;
    }
    let scale = (width / iw).max(height / ih);
    let x0 = (iw * scale - width) / 2.0 / scale;
    let y0 = (ih * scale - height) / 2.0 / scale;
    let x1 = (x0 + width / scale).min(iw);
    let y1 = (y0 + strip.max(1.0) / scale).clamp(y0 + 1.0, ih);
    let step_x = ((x1 - x0) / 240.0).max(1.0);
    let step_y = ((y1 - y0) / 12.0).max(1.0);
    let (mut sum, mut count) = (0.0, 0u32);
    let mut y = y0;
    while y < y1 {
        let mut x = x0;
        while x < x1 {
            let pixel = image.get_pixel(x as u32, y as u32);
            sum += luma(pixel[0], pixel[1], pixel[2]);
            count += 1;
            x += step_x;
        }
        y += step_y;
    }
    if count == 0 {
        0.0
    } else {
        sum / count as f64
    }
}

/// Measures the wallpaper under the bar when it (or the screen) changed, and
/// tells the bar, which turns its text dark on a light wallpaper.
fn update_wallpaper_brightness(app: &AppHandle) {
    let Some(monitor) = window(app).and_then(|win| win.current_monitor().ok().flatten()) else {
        return;
    };
    let (width, height) = (monitor.size().width as f64, monitor.size().height as f64);
    let strip = BAR_HEIGHT * monitor.scale_factor();
    let path = wallpaper_path();
    let stamp = path
        .as_ref()
        .and_then(|path| std::fs::metadata(path).ok())
        .map(|meta| {
            let modified = meta
                .modified()
                .ok()
                .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
                .map_or(0, |since| since.as_millis());
            format!("{modified}:{}", meta.len())
        });
    let solid = unsafe { GetSysColor(COLOR_BACKGROUND) };
    let key = match (&path, stamp) {
        (Some(path), Some(stamp)) => format!("{}|{stamp}|{width}x{height}", path.display()),
        _ => format!("solid|{solid}"),
    };
    if WALLPAPER
        .lock()
        .ok()
        .and_then(|last| last.as_ref().map(|(last, _)| *last == key))
        == Some(true)
    {
        return;
    }
    let brightness = match &path {
        Some(path) => {
            let Some(image) = image::ImageReader::open(path)
                .ok()
                .and_then(|reader| reader.with_guessed_format().ok())
                .and_then(|reader| reader.decode().ok())
            else {
                return;
            };
            top_strip_brightness(&image.to_rgb8(), width, height, strip)
        }
        // COLORREF: 0x00BBGGRR.
        None => luma(solid as u8, (solid >> 8) as u8, (solid >> 16) as u8),
    };
    if let Ok(mut last) = WALLPAPER.lock() {
        *last = Some((key, brightness));
    }
    let _ = app.emit_to("menubar", "menubar-wallpaper", brightness);
}

/// The brightness last measured under the bar, if any yet.
#[tauri::command]
pub fn menubar_wallpaper_brightness() -> Option<f64> {
    WALLPAPER
        .lock()
        .ok()
        .and_then(|last| last.as_ref().map(|(_, brightness)| *brightness))
}

/// The app in front, ignoring Bloom's own windows and the shell's taskbar.
fn foreground_app() -> Option<ForegroundApp> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == std::process::id() {
            return None;
        }
        let class = class_name(hwnd);
        if matches!(class.as_str(), "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") {
            return None;
        }
        let path = crate::commands::process_image_path(pid).unwrap_or_default();
        if matches!(class.as_str(), "Progman" | "WorkerW") {
            return Some(ForegroundApp {
                hwnd: 0,
                name: "Explorer".into(),
                path,
                maximized: false,
            });
        }
        let file = path.rsplit('\\').next().unwrap_or("").to_lowercase();
        // Store apps run inside ApplicationFrameHost; their title names them.
        let name = if file == "applicationframehost.exe" || path.is_empty() {
            let mut buf = [0u16; 256];
            let len = GetWindowTextW(hwnd, &mut buf);
            let title = String::from_utf16_lossy(&buf[..len.max(0) as usize]);
            title
                .rsplit(" - ")
                .next()
                .unwrap_or(&title)
                .trim()
                .to_string()
        } else {
            crate::commands::app_display_name(&path, None)
        };
        Some(ForegroundApp {
            hwnd: hwnd.0 as isize,
            name,
            path,
            maximized: IsZoomed(hwnd).as_bool(),
        })
    }
}

#[derive(Clone, Copy, Default, Serialize)]
pub struct NetworkState {
    pub wifi: bool,
    pub wired: bool,
}

/// Which kinds of physical adapter are connected. Read from the interface
/// table rather than the WLAN API: since Windows 11 the WLAN API hides the
/// connection from apps without location access, so a connected Wi-Fi would
/// look disconnected.
#[tauri::command]
pub fn menubar_network() -> NetworkState {
    use windows::Win32::NetworkManagement::IpHelper::{
        FreeMibTable, GetIfTable2, MIB_IF_ROW2, MIB_IF_TABLE2,
    };
    use windows::Win32::NetworkManagement::Ndis::{IfOperStatusUp, MediaConnectStateConnected};
    const IF_TYPE_ETHERNET_CSMACD: u32 = 6;
    const IF_TYPE_IEEE80211: u32 = 71;
    let mut state = NetworkState::default();
    unsafe {
        let mut out = std::mem::MaybeUninit::<*mut MIB_IF_TABLE2>::uninit();
        if GetIfTable2(out.as_mut_ptr()).is_err() {
            return state;
        }
        let Some(table) = std::ptr::NonNull::new(out.assume_init()) else {
            return state;
        };
        let table_ptr = table.as_ptr();
        // `Table` is declared with one element but holds `NumEntries` rows.
        let rows = std::slice::from_raw_parts(
            std::ptr::addr_of!((*table_ptr).Table).cast::<MIB_IF_ROW2>(),
            table.as_ref().NumEntries as usize,
        );
        for row in rows {
            // Bit 0 of the flags: HardwareInterface, which leaves out virtual
            // adapters (Hyper-V, VPNs).
            let hardware = row.InterfaceAndOperStatusFlags._bitfield & 1 != 0;
            let up = row.OperStatus == IfOperStatusUp
                && row.MediaConnectState == MediaConnectStateConnected;
            if hardware && up {
                match row.Type {
                    IF_TYPE_IEEE80211 => state.wifi = true,
                    IF_TYPE_ETHERNET_CSMACD => state.wired = true,
                    _ => {}
                }
            }
        }
        FreeMibTable(table_ptr as *const _);
        state
    }
}

#[tauri::command]
pub fn menubar_foreground() -> Option<ForegroundApp> {
    foreground_app()
}

#[tauri::command]
pub fn set_menubar_enabled(app: AppHandle, enabled: bool) {
    if enabled {
        LAST_FOREGROUND.store(-1, Ordering::Relaxed);
        show(&app);
    } else if let Some(win) = window(&app) {
        let _ = win.hide();
    }
}

/// Raised above everything while a menu is open, back below the windows after.
#[tauri::command]
pub fn set_menubar_raised(window: tauri::Window, raised: bool) {
    let Ok(hwnd) = window.hwnd() else {
        return;
    };
    RAISED.store(raised, Ordering::Relaxed);
    if raised {
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    } else {
        unsafe {
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
        sink(hwnd);
    }
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WindowAction {
    Minimize,
    Maximize,
    Close,
    SnapLeft,
    SnapRight,
    HideApp,
    QuitApp,
}

/// Windows of the shell (desktop, taskbar) that live in explorer.exe next to
/// File Explorer's own windows. Closing the desktop opens the Shut Down
/// Windows dialog, so the app actions must never touch them.
fn is_shell_window(class: &str) -> bool {
    matches!(
        class,
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
    )
}

/// The app windows of the process that owns `hwnd`: visible, unowned,
/// top-level windows that are neither tool windows nor part of the shell.
/// Store apps all share ApplicationFrameHost, so for them only `hwnd` itself
/// counts; otherwise quitting one would close every Store app.
fn process_windows(hwnd: HWND) -> Vec<HWND> {
    use windows::core::BOOL;
    use windows::Win32::Foundation::LPARAM;
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindow, GW_OWNER};
    unsafe extern "system" fn collect(window: HWND, data: LPARAM) -> BOOL {
        let (pid, found) = &mut *(data.0 as *mut (u32, Vec<HWND>));
        let mut owner_pid = 0u32;
        GetWindowThreadProcessId(window, Some(&mut owner_pid));
        if owner_pid != *pid || !IsWindowVisible(window).as_bool() {
            return true.into();
        }
        let owned = GetWindow(window, GW_OWNER).is_ok_and(|owner| !owner.0.is_null());
        let tool = (GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0) != 0;
        if !owned && !tool && !is_shell_window(&class_name(window)) {
            found.push(window);
        }
        true.into()
    }
    unsafe {
        if is_shell_window(&class_name(hwnd)) {
            return Vec::new();
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let host = crate::commands::process_image_path(pid)
            .unwrap_or_default()
            .to_lowercase()
            .ends_with("\\applicationframehost.exe");
        if host {
            return vec![hwnd];
        }
        let mut data: (u32, Vec<HWND>) = (pid, Vec::new());
        let _ = EnumWindows(Some(collect), LPARAM(&mut data as *mut _ as isize));
        data.1
    }
}

/// Moves a window onto the left or right half of its monitor's work area.
fn snap(hwnd: HWND, right: bool) {
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    };
    unsafe {
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let monitor = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return;
        }
        let RECT {
            left,
            top,
            right: area_right,
            bottom,
        } = info.rcWork;
        let half = (area_right - left) / 2;
        let x = if right { left + half } else { left };
        let _ = ShowWindow(hwnd, SW_RESTORE);
        let _ = SetWindowPos(
            hwnd,
            None,
            x,
            top,
            half,
            bottom - top,
            SWP_NOACTIVATE | windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
        );
    }
}

#[tauri::command]
pub fn menubar_window_action(hwnd: isize, action: WindowAction) -> Result<(), String> {
    let hwnd = HWND(hwnd as *mut _);
    unsafe {
        if hwnd.0.is_null() || !IsWindow(Some(hwnd)).as_bool() {
            return Err("This window is no longer open.".into());
        }
        if is_shell_window(&class_name(hwnd)) {
            return Err("The desktop has no window actions.".into());
        }
        match action {
            WindowAction::Minimize => {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
            WindowAction::Maximize => {
                let show = if IsZoomed(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
                    SW_RESTORE
                } else {
                    SW_MAXIMIZE
                };
                let _ = ShowWindow(hwnd, show);
            }
            WindowAction::Close => {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, Default::default(), Default::default());
            }
            WindowAction::SnapLeft => snap(hwnd, false),
            WindowAction::SnapRight => snap(hwnd, true),
            WindowAction::HideApp => {
                for window in process_windows(hwnd) {
                    let _ = ShowWindow(window, SW_MINIMIZE);
                }
            }
            WindowAction::QuitApp => {
                for window in process_windows(hwnd) {
                    let _ = PostMessageW(
                        Some(window),
                        WM_CLOSE,
                        Default::default(),
                        Default::default(),
                    );
                }
            }
        }
    }
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PowerAction {
    Sleep,
    Restart,
    Shutdown,
    Lock,
    SignOut,
}

fn run_hidden(program: &str, args: &[&str]) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new(program)
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn menubar_power(action: PowerAction) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || match action {
        PowerAction::Sleep => unsafe {
            // Hibernate stays off, so this always sleeps.
            if windows::Win32::System::Power::SetSuspendState(false, false, false) {
                Ok(())
            } else {
                Err("Windows could not go to sleep.".into())
            }
        },
        PowerAction::Restart => run_hidden("shutdown.exe", &["/r", "/t", "0"]),
        PowerAction::Shutdown => run_hidden("shutdown.exe", &["/s", "/t", "0"]),
        PowerAction::SignOut => run_hidden("shutdown.exe", &["/l"]),
        PowerAction::Lock => run_hidden("rundll32.exe", &["user32.dll,LockWorkStation"]),
    })
    .await
    .map_err(|e| e.to_string())?
}

/// Pages of the Settings app the bar opens, e.g. `about` or `nightlight`.
fn valid_settings_page(page: &str) -> bool {
    !page.is_empty()
        && page.len() <= 48
        && page
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn shell_open(target: &str) {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let target: Vec<u16> = target.encode_utf16().chain(Some(0)).collect();
    unsafe {
        let _ = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(target.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

#[tauri::command]
pub fn menubar_open_settings_page(page: String) -> Result<(), String> {
    if !valid_settings_page(&page) {
        return Err("Unknown settings page.".into());
    }
    shell_open(&format!("ms-settings:{page}"));
    Ok(())
}

#[tauri::command]
pub fn menubar_show_in_explorer(path: String) -> Result<(), String> {
    if !std::path::Path::new(&path).is_file() {
        return Err("This app's file was not found.".into());
    }
    run_hidden("explorer.exe", &[&format!("/select,{path}")])
}

/// Opens Sticky Notes: the classic Store app when it is installed, otherwise
/// the new Sticky Notes that ships with OneNote.
#[tauri::command]
pub fn menubar_open_sticky_notes() -> Result<(), String> {
    let classic = std::env::var("LOCALAPPDATA")
        .map(|dir| {
            std::path::Path::new(&dir)
                .join("Packages")
                .join("Microsoft.MicrosoftStickyNotes_8wekyb3d8bbwe")
                .is_dir()
        })
        .unwrap_or(false);
    let app_id = if classic {
        "Microsoft.MicrosoftStickyNotes_8wekyb3d8bbwe!App"
    } else {
        "Microsoft.Office.OneNote.MemoryPreview"
    };
    run_hidden("explorer.exe", &[&format!("shell:AppsFolder\\{app_id}")])
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ShellPanel {
    Search,
    QuickSettings,
}

/// Opens a Windows panel through its shortcut (Win+S, Win+A).
#[tauri::command]
pub fn menubar_open_panel(panel: ShellPanel) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
        VIRTUAL_KEY, VK_LWIN,
    };
    let key = VIRTUAL_KEY(match panel {
        ShellPanel::Search => b'S',
        ShellPanel::QuickSettings => b'A',
    } as u16);
    let input = |vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    let inputs = [
        input(VK_LWIN, KEYBD_EVENT_FLAGS(0)),
        input(key, KEYBD_EVENT_FLAGS(0)),
        input(key, KEYEVENTF_KEYUP),
        input(VK_LWIN, KEYEVENTF_KEYUP),
    ];
    unsafe {
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_pages_are_plain_names() {
        assert!(valid_settings_page("about"));
        assert!(valid_settings_page("network-airplanemode"));
        assert!(!valid_settings_page(""));
        assert!(!valid_settings_page("about&calc"));
        assert!(!valid_settings_page("../windowsupdate"));
        assert!(!valid_settings_page("About"));
    }

    #[test]
    fn shell_windows_are_left_alone() {
        assert!(is_shell_window("Progman"));
        assert!(is_shell_window("Shell_TrayWnd"));
        assert!(!is_shell_window("CabinetWClass"));
    }
}

#[cfg(test)]
mod wallpaper_tests {
    use super::top_strip_brightness;

    fn halves(width: u32, height: u32, top: u8, bottom: u8) -> image::RgbImage {
        image::RgbImage::from_fn(width, height, |_, y| {
            let v = if y < height / 2 { top } else { bottom };
            image::Rgb([v, v, v])
        })
    }

    #[test]
    fn white_and_black_wallpapers() {
        let white = image::RgbImage::from_pixel(64, 36, image::Rgb([255, 255, 255]));
        let black = image::RgbImage::from_pixel(64, 36, image::Rgb([0, 0, 0]));
        assert!((top_strip_brightness(&white, 1920.0, 1080.0, 30.0) - 1.0).abs() < 1e-9);
        assert!(top_strip_brightness(&black, 1920.0, 1080.0, 30.0).abs() < 1e-9);
    }

    #[test]
    fn reads_only_the_top_strip() {
        // Light sky over dark ground: the bar sits on the sky.
        let image = halves(160, 90, 240, 20);
        assert!(top_strip_brightness(&image, 1920.0, 1080.0, 30.0) > 0.9);
        let image = halves(160, 90, 20, 240);
        assert!(top_strip_brightness(&image, 1920.0, 1080.0, 30.0) < 0.1);
    }

    #[test]
    fn fill_crops_a_tall_image_from_its_middle() {
        // A square image filling a wide screen loses its top and bottom; the
        // bar then sits a quarter of the way down, here still in the top half.
        let image = halves(100, 100, 250, 0);
        assert!(top_strip_brightness(&image, 1600.0, 900.0, 30.0) > 0.9);
        // A very tall one shows only its middle, where it turns dark.
        let image = image::RgbImage::from_fn(10, 1000, |_, y| {
            let v = if y < 480 { 250 } else { 0 };
            image::Rgb([v, v, v])
        });
        assert!(top_strip_brightness(&image, 1920.0, 1080.0, 30.0) < 0.1);
    }

    #[test]
    fn empty_inputs_are_dark() {
        let image = image::RgbImage::new(0, 0);
        assert_eq!(top_strip_brightness(&image, 1920.0, 1080.0, 30.0), 0.0);
    }
}
