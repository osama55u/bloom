//! Screenshots as their own section of the notch.
//!
//! Windows 11 saves every screenshot (Print Screen, Win+Print Screen and, by
//! default, the Snipping Tool's Win+Shift+S) to the Screenshots known folder.
//! This module lists that folder for the section and watches it while
//! `bloom-screenshots-in-notch` is on, emitting `screenshot-taken` once a new
//! file has finished being written. Files are only read, never changed.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};

const SETTING_KEY: &str = "bloom-screenshots-in-notch";
const POLL_INTERVAL: Duration = Duration::from_millis(800);
const IDLE_INTERVAL: Duration = Duration::from_secs(2);
/// The section shows the newest screenshots only.
const LIST_LIMIT: usize = 24;
const SCREENSHOT_EXTS: [&str; 3] = ["png", "jpg", "jpeg"];

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct Screenshot {
    pub path: String,
    /// Last write time, Unix milliseconds.
    pub modified_ms: i64,
    pub size: u64,
}

/// The Screenshots known folder (it can be moved in Explorer), or
/// Pictures\Screenshots when Windows does not report one.
pub fn screenshots_dir() -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Screenshots, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    let known = unsafe {
        SHGetKnownFolderPath(&FOLDERID_Screenshots, KF_FLAG_DEFAULT, None)
            .ok()
            .and_then(|path| {
                let result = path.to_string().ok();
                CoTaskMemFree(Some(path.0 as *const core::ffi::c_void));
                result
            })
    };
    known
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .map(|home| PathBuf::from(home).join("Pictures").join("Screenshots"))
        })
}

fn is_screenshot_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| SCREENSHOT_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

fn unix_ms(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Every image file in `dir`, unsorted.
fn read_screenshots(dir: &Path) -> Vec<Screenshot> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !is_screenshot_file(&path) {
                return None;
            }
            let meta = entry.metadata().ok()?;
            if !meta.is_file() {
                return None;
            }
            Some(Screenshot {
                path: path.to_string_lossy().into_owned(),
                modified_ms: meta.modified().map(unix_ms).unwrap_or(0),
                size: meta.len(),
            })
        })
        .collect()
}

/// The newest `limit` screenshots, newest first.
fn newest(mut shots: Vec<Screenshot>, limit: usize) -> Vec<Screenshot> {
    shots.sort_by(|a, b| {
        b.modified_ms
            .cmp(&a.modified_ms)
            .then_with(|| b.path.cmp(&a.path))
    });
    shots.truncate(limit);
    shots
}

/// Starts the watcher; it idles until the setting is turned on.
pub fn setup_screenshot_worker(app: AppHandle) {
    std::thread::spawn(move || {
        // None until the first read after enabling: files already there are
        // only remembered, never announced.
        let mut known: Option<HashSet<String>> = None;
        // New files waiting for their size to settle (still being written).
        let mut pending: HashMap<String, u64> = HashMap::new();
        // The folder is only read again once it changed (a file came or
        // went) or while a new file is still being written.
        let mut last_change: Option<(PathBuf, SystemTime)> = None;
        loop {
            let enabled =
                crate::utils::get_setting_str(&app, SETTING_KEY).as_deref() != Some("false");
            let dir = if enabled { screenshots_dir() } else { None };
            let Some(dir) = dir else {
                known = None;
                pending.clear();
                last_change = None;
                std::thread::sleep(IDLE_INTERVAL);
                continue;
            };
            let changed = std::fs::metadata(&dir).and_then(|m| m.modified()).ok();
            let stamp = changed.map(|time| (dir.clone(), time));
            if known.is_some() && pending.is_empty() && stamp.is_some() && stamp == last_change {
                std::thread::sleep(POLL_INTERVAL);
                continue;
            }
            last_change = stamp;
            let shots = read_screenshots(&dir);
            match known.as_mut() {
                None => {
                    known = Some(shots.into_iter().map(|s| s.path).collect());
                }
                Some(seen) => {
                    // Files that went away before they settled are forgotten,
                    // or the folder would be read on every pass from then on.
                    let present: HashSet<&str> = shots.iter().map(|s| s.path.as_str()).collect();
                    pending.retain(|path, _| present.contains(path.as_str()));
                    let mut fresh = Vec::new();
                    for shot in shots {
                        if seen.contains(&shot.path) {
                            continue;
                        }
                        match pending.get(&shot.path) {
                            Some(&size) if size == shot.size => {
                                if size > 0 {
                                    fresh.push(shot);
                                } else {
                                    // An empty file that stays empty is not
                                    // a screenshot; stop waiting for it.
                                    pending.remove(&shot.path);
                                    seen.insert(shot.path);
                                }
                            }
                            _ => {
                                pending.insert(shot.path.clone(), shot.size);
                            }
                        }
                    }
                    for shot in newest(fresh, LIST_LIMIT).into_iter().rev() {
                        pending.remove(&shot.path);
                        seen.insert(shot.path.clone());
                        let _ = app.emit("screenshot-taken", shot);
                    }
                }
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    });
}

/// The newest screenshots for the section, newest first.
#[tauri::command]
pub async fn list_screenshots() -> Vec<Screenshot> {
    tauri::async_runtime::spawn_blocking(|| {
        screenshots_dir()
            .map(|dir| newest(read_screenshots(&dir), LIST_LIMIT))
            .unwrap_or_default()
    })
    .await
    .unwrap_or_default()
}

/// Puts a screenshot on the clipboard as a picture.
#[tauri::command]
pub async fn copy_screenshot(app: AppHandle, path: String) -> Result<(), String> {
    use tauri_plugin_clipboard_manager::ClipboardExt;
    let image = tauri::async_runtime::spawn_blocking(move || {
        image::open(&path)
            .map(|img| img.to_rgba8())
            .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;
    let (width, height) = image.dimensions();
    let picture = tauri::image::Image::new_owned(image.into_raw(), width, height);
    app.clipboard()
        .write_image(&picture)
        .map_err(|e| e.to_string())
}

/// Opens the Screenshots folder in Explorer.
#[tauri::command]
pub async fn open_screenshots_folder() -> Result<(), String> {
    let dir = screenshots_dir().ok_or("no screenshots folder")?;
    tauri_plugin_opener::open_path(dir, None::<&str>).map_err(|e| e.to_string())
}

/// Starts a Snipping Tool capture, the same as Win+Shift+S.
#[tauri::command]
pub fn start_screen_snip() -> Result<(), String> {
    std::process::Command::new("explorer.exe")
        .arg("ms-screenclip:")
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// An app a screenshot can be opened in.
#[derive(Clone, Copy, Debug, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ScreenshotApp {
    Paint,
    Snipping,
}

impl ScreenshotApp {
    /// The Store app's AppUserModelID.
    fn app_id(self) -> &'static str {
        match self {
            ScreenshotApp::Paint => "Microsoft.Paint_8wekyb3d8bbwe!App",
            ScreenshotApp::Snipping => "Microsoft.ScreenSketch_8wekyb3d8bbwe!App",
        }
    }
}

/// Hands a file to a Store app the way Explorer's "Open with" does.
fn activate_for_file(app_id: &str, path: &str) -> Result<(), String> {
    use windows::core::{w, HSTRING};
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_LOCAL_SERVER,
        COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        ApplicationActivationManager, IApplicationActivationManager, IShellItem, IShellItemArray,
        SHCreateItemFromParsingName, SHCreateShellItemArrayFromShellItem,
    };
    unsafe {
        let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let result = (|| -> windows::core::Result<()> {
            let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path), None)?;
            let items: IShellItemArray = SHCreateShellItemArrayFromShellItem(&item)?;
            let manager: IApplicationActivationManager =
                CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)?;
            manager.ActivateForFile(&HSTRING::from(app_id), &items, w!("open"))?;
            Ok(())
        })();
        if initialized {
            CoUninitialize();
        }
        result.map_err(|e| e.to_string())
    }
}

/// The app's file-type class for `ext` (".png"): the AppX ProgID Explorer's
/// "Open with" uses, found by the app id it is registered for.
fn app_prog_id(ext: &str, app_id: &str) -> Option<String> {
    use windows::core::{HSTRING, PWSTR};
    use windows::Win32::System::Registry::{
        RegCloseKey, RegEnumValueW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_CLASSES_ROOT, KEY_READ,
        RRF_RT_REG_SZ,
    };
    let registered_for = |prog_id: &str| -> Option<String> {
        let mut buffer = [0u16; 512];
        let mut size = std::mem::size_of_val(&buffer) as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CLASSES_ROOT,
                &HSTRING::from(format!("{prog_id}\\Application")),
                windows::core::w!("AppUserModelID"),
                RRF_RT_REG_SZ,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut size),
            )
        };
        if status.is_err() {
            return None;
        }
        let len = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
        Some(String::from_utf16_lossy(&buffer[..len]))
    };
    unsafe {
        let mut key = HKEY::default();
        RegOpenKeyExW(
            HKEY_CLASSES_ROOT,
            &HSTRING::from(format!("{ext}\\OpenWithProgids")),
            Some(0),
            KEY_READ,
            &mut key,
        )
        .ok()
        .ok()?;
        let mut found = None;
        for index in 0.. {
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            let status = RegEnumValueW(
                key,
                index,
                Some(PWSTR(name.as_mut_ptr())),
                &mut len,
                None,
                None,
                None,
                None,
            );
            if status.is_err() {
                break;
            }
            let prog_id = String::from_utf16_lossy(&name[..len as usize]);
            if prog_id.starts_with("AppX") && registered_for(&prog_id).as_deref() == Some(app_id) {
                found = Some(prog_id);
                break;
            }
        }
        let _ = RegCloseKey(key);
        found
    }
}

/// Opens `path` with a file-type class, like Explorer's "Open with".
fn open_with_class(prog_id: &str, path: &str) -> Result<(), String> {
    use windows::core::{w, HSTRING};
    use windows::Win32::UI::Shell::{
        ShellExecuteExW, SEE_MASK_CLASSNAME, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    let class = HSTRING::from(prog_id);
    let file = HSTRING::from(path);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_CLASSNAME | SEE_MASK_NOASYNC,
        lpVerb: w!("open"),
        lpFile: windows::core::PCWSTR(file.as_ptr()),
        lpClass: windows::core::PCWSTR(class.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| e.to_string())
}

/// Opens a screenshot in Paint (to edit it) or the Snipping Tool (to mark it up).
#[tauri::command]
pub async fn open_screenshot_in(path: String, app: ScreenshotApp) -> Result<(), String> {
    if !Path::new(&path).is_file() {
        return Err("no such file".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        // Explorer's own route first: activating a Store app for a file
        // directly does nothing for the Snipping Tool.
        let ext = Path::new(&path)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{}", e.to_ascii_lowercase()))
            .unwrap_or_default();
        let by_class = app_prog_id(&ext, app.app_id())
            .ok_or_else(|| "no file association".to_string())
            .and_then(|prog_id| open_with_class(&prog_id, &path));
        by_class
            .or_else(|_| activate_for_file(app.app_id(), &path))
            .or_else(|err| match app {
                // Older Windows: the classic Paint takes the file as an argument.
                ScreenshotApp::Paint => std::process::Command::new("mspaint.exe")
                    .arg(&path)
                    .spawn()
                    .map(|_| ())
                    .map_err(|e| e.to_string()),
                ScreenshotApp::Snipping => Err(err),
            })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shot(path: &str, modified_ms: i64) -> Screenshot {
        Screenshot {
            path: path.into(),
            modified_ms,
            size: 1,
        }
    }

    #[test]
    fn takes_only_images() {
        assert!(is_screenshot_file(Path::new("C:/a/Screenshot 1.png")));
        assert!(is_screenshot_file(Path::new("C:/a/b.JPG")));
        assert!(!is_screenshot_file(Path::new("C:/a/desktop.ini")));
        assert!(!is_screenshot_file(Path::new("C:/a/clip.mp4")));
    }

    #[test]
    fn newest_first_and_limited() {
        let list = newest(vec![shot("a", 1), shot("c", 3), shot("b", 2)], 2);
        let paths: Vec<_> = list.iter().map(|s| s.path.as_str()).collect();
        assert_eq!(paths, ["c", "b"]);
    }

    #[test]
    fn reads_a_folder() {
        let dir = std::env::temp_dir().join(format!("bloom-shots-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("one.png"), b"x").unwrap();
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        let shots = read_screenshots(&dir);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(shots.len(), 1);
        assert!(shots[0].path.ends_with("one.png"));
        assert_eq!(shots[0].size, 1);
    }
}
