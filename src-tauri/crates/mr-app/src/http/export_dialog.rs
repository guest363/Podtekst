#[cfg(target_os = "linux")]
use std::path::Path;
use std::path::PathBuf;

use serde_json::json;

use super::{json_response, query_param};
use crate::config::save_dir;

fn extension_of(name: &str) -> Option<String> {
    name.rsplit_once('.')
        .map(|(_, extension)| extension.to_ascii_lowercase())
        .filter(|extension| !extension.is_empty())
}

fn dialog_filter(extension: Option<&str>) -> Option<&'static str> {
    match extension? {
        "docx" => Some("docx"),
        "srt" => Some("srt"),
        "vtt" => Some("vtt"),
        "md" => Some("md"),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn tool_in_path(tool: &str, path_var: Option<&str>) -> bool {
    path_var.is_some_and(|paths| {
        std::env::split_paths(paths)
            .any(|dir| !dir.as_os_str().is_empty() && dir.join(tool).is_file())
    })
}

#[cfg(target_os = "linux")]
fn portal_service_in_data_dirs(data_dirs: &str) -> bool {
    data_dirs.split(':').any(|dir| {
        !dir.is_empty()
            && Path::new(dir)
                .join("dbus-1/services/org.freedesktop.portal.Desktop.service")
                .is_file()
    })
}

#[cfg(target_os = "linux")]
fn dialog_backend_available() -> bool {
    if tool_in_path("zenity", std::env::var("PATH").ok().as_deref()) {
        return true;
    }
    use std::os::unix::fs::FileTypeExt;
    let session_bus = std::env::var("DBUS_SESSION_BUS_ADDRESS")
        .is_ok_and(|address| !address.is_empty())
        || std::env::var("XDG_RUNTIME_DIR").ok().is_some_and(|dir| {
            std::fs::metadata(Path::new(&dir).join("bus"))
                .is_ok_and(|meta| meta.file_type().is_socket())
        });
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .unwrap_or_else(|_| "/usr/local/share:/usr/share".to_string());
    session_bus && portal_service_in_data_dirs(&data_dirs)
}

#[cfg(target_os = "macos")]
static NATIVE_UI_AVAILABLE: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

#[cfg(all(target_os = "macos", feature = "tauri-ui"))]
pub(crate) fn set_native_ui_available() {
    NATIVE_UI_AVAILABLE.store(true, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(target_os = "macos")]
fn dialog_backend_available() -> bool {
    NATIVE_UI_AVAILABLE.load(std::sync::atomic::Ordering::Relaxed)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn dialog_backend_available() -> bool {
    true
}

fn pick_save_path(default_name: &str, extension: Option<&str>) -> Option<PathBuf> {
    let mut dialog = rfd::FileDialog::new()
        .set_directory(save_dir())
        .set_file_name(default_name);
    if let Some(filter) = dialog_filter(extension) {
        dialog = dialog.add_filter(filter, &[filter]);
    }
    dialog.save_file()
}

/// Тело запроса читаем с потолком и без молчаливого усечения: обрезанный
/// DOCX/MD с ответом `ok: true` пользователь замечает только при открытии.
fn read_export_body(request: &mut tiny_http::Request) -> Result<Vec<u8>, u16> {
    use std::io::Read as _;
    let max = super::MAX_JSON_BODY;
    if request.body_length().is_some_and(|len| len as u64 > max) {
        return Err(413);
    }
    let mut body = Vec::new();
    let mut reader = request.as_reader().take(max + 1);
    reader.read_to_end(&mut body).map_err(|_| 400u16)?;
    if body.len() as u64 > max {
        return Err(413);
    }
    if body.is_empty() {
        return Err(400);
    }
    Ok(body)
}

pub(super) fn handle_save_dialog(mut request: tiny_http::Request, query: &str) {
    let name = query_param(query, "name").unwrap_or_else(|| "document.docx".to_string());

    let body = match read_export_body(&mut request) {
        Ok(body) => body,
        Err(413) => {
            json_response(
                request,
                json!({"ok": false, "error": "Файл больше 16 МиБ: сохраните его из браузера"}),
                413,
            );
            return;
        }
        Err(_) => {
            json_response(request, json!({"ok": false, "error": "Пустые данные"}), 400);
            return;
        }
    };

    let extension = extension_of(&name);

    let is_headless = std::env::var("DISPLAY").is_err()
        && std::env::var("WAYLAND_DISPLAY").is_err()
        && cfg!(target_os = "linux");

    if is_headless || !dialog_backend_available() {
        json_response(request, json!({"ok": false, "no_dialog": true}), 200);
        return;
    }

    match pick_save_path(&name, extension.as_deref()) {
        Some(path) => {
            let path = match extension.as_deref() {
                Some(extension) => ensure_extension(path, extension),
                None => path,
            };
            if let Err(e) = std::fs::write(&path, &body) {
                json_response(
                    request,
                    json!({"ok": false, "error": format!("Ошибка записи файла: {e}")}),
                    500,
                );
            } else {
                json_response(
                    request,
                    json!({"ok": true, "path": path.to_string_lossy()}),
                    200,
                );
            }
        }
        None => {
            json_response(request, json!({"ok": false, "cancelled": true}), 200);
        }
    }
}

fn ensure_extension(path: PathBuf, extension: &str) -> PathBuf {
    if path
        .extension()
        .is_some_and(|existing| existing.eq_ignore_ascii_case(extension))
    {
        return path;
    }
    let mut os = path.into_os_string();
    os.push(".");
    os.push(extension);
    PathBuf::from(os)
}

#[cfg(test)]
mod tests {
    use super::{dialog_filter, ensure_extension, extension_of};
    use std::path::PathBuf;

    #[test]
    fn ensure_extension_appends_without_replacing_dotted_stem() {
        assert_eq!(
            ensure_extension(PathBuf::from("meeting.v2"), "md"),
            PathBuf::from("meeting.v2.md")
        );
        assert_eq!(
            ensure_extension(PathBuf::from("meeting"), "md"),
            PathBuf::from("meeting.md")
        );
        assert_eq!(
            ensure_extension(PathBuf::from("meeting.MD"), "md"),
            PathBuf::from("meeting.MD")
        );
    }

    #[test]
    fn export_extension_and_filter_are_normalized() {
        assert_eq!(extension_of("Совещание 2.docx").as_deref(), Some("docx"));
        assert_eq!(extension_of("report.SRT").as_deref(), Some("srt"));
        assert_eq!(extension_of("protocol").as_deref(), None);
        assert_eq!(extension_of("protocol.").as_deref(), None);
        assert_eq!(dialog_filter(Some("vtt")), Some("vtt"));
        assert_eq!(dialog_filter(Some("md")), Some("md"));
        assert_eq!(dialog_filter(Some("pdf")), None);
        assert_eq!(dialog_filter(None), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_dialog_backend_detects_zenity_and_portal() {
        let dir = std::env::temp_dir().join(format!("mr-export-dialog-{}", std::process::id()));
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let bin_str = bin.to_string_lossy();
        assert!(!super::tool_in_path("zenity", Some(bin_str.as_ref())));
        std::fs::write(bin.join("zenity"), b"").unwrap();
        assert!(super::tool_in_path("zenity", Some(bin_str.as_ref())));

        let data = dir.join("share");
        let data_str = data.to_string_lossy();
        assert!(!super::portal_service_in_data_dirs(data_str.as_ref()));
        let services = data.join("dbus-1/services");
        std::fs::create_dir_all(&services).unwrap();
        std::fs::write(services.join("org.freedesktop.portal.Desktop.service"), b"").unwrap();
        assert!(super::portal_service_in_data_dirs(data_str.as_ref()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
