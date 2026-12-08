//! Mirrors new Windows toast notifications (WhatsApp, mail, ...) into the notch.
//!
//! Windows keeps every toast in the per-user notification database
//! `%LOCALAPPDATA%\Microsoft\Windows\Notifications\wpndatabase.db`. The
//! official `UserNotificationListener` needs package identity, which Bloom's
//! unpackaged install does not have, so this worker reads the database
//! read-only instead and emits `notch-notification` for every toast that
//! arrives while `bloom-notifications-in-notch` is on. The format is
//! undocumented: anything unexpected is skipped rather than shown.

use std::time::Duration;
use tauri::{AppHandle, Emitter};

const SETTING_KEY: &str = "bloom-notifications-in-notch";
const POLL_INTERVAL: Duration = Duration::from_millis(700);
const IDLE_INTERVAL: Duration = Duration::from_secs(2);
/// Milliseconds between the FILETIME epoch (1601) and the Unix epoch.
const FILETIME_UNIX_OFFSET_MS: i64 = 11_644_473_600_000;

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
pub struct NotchNotification {
    pub id: i64,
    pub app_id: String,
    pub app_name: String,
    pub title: String,
    pub body: String,
    pub arrival_ms: i64,
}

fn database_path() -> Option<std::path::PathBuf> {
    let local = std::env::var_os("LOCALAPPDATA")?;
    Some(
        std::path::PathBuf::from(local)
            .join("Microsoft")
            .join("Windows")
            .join("Notifications")
            .join("wpndatabase.db"),
    )
}

fn open_database() -> Option<rusqlite::Connection> {
    use rusqlite::OpenFlags;
    let path = database_path()?;
    let connection = rusqlite::Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    // Windows writes the database continuously; wait briefly on its locks.
    let _ = connection.busy_timeout(Duration::from_millis(250));
    Some(connection)
}

/// The newest notification id so far; only toasts after it are shown.
///
/// `Id` is Windows' own running counter. The `[Order]` row key is not: it is
/// reused once older notifications are cleared, so new toasts can get a
/// smaller one.
fn latest_id(connection: &rusqlite::Connection) -> rusqlite::Result<i64> {
    connection.query_row("SELECT COALESCE(MAX(Id), 0) FROM Notification", [], |row| {
        row.get(0)
    })
}

fn new_toasts(
    connection: &rusqlite::Connection,
    after_id: i64,
) -> rusqlite::Result<Vec<(i64, Option<NotchNotification>)>> {
    let mut statement = connection.prepare_cached(
        "SELECT n.Id, n.Payload, n.ArrivalTime, h.PrimaryId
         FROM Notification n
         JOIN NotificationHandler h ON n.HandlerId = h.RecordId
         WHERE n.Type = 'toast' AND n.Id > ?1
         ORDER BY n.Id",
    )?;
    let rows = statement.query_map([after_id], |row| {
        let id: i64 = row.get(0)?;
        let payload: Vec<u8> = row.get::<_, Option<Vec<u8>>>(1)?.unwrap_or_default();
        let arrival: i64 = row.get::<_, Option<i64>>(2)?.unwrap_or(0);
        let app_id: String = row.get(3)?;
        Ok((id, payload, arrival, app_id))
    })?;
    let mut toasts = Vec::new();
    for row in rows.flatten() {
        let (id, payload, arrival, app_id) = row;
        let xml = String::from_utf8_lossy(&payload);
        // Skipped toasts still advance the position.
        toasts.push((id, notification_from_toast(id, &app_id, &xml, arrival)));
    }
    Ok(toasts)
}

/// Builds the notch notification for one toast, or None for toasts that
/// should not appear (Bloom's own, or ones without any text).
fn notification_from_toast(
    id: i64,
    app_id: &str,
    xml: &str,
    arrival_filetime: i64,
) -> Option<NotchNotification> {
    if app_id.to_ascii_lowercase().contains("bloom") {
        return None;
    }
    let mut texts = toast_texts(xml).into_iter().filter(|text| !text.is_empty());
    let title = texts.next()?;
    let body = texts.collect::<Vec<_>>().join("\n");
    Some(NotchNotification {
        id,
        app_id: app_id.to_string(),
        app_name: app_display_name(app_id),
        title,
        body,
        arrival_ms: filetime_to_unix_ms(arrival_filetime),
    })
}

fn filetime_to_unix_ms(filetime: i64) -> i64 {
    if filetime <= 0 {
        return 0;
    }
    filetime / 10_000 - FILETIME_UNIX_OFFSET_MS
}

/// The text content of every `<text>` element of a toast's XML, in order.
/// Attribution lines (`placement="attribution"`) and the extra columns of
/// `<group>` elements (WhatsApp's "6 unread messages") are left out.
pub(crate) fn toast_texts(xml: &str) -> Vec<String> {
    let xml = without_groups(xml);
    let mut texts = Vec::new();
    let mut rest = xml.as_str();
    while let Some(start) = rest.find("<text") {
        let after_name = &rest[start + 5..];
        // `<textBox>` and similar are other elements.
        if !after_name.starts_with(|c: char| c == '>' || c == '/' || c.is_whitespace()) {
            rest = after_name;
            continue;
        }
        let Some(tag_end) = after_name.find('>') else {
            break;
        };
        let attributes = &after_name[..tag_end];
        let content_start = &after_name[tag_end + 1..];
        if attributes.ends_with('/') {
            rest = content_start;
            continue;
        }
        let Some(close) = content_start.find("</text>") else {
            break;
        };
        if !attributes.contains("placement=\"attribution\"") {
            texts.push(unescape_xml(content_start[..close].trim()));
        }
        rest = &content_start[close + 7..];
    }
    texts
}

fn without_groups(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(start) = rest.find("<group") {
        out.push_str(&rest[..start]);
        match rest[start..].find("</group>") {
            Some(end) => rest = &rest[start + end + 8..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

fn unescape_xml(text: &str) -> String {
    let text = text
        .strip_prefix("<![CDATA[")
        .and_then(|inner| inner.strip_suffix("]]>"))
        .unwrap_or(text);
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let entity = &rest[amp..];
        let Some(semi) = entity.find(';') else {
            out.push_str(entity);
            return out;
        };
        let name = &entity[1..semi];
        let decoded = match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => name
                .strip_prefix("#x")
                .or_else(|| name.strip_prefix("#X"))
                .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                .or_else(|| name.strip_prefix('#').and_then(|dec| dec.parse().ok()))
                .and_then(char::from_u32),
        };
        match decoded {
            Some(ch) => out.push(ch),
            None => out.push_str(&entity[..=semi]),
        }
        rest = &entity[semi + 1..];
    }
    out.push_str(rest);
    out
}

/// A readable app name from an AppUserModelID, e.g.
/// `5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App` becomes `WhatsApp`.
pub(crate) fn app_display_name(app_id: &str) -> String {
    let name = if let Some((package, _)) = app_id.split_once('!') {
        let family = package.split('_').next().unwrap_or(package);
        family.rsplit('.').next().unwrap_or(family)
    } else if app_id.contains('\\') {
        let file = app_id.rsplit('\\').next().unwrap_or(app_id);
        file.strip_suffix(".exe")
            .or_else(|| file.strip_suffix(".EXE"))
            .unwrap_or(file)
    } else {
        app_id.rsplit('.').next().unwrap_or(app_id)
    };
    let name = name
        .strip_suffix("Desktop")
        .filter(|n| !n.is_empty())
        .unwrap_or(name);
    if name.is_empty() {
        app_id.to_string()
    } else {
        name.to_string()
    }
}

/// Starts the worker; it idles until the setting is turned on.
pub fn setup_notification_worker(app: AppHandle) {
    std::thread::spawn(move || {
        let mut connection: Option<rusqlite::Connection> = None;
        // None until the first read after enabling: existing toasts are
        // only counted, never shown.
        let mut last_id: Option<i64> = None;
        loop {
            let enabled =
                crate::utils::get_setting_str(&app, SETTING_KEY).as_deref() == Some("true");
            if !enabled {
                connection = None;
                last_id = None;
                std::thread::sleep(IDLE_INTERVAL);
                continue;
            }
            if connection.is_none() {
                connection = open_database();
            }
            let Some(db) = connection.as_ref() else {
                std::thread::sleep(IDLE_INTERVAL);
                continue;
            };
            let result = match last_id {
                None => latest_id(db).map(|id| {
                    last_id = Some(id);
                }),
                Some(after) => latest_id(db).and_then(|newest| {
                    if newest < after {
                        // The counter went back (a new database): start over.
                        last_id = Some(newest);
                        return Ok(());
                    }
                    for (id, notification) in new_toasts(db, after)? {
                        last_id = Some(id.max(last_id.unwrap_or(id)));
                        if let Some(notification) = notification {
                            let _ = app.emit("notch-notification", notification);
                        }
                    }
                    Ok(())
                }),
            };
            if result.is_err() {
                // Reopen on the next pass, e.g. after Windows replaced the file.
                connection = None;
            }
            std::thread::sleep(POLL_INTERVAL);
        }
    });
}

/// The icon of the app that sent a notification (a PNG data URI), looked up
/// once per app through `shell:AppsFolder`, the same way the dock finds the
/// icons of Store apps. None when Windows knows no icon for the app.
#[tauri::command]
pub async fn notification_app_icon(app_id: String) -> Option<String> {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache.lock().ok().and_then(|c| c.get(&app_id).cloned()) {
        return hit;
    }
    let id = app_id.clone();
    let icon = tauri::async_runtime::spawn_blocking(move || {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_MULTITHREADED,
            );
        }
        crate::commands::icon_from_aumid(&id)
    })
    .await
    .ok()
    .flatten();
    if let Ok(mut c) = cache.lock() {
        c.insert(app_id, icon.clone());
    }
    icon
}

/// Opens the app that sent a notification, by its AppUserModelID.
#[tauri::command]
pub fn open_notification_app(app_id: String) -> Result<(), String> {
    if app_id.is_empty()
        || app_id
            .chars()
            .any(|c| c.is_control() || matches!(c, '"' | '<' | '>' | '|'))
    {
        return Err("invalid app id".into());
    }
    std::process::Command::new("explorer.exe")
        .arg(format!("shell:AppsFolder\\{app_id}"))
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_toast_texts() {
        let xml = r#"<toast><visual><binding template="ToastGeneric"><text>Lena</text><text>Bist du &amp; Tom da? &#x1F44B;</text><text placement="attribution">via App</text><text/></binding></visual></toast>"#;
        assert_eq!(
            toast_texts(xml),
            vec!["Lena", "Bist du & Tom da? \u{1F44B}"]
        );
    }

    #[test]
    fn skips_other_elements_starting_with_text() {
        let xml = r#"<toast><actions><input type="text" id="reply"/><textBox id="x"/></actions><visual><binding><text hint-maxLines="1">Hi</text></binding></visual></toast>"#;
        assert_eq!(toast_texts(xml), vec!["Hi"]);
    }

    #[test]
    fn leaves_out_group_columns() {
        let xml = r#"<toast><visual><binding><text>Lena</text><text>Hallo</text><group><subgroup><text hint-style="bodySubtle">6 ungelesene Nachrichten</text></subgroup></group><image src="x"/></binding></visual></toast>"#;
        assert_eq!(toast_texts(xml), vec!["Lena", "Hallo"]);
    }

    #[test]
    fn names_apps_from_their_ids() {
        assert_eq!(
            app_display_name("5319275A.WhatsAppDesktop_cv1g1gvanyjgm!App"),
            "WhatsApp"
        );
        assert_eq!(app_display_name("Claude_pzs8sxrjxfjjc!Claude"), "Claude");
        assert_eq!(
            app_display_name("Windows.Defender.SecurityCenter"),
            "SecurityCenter"
        );
        assert_eq!(app_display_name(r"C:\Program Files\App\thing.exe"), "thing");
    }

    #[test]
    fn builds_notifications_and_skips_empty_ones() {
        let xml = "<toast><visual><binding><text>Lena</text><text>Hallo</text><text>Zweite Zeile</text></binding></visual></toast>";
        let n = notification_from_toast(7, "5319275A.WhatsAppDesktop_x!App", xml, 0).unwrap();
        assert_eq!(n.app_name, "WhatsApp");
        assert_eq!(n.title, "Lena");
        assert_eq!(n.body, "Hallo\nZweite Zeile");
        assert!(notification_from_toast(8, "Some.App", "<toast/>", 0).is_none());
        assert!(notification_from_toast(9, "com.sehaz.bloom", xml, 0).is_none());
    }

    #[test]
    fn converts_filetime() {
        // 2020-01-01T00:00:00Z
        assert_eq!(
            filetime_to_unix_ms(132_223_104_000_000_000),
            1_577_836_800_000
        );
        assert_eq!(filetime_to_unix_ms(0), 0);
    }
}
