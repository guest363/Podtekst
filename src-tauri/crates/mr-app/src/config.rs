use mr_packs as packs;
use serde_json::json;
use std::path::PathBuf;
use std::sync::Mutex;

pub(crate) fn app_data_dir() -> PathBuf {
    packs::default_app_data_dir()
}

/// Сериализация чтения-изменения-записи config.json: воркер расшифровки
/// пишет статистику параллельно HTTP-настройкам, без лока терялись обновления.
pub(crate) static CONFIG_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn config_lock<T>(f: impl FnOnce() -> T) -> T {
    let _g = CONFIG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    f()
}

pub(crate) fn load_config() -> serde_json::Value {
    parse_config().ok().flatten().unwrap_or_else(|| json!({}))
}

/// `Ok(None)` — файла нет; `Err(())` — файл есть, но не разбирается.
/// Различие нужно, чтобы не затереть настройки молча (save_dir, хотворды, пороги).
fn parse_config() -> Result<Option<serde_json::Value>, ()> {
    let text = match std::fs::read_to_string(config_path()) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(value) if value.is_object() => Ok(Some(value)),
        _ => Err(()),
    }
}

fn config_path() -> PathBuf {
    app_data_dir().join("config.json")
}

/// Битый файл остаётся на месте вместе с копией: пользователь может его починить.
fn backup_corrupt_config() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let path = config_path();
        let backup = path.with_extension("json.bak");
        if !backup.exists() {
            let _ = std::fs::copy(&path, &backup);
        }
        crate::note!(
            "ev=config.corrupt file={} backup={}",
            crate::logging::file_token(&path),
            crate::logging::file_token(&backup)
        );
    });
}

pub(crate) fn update_config<F>(mutate: F)
where
    F: FnOnce(&mut serde_json::Value),
{
    config_lock(|| {
        let mut cfg = match parse_config() {
            Ok(Some(cfg)) => cfg,
            Ok(None) => json!({}),
            Err(()) => {
                // Запись поверх битого файла стирает все настройки: не пишем,
                // пока пользователь не починит config.json.
                backup_corrupt_config();
                return;
            }
        };
        mutate(&mut cfg);
        let _ = std::fs::create_dir_all(app_data_dir());
        if let Ok(body) = serde_json::to_string_pretty(&cfg) {
            let _ = crate::fsutil::write_atomic(&config_path(), body.as_bytes());
        }
    });
}

pub(crate) fn configured_record_mode() -> String {
    match load_config().get("record_mode").and_then(|x| x.as_str()) {
        Some("mix") => "mix".to_string(),
        _ => "split".to_string(),
    }
}

pub(crate) fn record_mode_explicit() -> bool {
    load_config()
        .get("record_mode_explicit")
        .and_then(|x| x.as_bool())
        .unwrap_or(false)
}

pub(crate) fn save_record_mode(mode: &str) {
    let m = if mode == "mix" { "mix" } else { "split" };
    update_config(|cfg| {
        cfg["record_mode"] = json!(m);
        cfg["record_mode_explicit"] = json!(true);
    });
}

pub(crate) fn configured_auto_transcribe() -> bool {
    load_config()
        .get("auto_transcribe")
        .and_then(|x| x.as_bool())
        .unwrap_or(true)
}

pub(crate) fn save_auto_transcribe(enabled: bool) {
    update_config(|cfg| cfg["auto_transcribe"] = json!(enabled));
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum AutoDetectMode {
    #[default]
    Off,
    Notify,
    Auto,
}

impl AutoDetectMode {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Notify => "notify",
            Self::Auto => "auto",
        }
    }

    pub(crate) fn parse(raw: &str) -> Option<Self> {
        match raw {
            "off" => Some(Self::Off),
            "notify" => Some(Self::Notify),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }
}

pub(crate) fn configured_auto_detect_mode() -> AutoDetectMode {
    load_config()
        .get("auto_detect_mode")
        .and_then(|x| x.as_str())
        .and_then(AutoDetectMode::parse)
        .unwrap_or(AutoDetectMode::Off)
}

pub(crate) fn save_auto_detect_mode(mode: AutoDetectMode) {
    update_config(|cfg| cfg["auto_detect_mode"] = json!(mode.as_str()));
}

pub(crate) fn configured_hotwords() -> Vec<String> {
    let raw: Vec<String> = load_config()
        .get("hotwords")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    mr_ml::hotwords::sanitize_hotwords(&raw)
}

pub(crate) fn configured_hotword_presets() -> Vec<String> {
    let raw: Vec<String> = load_config()
        .get("hotword_presets")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();
    crate::hotwords::sanitize_preset_ids(&raw)
}

pub(crate) fn effective_hotwords() -> Vec<String> {
    crate::hotwords::merge_with_presets(&configured_hotwords(), &configured_hotword_presets())
}

pub(crate) fn configured_ctc_enabled() -> bool {
    load_config()
        .get("ctc_enabled")
        .and_then(|x| x.as_bool())
        .unwrap_or(true)
}

#[cfg(feature = "onnx")]
pub(crate) fn configured_diar_assign_min_sim() -> f64 {
    load_config()
        .get("diar")
        .and_then(|d| d.get("assign_min_sim"))
        .and_then(|x| x.as_f64())
        .unwrap_or(0.20)
}

#[cfg(feature = "onnx")]
pub(crate) fn configured_diar_new_speaker_min_sim() -> f64 {
    load_config()
        .get("diar")
        .and_then(|d| d.get("new_speaker_min_sim"))
        .and_then(|x| x.as_f64())
        .unwrap_or(0.35)
}

pub(crate) fn save_hotwords_cfg(
    hotwords: Vec<String>,
    ctc_enabled: Option<bool>,
    active_presets: Option<Vec<String>>,
) {
    update_config(|cfg| {
        cfg["hotwords"] = json!(mr_ml::hotwords::sanitize_hotwords(&hotwords));
        if let Some(e) = ctc_enabled {
            cfg["ctc_enabled"] = json!(e);
        }
        if let Some(ids) = active_presets {
            cfg["hotword_presets"] = json!(crate::hotwords::sanitize_preset_ids(&ids));
        }
    });
}

/// Путь обязан лежать внутри папки записей: иначе 404.
/// Файл может ещё не существовать (транскрипта нет) — тогда проверяем родителя.
pub(crate) fn inside_save_dir(p: &std::path::Path) -> bool {
    let dir = save_dir().canonicalize().unwrap_or_else(|_| save_dir());
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        dir.join(p)
    };
    if let Ok(real) = abs.canonicalize() {
        return real != dir && real.starts_with(&dir);
    }
    // Висячий симлинк может вести наружу, но canonicalize вернёт NotFound.
    if abs
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        return false;
    }
    match abs.parent().and_then(|par| par.canonicalize().ok()) {
        Some(rp) => rp == dir || rp.starts_with(&dir),
        None => false,
    }
}

/// Путь внутри папки записей: относительное имя резолвится от неё,
/// наружу (в том числе симлинком) не выпускаем.
pub(crate) fn resolve_in_save_dir(raw: &str) -> Option<PathBuf> {
    let path = PathBuf::from(raw);
    let path = if path.is_absolute() {
        path
    } else {
        // База абсолютная: иначе «..» внутри относительного save_dir уводит наружу
        // и inside_save_dir склеивает каталог второй раз.
        let dir = save_dir();
        let dir = dir.canonicalize().unwrap_or_else(|_| {
            std::env::current_dir()
                .map(|cwd| cwd.join(&dir))
                .unwrap_or(dir)
        });
        dir.join(path)
    };
    (path.file_name().is_some() && inside_save_dir(&path)).then_some(path)
}

pub(crate) fn save_dir() -> PathBuf {
    if let Some(s) = load_config().get("save_dir").and_then(|x| x.as_str()) {
        let p = PathBuf::from(shellexpand(s));
        let _ = std::fs::create_dir_all(&p);
        return p;
    }
    // На Windows HOME нет — домашняя папка в USERPROFILE [P5].
    let p = default_save_dir(home_dir().as_deref());
    let _ = std::fs::create_dir_all(&p);
    p
}

fn home_dir() -> Option<String> {
    ["HOME", "USERPROFILE"]
        .into_iter()
        .find_map(|key| std::env::var(key).ok().filter(|v| !v.is_empty()))
}

fn default_save_dir(home: Option<&str>) -> PathBuf {
    home.filter(|h| !h.is_empty())
        .map(|home| PathBuf::from(home).join("Recordings"))
        .unwrap_or_else(|| PathBuf::from("./Recordings"))
}

fn expand_tilde(s: &str, home: Option<&str>) -> String {
    let Some(home) = home.filter(|h| !h.is_empty()) else {
        return s.to_string();
    };
    // shellexpand разворачивает `~\` только на Windows, а конфиг хранит его и на других ОС.
    if let Some(tail) = s.strip_prefix("~\\").filter(|_| !cfg!(windows)) {
        return format!("{home}\\{tail}");
    }
    shellexpand::tilde_with_context(s, || Some(home)).into_owned()
}

pub(crate) fn shellexpand(s: &str) -> String {
    expand_tilde(s, home_dir().as_deref())
}

pub(crate) fn static_dir() -> PathBuf {
    // Ищем ui/web/static от текущей директории вверх (dev) или рядом с бинарником (prod)
    let mut cur = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    loop {
        let cand = cur.join("ui").join("web").join("static");
        if cand.is_dir() {
            return cand;
        }
        if !cur.pop() {
            break;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let cand = parent.join("static");
            if cand.is_dir() {
                return cand;
            }
        }
    }
    PathBuf::from("ui/web/static")
}

fn is_stale(entry: &std::fs::DirEntry, max_age: std::time::Duration) -> bool {
    entry
        .metadata()
        .ok()
        .and_then(|meta| meta.modified().ok())
        .is_none_or(|mtime| mtime.elapsed().unwrap_or_default() >= max_age)
}

pub(crate) fn cleanup_stale_files() {
    let dir = save_dir();
    let max_age = std::time::Duration::from_secs(15);
    // Сначала восстанавливаем хвост прерванной записи из сырья, и только
    // после успеха сырьё удаляется внутри recover_interrupted.
    let recovered = crate::recording::recover_interrupted(&dir, max_age);
    if recovered > 0 {
        crate::note!("Восстановлено прерванных записей: {recovered}");
    }
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            // Только собственные временные файлы: чужие `*.part` в общей папке не трогаем.
            let is_tmp = (name.starts_with('.')
                && (name.ends_with(".part")
                    || name.ends_with(".tmp.wav")
                    || name.ends_with(".recover.wav")
                    || ((name.contains(".video_in.") || name.contains(".video_out."))
                        && (name.ends_with(".mp4") || name.ends_with(".webm")))))
                || name.ends_with(".tmp.wav");
            if is_tmp && is_stale(&e, max_age) {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let packs_dir = packs::packs_root_dir(&app_data_dir());
    if let Ok(rd) = std::fs::read_dir(&packs_dir) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with(".import-")
                && !e.file_type().is_ok_and(|t| t.is_dir())
                && is_stale(&e, max_age)
            {
                let _ = std::fs::remove_file(e.path());
            } else if name.starts_with(".staging-")
                && e.file_type().is_ok_and(|t| t.is_dir())
                && is_stale(&e, max_age)
            {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn age_file(path: &Path, age: std::time::Duration) {
        let past = std::time::SystemTime::now() - age;
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(past)
            .unwrap();
    }

    #[test]
    fn corrupt_config_is_not_overwritten() {
        let env = crate::TempDataDir::new("config-corrupt");
        let path = env.path().join("config.json");
        std::fs::write(&path, b"{ broken").unwrap();

        update_config(|cfg| cfg["transcribed_count"] = json!(1));

        assert_eq!(std::fs::read(&path).unwrap(), b"{ broken");
        assert!(
            env.path().join("config.json.bak").exists(),
            "нет резервной копии"
        );

        // Исправленный файл снова обновляется, прежние ключи сохраняются.
        std::fs::write(&path, br#"{"save_dir":"/tmp/x"}"#).unwrap();
        update_config(|cfg| cfg["record_mode"] = json!("mix"));
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            (saved["save_dir"].as_str(), saved["record_mode"].as_str()),
            (Some("/tmp/x"), Some("mix"))
        );
    }

    #[test]
    fn tilde_expansion_keeps_home_contract() {
        let home = Some("/home/user");
        assert_eq!(expand_tilde("~/Recordings", home), "/home/user/Recordings");
        assert_eq!(
            expand_tilde("~\\Recordings", home),
            "/home/user\\Recordings"
        );
        assert_eq!(expand_tilde("~", home), "/home/user");
        assert_eq!(expand_tilde("relative/path", home), "relative/path");
        assert_eq!(expand_tilde("~other/x", home), "~other/x");
        assert_eq!(expand_tilde("~/Recordings", None), "~/Recordings");
        assert_eq!(expand_tilde("~\\Recordings", None), "~\\Recordings");
        assert_eq!(expand_tilde("~/Recordings", Some("")), "~/Recordings");
    }

    #[test]
    fn default_save_dir_uses_home_or_fallback() {
        assert_eq!(
            default_save_dir(Some("/home/user")),
            Path::new("/home/user").join("Recordings")
        );
        assert_eq!(default_save_dir(None), Path::new("./Recordings"));
        assert_eq!(default_save_dir(Some("")), Path::new("./Recordings"));
    }

    #[test]
    fn resolve_in_save_dir_bounds_paths_to_save_dir() {
        let (env, save) = crate::TempDataDir::new("config-resolve").with_save_dir("Recordings");
        let inside = save.join("meeting.wav");
        std::fs::write(&inside, b"x").unwrap();
        let expected = std::fs::canonicalize(&inside).unwrap();
        assert_eq!(resolve_in_save_dir("meeting.wav"), Some(expected));
        assert_eq!(
            resolve_in_save_dir(&inside.to_string_lossy()),
            Some(inside.clone())
        );
        assert!(
            resolve_in_save_dir("missing.wav").is_some(),
            "файл может ещё не существовать"
        );
        assert_eq!(resolve_in_save_dir("../outside.wav"), None);
        assert!(
            !inside_save_dir(&save),
            "сама папка записей не является файлом внутри неё"
        );
        let outside = env.path().join("outside.wav");
        assert_eq!(resolve_in_save_dir(&outside.to_string_lossy()), None);

        #[cfg(unix)]
        {
            let target = env.path().join("outside");
            std::fs::create_dir_all(&target).unwrap();
            std::os::unix::fs::symlink(&target, save.join("link")).unwrap();
            assert_eq!(
                resolve_in_save_dir("link/file.wav"),
                None,
                "симлинк наружу не проходит"
            );
            std::os::unix::fs::symlink(
                env.path().join("missing_outside.wav"),
                save.join("dangling_out.wav"),
            )
            .unwrap();
            assert_eq!(
                resolve_in_save_dir("dangling_out.wav"),
                None,
                "висячий симлинк наружу не проходит"
            );

            let cwd = std::env::current_dir().unwrap();
            let mut rel_save = PathBuf::new();
            for _ in 0..cwd.components().count() {
                rel_save.push("..");
            }
            for c in save.components() {
                if !matches!(c, std::path::Component::RootDir) {
                    rel_save.push(c);
                }
            }
            std::fs::write(
                env.path().join("config.json"),
                serde_json::to_vec(&json!({"save_dir": rel_save})).unwrap(),
            )
            .unwrap();
            assert!(!inside_save_dir(&save));
            assert_eq!(
                resolve_in_save_dir("meeting.wav"),
                Some(std::fs::canonicalize(&inside).unwrap())
            );
            assert_eq!(resolve_in_save_dir("../outside.wav"), None);
        }
    }

    #[test]
    fn cleanup_stale_files_removes_old_temp_files_and_pack_staging() {
        let (env, save) = crate::TempDataDir::new("config-stale").with_save_dir("Recordings");

        let old_age = std::time::Duration::from_secs(60);
        let stale_files = [
            save.join(".dl.part"),
            save.join(".take.tmp.wav"),
            save.join(".take.recover.wav"),
            save.join("legacy.tmp.wav"),
            save.join(".take.video_in.1.0.mp4"),
            save.join(".take.video_out.1.0.webm"),
        ];
        for p in &stale_files {
            std::fs::write(p, b"stale").unwrap();
            age_file(p, old_age);
        }
        let non_dot_video = save.join("take.video_in.1.0.mp4");
        std::fs::write(&non_dot_video, b"keep").unwrap();
        age_file(&non_dot_video, old_age);
        let active_take = save.join(".active_take.mic.f32");
        std::fs::write(&active_take, b"active").unwrap();
        let fresh_tmp = save.join(".fresh.tmp.wav");
        std::fs::write(&fresh_tmp, b"fresh").unwrap();
        let foreign_part = save.join("browser.part");
        std::fs::write(&foreign_part, b"keep").unwrap();
        age_file(&foreign_part, old_age);

        let packs_dir = packs::packs_root_dir(env.path());
        let stale_import = packs_dir.join(".import-123.zip");
        std::fs::write(&stale_import, b"zip").unwrap();
        age_file(&stale_import, old_age);
        let fresh_import = packs_dir.join(".import-fresh.zip");
        std::fs::write(&fresh_import, b"zip").unwrap();

        let fresh_staging = packs_dir.join(".staging-fresh");
        std::fs::create_dir_all(&fresh_staging).unwrap();
        std::fs::write(fresh_staging.join("manifest.json"), b"{}").unwrap();

        #[cfg(unix)]
        let stale_staging = {
            let p = packs_dir.join(".staging-old");
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("manifest.json"), b"{}").unwrap();
            std::fs::File::open(&p)
                .unwrap()
                .set_modified(std::time::SystemTime::now() - old_age)
                .unwrap();
            p
        };

        cleanup_stale_files();

        for p in &stale_files {
            assert!(!p.exists(), "устаревший файл остался: {p:?}");
        }
        assert!(active_take.exists(), "активный файл не должен удаляться");
        assert!(fresh_tmp.exists(), "свежий tmp удалён раньше срока");
        assert!(foreign_part.exists(), "чужой .part не должен удаляться");
        assert!(
            non_dot_video.exists(),
            "файл без ведущей точки не должен удаляться"
        );
        assert!(!stale_import.exists(), "устаревший .import остался");
        assert!(fresh_import.exists(), "свежий .import удалён");
        assert!(fresh_staging.exists(), "свежий .staging удалён");
        #[cfg(unix)]
        assert!(!stale_staging.exists(), "устаревший .staging остался");
    }
}
