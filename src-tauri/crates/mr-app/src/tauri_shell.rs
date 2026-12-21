//! HTTP-ядро того же процесса (`http://127.0.0.1:<port>`), поэтому Web UI
//! работает без изменений (относительные `/api/*`). Глобальная горячая клавиша

#[cfg(feature = "tauri-ui")]
use std::sync::{Arc, Mutex};

#[cfg(feature = "tauri-ui")]
use tauri::menu::{Menu, MenuItem};
#[cfg(feature = "tauri-ui")]
use tauri::{Manager, RunEvent};

#[cfg(feature = "tauri-ui")]
use crate::recording::RecordingState;

/// Геометрия главного окна: 1440px помещается на 1440-экранах с запасом,
/// а на меньших ширинах панели уходят в drawer (breakpoint 1400px).
#[cfg(feature = "tauri-ui")]
pub(crate) const WINDOW_W: f64 = 1440.0;
#[cfg(feature = "tauri-ui")]
pub(crate) const WINDOW_H: f64 = 860.0;
/// Минимальная ширина совпадает с началом мобильной вёрстки.
#[cfg(feature = "tauri-ui")]
pub(crate) const WINDOW_MIN_W: f64 = 720.0;
#[cfg(feature = "tauri-ui")]
pub(crate) const WINDOW_MIN_H: f64 = 560.0;

pub(crate) const UI_BUILD_MARKER: &str = "PODTEKST_TAURI_UI_BUILD_V1";

#[cfg(feature = "tauri-ui")]
fn toggle_recording(state: &Arc<Mutex<RecordingState>>) {
    // Пункт меню и хоткей приходят в главный (UI) поток. Старт/стоп занимает
    // секунды (устройства, финализация, ffmpeg) — уводим в рабочий поток.
    let state = state.clone();
    std::thread::spawn(move || {
        let _ = crate::recording::toggle_recording_with_notify(&state);
    });
}

#[cfg(feature = "tauri-ui")]
fn finalize_recording_on_exit(app: &tauri::AppHandle<tauri::Wry>) {
    crate::auto_detect::stop();
    let Some(st) = app.try_state::<Arc<Mutex<RecordingState>>>() else {
        return;
    };
    let recording = st.lock().unwrap_or_else(|e| e.into_inner()).is_recording;
    if recording {
        let _ = crate::recording::stop_recording_with_notify(st.inner());
    }
}

#[cfg(feature = "tauri-ui")]
fn register_tauri_shortcut(app: &tauri::AppHandle<tauri::Wry>) -> Result<(), String> {
    use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
    app.global_shortcut()
        .on_shortcut("CommandOrControl+Shift+R", |app, _shortcut, event| {
            if event.state == ShortcutState::Pressed {
                if let Some(st) = app.try_state::<Arc<Mutex<RecordingState>>>() {
                    toggle_recording(st.inner());
                }
            }
        })
        .map_err(|e| e.to_string())
}

#[cfg(all(feature = "tauri-ui", target_os = "linux"))]
fn is_wayland() -> bool {
    std::env::var("XDG_SESSION_TYPE")
        .map(|v| v.eq_ignore_ascii_case("wayland"))
        .unwrap_or(false)
        || std::env::var_os("WAYLAND_DISPLAY").is_some()
}

#[cfg(all(feature = "tauri-ui", target_os = "linux"))]
fn is_gnome() -> bool {
    ["XDG_CURRENT_DESKTOP", "DESKTOP_SESSION"]
        .iter()
        .any(|key| {
            std::env::var(key)
                .map(|v| v.to_lowercase().contains("gnome"))
                .unwrap_or(false)
        })
}

#[cfg(all(feature = "tauri-ui", target_os = "linux"))]
fn gsettings(args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new("gsettings")
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// GNOME/Wayland: X11-grab не видит клавиши вне фокуса, а портал
/// GlobalShortcuts в текущем GNOME зависает без parent window.
/// Поэтому заводим обычную системную комбинацию, которую видно в настройках GNOME.
#[cfg(all(feature = "tauri-ui", target_os = "linux"))]
fn setup_gnome_shortcut() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let path = "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/podtekst/";
    let base = "org.gnome.settings-daemon.plugins.media-keys";

    // Сначала регистрируем путь в списке: GNOME иначе может сбросить ключи.
    // Список перезаписываем при каждом старте одним и тем же значением:
    // запись в dconf дёргает watcher mutter, и биндинг, не подхваченный
    // в прошлой сессии, оживает без перелогина.
    let current = gsettings(&["get", base, "custom-keybindings"])?;
    let existed = current.contains(path);
    if !existed {
        let inner = current
            .trim()
            .trim_start_matches("@as ")
            .trim_start_matches('[')
            .trim_end_matches(']')
            .trim();
        let next = if inner.is_empty() {
            format!("['{path}']")
        } else {
            format!("[{inner}, '{path}']")
        };
        gsettings(&["set", base, "custom-keybindings", &next])?;
    } else {
        gsettings(&[
            "set",
            base,
            "custom-keybindings",
            &current.replace('\n', ""),
        ])?;
    }

    let schema = format!("org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:{path}");
    // gsettings ждёт GVariant-строку: кавычки вокруг всей команды обязательны.
    let command = format!("'{} --tray --toggle'", exe.display());
    gsettings(&["set", &schema, "name", "Подтекст – старт/стоп"])?;
    gsettings(&["set", &schema, "command", &command])?;
    // Комбинацию задаём только при первом создании: ручную настройку не затираем.
    let binding = gsettings(&["get", &schema, "binding"]).unwrap_or_default();
    if !existed || binding.trim_matches('\'').is_empty() {
        gsettings(&["set", &schema, "binding", "<Control><Shift>r"])?;
    }
    crate::note!("глобальная клавиша GNOME: Ctrl+Shift+R");
    Ok(())
}

#[cfg(feature = "tauri-ui")]
fn setup_global_shortcut(app: &tauri::AppHandle<tauri::Wry>) -> bool {
    #[cfg(target_os = "linux")]
    if is_wayland() && is_gnome() {
        if let Err(e) = setup_gnome_shortcut() {
            crate::note!("глобальная клавиша GNOME: {e}");
            match register_tauri_shortcut(app) {
                Ok(()) => return true,
                Err(e) => {
                    crate::note!("глобальная клавиша: резервная регистрация не удалась: {e}");
                    return false;
                }
            }
        }
        return true;
    }
    match register_tauri_shortcut(app) {
        Ok(()) => true,
        Err(e) => {
            crate::note!("глобальная клавиша: {e}");
            false
        }
    }
}

/// Занятый порт может отдать чужую страницу в окне «Подтекст», поэтому
/// ждём ответ с нашим служебным заголовком, а не просто открытый сокет.
#[cfg(feature = "tauri-ui")]
fn server_is_ours(agent: &ureq::Agent, port: u16) -> bool {
    use std::time::Duration;
    let url = format!("http://127.0.0.1:{port}/api/status");
    let has_marker =
        |response: &ureq::Response| response.header(crate::http::SERVER_HEADER).is_some();
    match agent.get(&url).timeout(Duration::from_secs(1)).call() {
        Ok(response) => has_marker(&response),
        Err(ureq::Error::Status(_, response)) => has_marker(&response),
        Err(_) => false,
    }
}

#[cfg(feature = "tauri-ui")]
fn wait_for_own_server(port: u16) -> bool {
    use std::time::Duration;
    let agent = ureq::AgentBuilder::new().redirects(0).build();
    for _ in 0..50 {
        if server_is_ours(&agent, port) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

#[cfg(all(test, feature = "tauri-ui"))]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn serve_once(status: &str, header: bool) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let status = status.to_string();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let extra = if header {
                format!("{}: 1\r\n", crate::http::SERVER_HEADER)
            } else {
                String::new()
            };
            let response = format!(
                "HTTP/1.1 {status}\r\n{extra}Content-Length: 2\r\nConnection: close\r\n\r\n{{}}"
            );
            let _ = stream.write_all(response.as_bytes());
        });
        port
    }

    #[test]
    fn own_server_check_requires_marker_and_ignores_status() {
        let agent = ureq::AgentBuilder::new().redirects(0).build();
        assert!(super::server_is_ours(&agent, serve_once("200 OK", true)));
        assert!(super::server_is_ours(
            &agent,
            serve_once("503 Service Unavailable", true)
        ));
        assert!(!super::server_is_ours(
            &agent,
            serve_once("404 Not Found", false)
        ));
    }
}

#[cfg(feature = "tauri-ui")]
pub fn run_tauri_window(state: Arc<Mutex<RecordingState>>, http_port: u16, visible: bool) -> i32 {
    // Без black_box линкер выбросит строку как неиспользуемую, и run.sh
    // перестанет отличать нативную сборку от headless.
    std::hint::black_box(UI_BUILD_MARKER.as_bytes());
    let st = state.clone();
    std::thread::spawn(move || {
        crate::http::run_http_server(st, http_port);
    });
    // Ждём именно свой сервер: занятый порт иначе открыл бы чужую страницу
    // в окне «Подтекст» с выданными правами.
    if !wait_for_own_server(http_port) {
        crate::note!(
            "Порт {http_port} занят чужим процессом: окно не открываю, чтобы не показать чужой интерфейс"
        );
        return 1;
    }

    let url = format!("http://127.0.0.1:{http_port}");
    let builder = tauri::Builder::default()
        .manage(state.clone())
        .plugin(tauri_plugin_single_instance::init(
            |app: &tauri::AppHandle<tauri::Wry>, args: Vec<String>, _cwd: String| {
                let show = !args.iter().any(|a| a == "--hide" || a == "--tray");
                if show {
                    if let Some(win) = app.get_webview_window("main") {
                        let _ = win.show();
                        let _ = win.unminimize();
                        let _ = win.set_focus();
                    }
                }
            },
        ))
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--tray"]),
        ))
        // Самообновление: подписанный пакет из GitHub Release, установка — по кнопке в UI.
        .plugin(tauri_plugin_updater::Builder::new().build())
        // Сначала без комбинации: на Wayland её регистрирует портал,
        // на X11/macOS/Windows — плагин. Иначе на Wayland был бы двойной тумблер.
        .plugin(tauri_plugin_global_shortcut::Builder::new().build());
    let app = builder
        .on_window_event(|win, event| {
            // Закрытие окна = свернуть, а не выйти (выход — через меню трея).
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                let _ = win.hide();
                api.prevent_close();
            }
        })
        .setup(move |app| {
            #[cfg(target_os = "macos")]
            crate::http::export_dialog::set_native_ui_available();
            // HTTP-сервер стартует раньше окна: отдаём ему handle для самообновления.
            crate::http::update::set_app(app.handle().clone());

            // Папка поиска ffmpeg должна учесть уже установленный env.
            mr_audio::tools::set_extra_bin_dir(crate::config::app_data_dir().join("bin"));

            {
                let open = MenuItem::with_id(app, "open", "Открыть окно", true, None::<&str>)?;
                let toggle =
                    MenuItem::with_id(app, "toggle", "Старт / Стоп записи", true, None::<&str>)?;
                let quit = MenuItem::with_id(app, "quit", "Выйти", true, None::<&str>)?;
                let menu = Menu::with_items(app, &[&open, &toggle, &quit])?;
                let app_handle = app.handle().clone();
                let icon_idle = tauri::include_image!("icons/32x32.png");
                let icon_rec = tauri::include_image!("icons/recording-32x32.png");
                if let Some(tray) = app.tray_by_id("main") {
                    let _ = tray.set_tooltip(Some("Подтекст"));
                    let _ = tray.set_icon_as_template(false);
                    tray.set_menu(Some(menu))?;
                }
                let initial_rec = app
                    .try_state::<Arc<Mutex<RecordingState>>>()
                    .map(|s| s.lock().map(|g| g.is_recording).unwrap_or(false))
                    .unwrap_or(false);
                if initial_rec {
                    if let Some(tray) = app.tray_by_id("main") {
                        let _ = tray.set_icon_as_template(false);
                        let _ = tray.set_icon(Some(icon_rec.clone()));
                        let _ = tray.set_tooltip(Some("Подтекст (идёт запись…)"));
                    }
                }
                crate::recording::set_recording_state_callback(Box::new(move |recording| {
                    let handle = app_handle.clone();
                    let icon = if recording {
                        icon_rec.clone()
                    } else {
                        icon_idle.clone()
                    };
                    let tooltip = if recording {
                        "Подтекст (идёт запись…)"
                    } else {
                        "Подтекст"
                    };
                    let h = handle.clone();
                    let _ = handle.run_on_main_thread(move || {
                        if let Some(tray) = h.tray_by_id("main") {
                            let _ = tray.set_icon_as_template(false);
                            let _ = tray.set_icon(Some(icon));
                            let _ = tray.set_tooltip(Some(tooltip));
                        }
                    });
                }));
                app.on_menu_event(|app, event| match event.id().as_ref() {
                    "open" => {
                        if let Some(w) = app.get_webview_window("main") {
                            let _ = w.show();
                            let _ = w.unminimize();
                            let _ = w.set_focus();
                        }
                    }
                    "toggle" => {
                        if let Some(st) = app.try_state::<Arc<Mutex<RecordingState>>>() {
                            toggle_recording(st.inner());
                        }
                    }
                    "quit" => app.exit(0),
                    _ => {}
                });
                if let Some(tray) = app.tray_by_id("main") {
                    tray.on_tray_icon_event(|tray, event| {
                        if matches!(
                            event,
                            tauri::tray::TrayIconEvent::Click {
                                button: tauri::tray::MouseButton::Left,
                                button_state: tauri::tray::MouseButtonState::Up,
                                ..
                            } | tauri::tray::TrayIconEvent::DoubleClick {
                                button: tauri::tray::MouseButton::Left,
                                ..
                            }
                        ) {
                            if let Some(w) = tray.app_handle().get_webview_window("main") {
                                let is_visible = w.is_visible().unwrap_or(false);
                                let is_minimized = w.is_minimized().unwrap_or(false);
                                if is_visible && !is_minimized {
                                    let _ = w.hide();
                                } else {
                                    let _ = w.show();
                                    let _ = w.unminimize();
                                    let _ = w.set_focus();
                                }
                            }
                        }
                    });
                }
                crate::desktop::set_hotkey_registered(setup_global_shortcut(app.handle()));
            }

            let ipc_handle = app.handle().clone();
            crate::ipc::set_ui_ipc_callback(Box::new(move |cmd| {
                let handle = ipc_handle.clone();
                match cmd {
                    "SHOW" | "HIDE" => {
                        let cmd = cmd.to_string();
                        let h = handle.clone();
                        let _ = handle.run_on_main_thread(move || {
                            if let Some(win) = h.get_webview_window("main") {
                                if cmd == "SHOW" {
                                    let _ = win.show();
                                    let _ = win.unminimize();
                                    let _ = win.set_focus();
                                } else {
                                    let _ = win.hide();
                                }
                            }
                        });
                    }
                    "QUIT" => {
                        let h = handle.clone();
                        let _ = handle.run_on_main_thread(move || h.exit(0));
                    }
                    _ => {}
                }
            }));
            // url = format!("http://127.0.0.1:{port}") — парсинг не может упасть.
            let u = url.parse().unwrap_or_else(|_| {
                "http://127.0.0.1:8765"
                    .parse()
                    .expect("константный URL валиден")
            });
            if let Err(e) =
                tauri::WebviewWindowBuilder::new(app, "main", tauri::WebviewUrl::External(u))
                    .title("Подтекст")
                    .inner_size(WINDOW_W, WINDOW_H)
                    .min_inner_size(WINDOW_MIN_W, WINDOW_MIN_H)
                    .visible(visible)
                    // target="_blank" (донат, внешние ссылки) открываем в системном
                    // браузере: WebView2 сам новое окно не создаёт.
                    .on_new_window(|url, _| {
                        if matches!(url.scheme(), "http" | "https") {
                            crate::opener_url(url.as_str());
                        }
                        tauri::webview::NewWindowResponse::Deny
                    })
                    // UI не просит ни камеры, ни микрофона: запись идёт в ядре.
                    // Любой запрос — повод для отказа и записи в лог.
                    .on_permission_request(|_, kind| {
                        crate::note!("[PERMISSION_REQUEST] Отказано: kind={kind:?}");
                        tauri::webview::PermissionResponse::Deny
                    })
                    .build()
            {
                crate::note!("не удалось создать окно: {e}");
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .unwrap_or_else(|e| {
            crate::note!("ошибка запуска Tauri-окна: {e}");
            std::process::exit(1);
        });
    app.run_return(|app_handle, event| {
        // P7: и трей, и IPC завершают процесс через exit(0) — финализируем запись
        // до остановки event loop, пока живы состояние и чекпоинт WAV.
        if matches!(event, RunEvent::ExitRequested { .. } | RunEvent::Exit) {
            finalize_recording_on_exit(app_handle);
        }
    })
}
