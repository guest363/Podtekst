//! Свои записи можно удалять вместе с расшифровкой. Всё, что попало в папку
//! записей извне (положили вручную, принесли из другого приложения), при
//! удалении из UI только скрывается: исходный файл на диске остаётся.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde_json::{json, Value};

use crate::config::{app_data_dir, config_lock};

#[derive(Default)]
pub(crate) struct Registry {
    owned: Vec<String>,
    imported: Vec<String>,
    hidden: Vec<String>,
}

fn registry_path() -> PathBuf {
    app_data_dir().join("media_registry.json")
}

/// Абсолютный путь без `..`; существующий файл — через canonicalize,
/// ещё не созданный — через канонический родительский каталог.
fn normalize(p: &Path) -> String {
    let abs = if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(p)
    };
    if let Ok(real) = abs.canonicalize() {
        return real.to_string_lossy().into_owned();
    }
    if let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) {
        if let Ok(dir) = parent.canonicalize() {
            return dir.join(name).to_string_lossy().into_owned();
        }
    }
    abs.to_string_lossy().into_owned()
}

fn load() -> Registry {
    let raw: Value = std::fs::read_to_string(registry_path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({}));
    let list = |key: &str| -> Vec<String> {
        raw.get(key)
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str())
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default()
    };
    Registry {
        owned: list("owned"),
        imported: list("imported"),
        hidden: list("hidden"),
    }
}

fn save(reg: &Registry) {
    let _ = std::fs::create_dir_all(app_data_dir());
    let body = json!({"owned": reg.owned, "imported": reg.imported, "hidden": reg.hidden});
    if let Ok(text) = serde_json::to_string_pretty(&body) {
        // Реестр хранит полные пути всех записей: файл только для владельца.
        let _ = crate::fsutil::write_atomic_private(&registry_path(), text.as_bytes());
    }
}

fn update(f: impl FnOnce(&mut Registry)) {
    config_lock(|| {
        let mut reg = load();
        f(&mut reg);
        save(&reg);
    });
}

/// Имя, которое рекордер генерирует сам: `ЧЧ:ММ-ЧЧ:ММ__ДД-ММ-ГГГГ.wav`
/// (на Windows двоеточия заменены дефисами, при совпадении — суффикс ` (2)`).
fn legacy_recording_name(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    if !ext.eq_ignore_ascii_case("wav") {
        return false;
    }
    let stem = strip_copy_suffix(stem);
    // Старый формат рекордера: `[12:00-12:30__26-10-2026].wav`.
    let stem = stem
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(stem);
    let Some((clock, date)) = stem.split_once("__") else {
        return false;
    };
    let clock_ok = clock.len() == 11
        && clock.as_bytes().iter().enumerate().all(|(i, c)| {
            if [2, 5, 8].contains(&i) {
                *c == b':' || *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        });
    // Unix: `12:00-12:30`, Windows: `12-00-12-30`.
    let clock_ok = clock_ok && clock.as_bytes()[2] == clock.as_bytes()[8];
    let date_ok = date.len() == 10
        && date.as_bytes().iter().enumerate().all(|(i, c)| {
            if [2, 5].contains(&i) {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        });
    clock_ok && date_ok
}

fn strip_copy_suffix(s: &str) -> &str {
    if !s.ends_with(')') {
        return s;
    }
    if let Some(i) = s.rfind(" (") {
        if s[i + 2..s.len() - 1].chars().all(|c| c.is_ascii_digit()) {
            return &s[..i];
        }
    }
    s
}

impl Registry {
    pub(crate) fn is_owned(&self, path: &Path) -> bool {
        let key = normalize(path);
        if self.imported.iter().any(|p| p == &key) {
            return false;
        }
        self.owned.iter().any(|p| p == &key) || legacy_recording_name(path)
    }

    pub(crate) fn is_hidden(&self, path: &Path) -> bool {
        let key = normalize(path);
        self.hidden.iter().any(|p| p == &key)
    }
}

pub(crate) fn load_registry() -> Registry {
    load()
}

pub(crate) fn mark_owned(path: &Path) {
    let key = normalize(path);
    update(|reg| {
        if !reg.owned.iter().any(|p| p == &key) {
            reg.owned.push(key);
        }
    });
}

pub(crate) fn unmark_owned(path: &Path) {
    let key = normalize(path);
    update(|reg| reg.owned.retain(|p| p != &key));
}

/// Запомнить файл, скопированный извне: даже если имя похоже на запись
/// рекордера, удалять его нельзя — только убирать из списка.
pub(crate) fn mark_imported(path: &Path) {
    let key = normalize(path);
    update(|reg| {
        if !reg.imported.iter().any(|p| p == &key) {
            reg.imported.push(key);
        }
    });
}

pub(crate) fn hide(path: &Path) {
    let key = normalize(path);
    update(|reg| {
        if !reg.hidden.iter().any(|p| p == &key) {
            reg.hidden.push(key);
        }
    });
}

pub(crate) fn path_renamed(old: &Path, new: &Path) {
    let from = normalize(old);
    let to = normalize(new);
    update(|reg| {
        for list in [&mut reg.owned, &mut reg.imported, &mut reg.hidden] {
            for p in list.iter_mut() {
                if p == &from {
                    *p = to.clone();
                }
            }
        }
    });
}

/// Верхняя граница кэшей листинга: без неё удалённые записи оставались в памяти навсегда.
const CACHE_LIMIT: usize = 4096;

pub(crate) type FileCache = std::collections::HashMap<String, (u64, u64, f64)>;

pub(crate) fn cached_value(
    cache: &Mutex<FileCache>,
    key: String,
    len: u64,
    mtime: u64,
    compute: impl FnOnce() -> f64,
) -> f64 {
    if let Ok(guard) = cache.lock() {
        if let Some((l, m, d)) = guard.get(&key) {
            if *l == len && *m == mtime {
                return *d;
            }
        }
    }
    let d = compute();
    if let Ok(mut guard) = cache.lock() {
        if guard.len() >= CACHE_LIMIT && !guard.contains_key(&key) {
            // Одна запись вместо clear(): полный сброс заставлял архив
            // зондировать все файлы заново на каждом обновлении списка.
            if let Some(victim) = guard.keys().next().cloned() {
                guard.remove(&victim);
            }
        }
        guard.insert(key, (len, mtime, d));
    }
    d
}

static DURATION_CACHE: OnceLock<Mutex<FileCache>> = OnceLock::new();

/// Длительность файла с кэшем по (путь, размер, mtime): `ffprobe` — внешний процесс,
/// а список записей запрашивается при каждом обновлении UI.
pub(crate) fn media_duration_cached(path: &Path, len: u64, mtime: u64) -> f64 {
    let cache = DURATION_CACHE.get_or_init(|| Mutex::new(FileCache::new()));
    cached_value(
        cache,
        path.to_string_lossy().to_string(),
        len,
        mtime,
        || mr_audio::decode::media_duration_sec(path).unwrap_or(0.0),
    )
}

/// Сброс после установки ffprobe: старые длительности прочитаны прежней версией.
pub(crate) fn invalidate_durations() {
    if let Some(cache) = DURATION_CACHE.get() {
        if let Ok(mut guard) = cache.lock() {
            guard.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_own_recording_names_only() {
        assert!(legacy_recording_name(Path::new(
            "12:00-12:30__26-10-2026.wav"
        )));
        assert!(legacy_recording_name(Path::new(
            "12-00-12-30__26-10-2026 (2).wav"
        )));
        assert!(legacy_recording_name(Path::new(
            "[18:16-18:16__25-10-2026].wav"
        )));
        assert!(!legacy_recording_name(Path::new("важная встреча.wav")));
        assert!(!legacy_recording_name(Path::new(
            "12:00-12:30__26-10-2026.mp3"
        )));
    }

    #[test]
    fn imported_flag_wins_over_recording_name() {
        let mut reg = Registry::default();
        let p = Path::new("12:00-12:30__26-10-2026.wav");
        assert!(reg.is_owned(p));
        reg.imported.push(normalize(p));
        assert!(!reg.is_owned(p), "импортированный файл нельзя удалять");
    }

    #[test]
    fn strip_copy_suffix_only_for_numbered_copies() {
        assert_eq!(strip_copy_suffix("запись (2)"), "запись");
        assert_eq!(strip_copy_suffix("запись (важно)"), "запись (важно)");
        assert_eq!(strip_copy_suffix("запись"), "запись");
    }

    #[test]
    fn cache_evicts_single_entry_instead_of_clearing() {
        let cache = Mutex::new(FileCache::new());
        for i in 0..CACHE_LIMIT {
            cached_value(&cache, format!("k{i}"), 0, 0, || i as f64);
        }
        cached_value(&cache, "extra".to_string(), 0, 0, || 1.0);
        let guard = cache.lock().unwrap();
        assert_eq!(guard.len(), CACHE_LIMIT);
        assert!(guard.contains_key("extra"));
        let missing = (0..CACHE_LIMIT)
            .filter(|i| !guard.contains_key(&format!("k{i}")))
            .count();
        assert_eq!(missing, 1, "вытеснена ровно одна запись");
    }

    #[test]
    fn cached_value_reuses_matching_stamp_and_recomputes_on_change() {
        let cache = Mutex::new(FileCache::new());
        let first = cached_value(&cache, "k".to_string(), 1, 1, || 2.0);
        let second = cached_value(&cache, "k".to_string(), 1, 1, || {
            panic!("совпавший штамп не должен пересчитываться")
        });
        let third = cached_value(&cache, "k".to_string(), 2, 1, || 3.0);
        assert_eq!((first, second, third), (2.0, 2.0, 3.0));
    }
}
