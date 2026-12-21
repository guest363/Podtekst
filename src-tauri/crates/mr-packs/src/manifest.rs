use std::fs;
use std::path::Path;

use serde_json::json;

use super::{
    now_epoch_secs, packs_root_dir, validate_pack_id, write_json_atomic, PackInfo, PackManifest,
    PacksError, Result,
};

/// Прочитать манифест пакета; битый JSON — это ошибка (данные не подменяем суррогатом).
pub(crate) fn read_manifest(pack_dir: &Path) -> Result<PackManifest> {
    let path = pack_dir.join("manifest.json");
    let dirname = || {
        pack_dir
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default()
    };
    match fs::read_to_string(&path) {
        Ok(text) => {
            let mut m: PackManifest = serde_json::from_str(&text)?;
            if m.id.is_empty() {
                m.id = dirname();
            }
            Ok(m)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(PackManifest {
            id: dirname(),
            name: dirname(),
            version: 2,
            enabled: true,
            description: String::new(),
            created_at: now_epoch_secs(),
        }),
        Err(e) => Err(e.into()),
    }
}

pub(crate) fn count_json_array(path: &Path, key: Option<&str>) -> usize {
    let Ok(text) = fs::read_to_string(path) else {
        return 0;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
        return 0;
    };
    match (&v, key) {
        (serde_json::Value::Array(a), _) => a.len(),
        (serde_json::Value::Object(map), Some(k)) => map
            .get(k)
            .and_then(|x| x.as_array())
            .map(|a| a.len())
            .unwrap_or(0),
        _ => 0,
    }
}

pub fn ensure_default_pack(app_data: &Path) -> Result<std::path::PathBuf> {
    let dir = packs_root_dir(app_data).join("default");
    fs::create_dir_all(dir.join("snippets"))?;
    if !dir.join("manifest.json").exists() {
        let m = PackManifest {
            id: "default".to_string(),
            name: "Основной профиль".to_string(),
            version: 2,
            enabled: true,
            description: "Локальная база участников и голосовых отпечатков".to_string(),
            created_at: now_epoch_secs(),
        };
        write_json_atomic(&dir.join("manifest.json"), &m)?;
    }
    Ok(dir)
}

pub fn list_packs(app_data: &Path) -> Result<Vec<PackInfo>> {
    ensure_default_pack(app_data)?;
    let root = packs_root_dir(app_data);
    let mut out = Vec::new();
    let mut entries: Vec<_> = fs::read_dir(&root)?.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| {
        let n = e.file_name().to_string_lossy().to_string();
        (if n == "default" { 0 } else { 1 }, n)
    });
    for entry in entries {
        let dir = entry.path();
        if !dir.is_dir() || entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        let m = match read_manifest(&dir) {
            Ok(m) => m,
            Err(e) => {
                // Один битый пакет не должен прятать остальные из списка.
                eprintln!("предупреждение: пакет {} пропущен: {e}", dir.display());
                continue;
            }
        };
        let people_count = count_json_array(&dir.join("people.json"), None);
        let voiceprints_count = count_json_array(&dir.join("voiceprints.json"), Some("profiles"));
        let snippets_count = fs::read_dir(dir.join("snippets"))
            .map(|rd| {
                rd.filter_map(|e| e.ok())
                    .filter(|e| e.path().extension().is_some_and(|x| x == "wav"))
                    .count()
            })
            .unwrap_or(0);
        out.push(PackInfo {
            id: m.id,
            name: m.name,
            version: m.version,
            enabled: m.enabled,
            description: m.description,
            created_at: m.created_at,
            path: dir,
            people_count,
            voiceprints_count,
            snippets_count,
        });
    }
    Ok(out)
}

/// Директории включённых пакетов — лёгкий путь без парсинга people/voiceprints
/// (вызывается на каждой транскрибации и в каждом people-эндпоинте).
pub fn get_active_packs(app_data: &Path) -> Result<Vec<std::path::PathBuf>> {
    ensure_default_pack(app_data)?;
    let root = packs_root_dir(app_data);
    let mut out = Vec::new();
    for entry in fs::read_dir(&root)?.filter_map(|e| e.ok()) {
        let dir = entry.path();
        if !dir.is_dir() || entry.file_name().to_string_lossy().starts_with('.') {
            continue;
        }
        if read_manifest(&dir).map(|m| m.enabled).unwrap_or(false) {
            out.push(dir);
        }
    }
    // Детерминированный порядок: read_dir зависит от ФС и меняет приоритет тёзок.
    out.sort();
    Ok(out)
}

/// Включить/выключить пакет. Битый манифест — ошибка, а не тихая перезапись
/// (иначе одно нажатие чекбокса стёрло бы имя и описание пакета).
pub fn set_pack_enabled(app_data: &Path, pack_id: &str, enabled: bool) -> Result<bool> {
    let pack_id = validate_pack_id(pack_id)?;
    let dir = packs_root_dir(app_data).join(pack_id);
    let manifest_path = dir.join("manifest.json");
    if !dir.is_dir() {
        return Ok(false);
    }
    // Патчим только поле enabled в существующем JSON — чужие поля сохраняются.
    let m = read_manifest(&dir)?;
    let mut value: serde_json::Value = match fs::read_to_string(&manifest_path) {
        Ok(text) => serde_json::from_str(&text)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => serde_json::to_value(&m)?,
        Err(error) => return Err(error.into()),
    };
    let Some(object) = value.as_object_mut() else {
        return Err(PacksError::Other("manifest.json повреждён".to_string()));
    };
    object.insert("enabled".to_string(), json!(enabled));
    write_json_atomic(&manifest_path, &value)?;
    Ok(true)
}

/// `""` — пространство неизвестно; чужое не подставляем, иначе профили отбросятся.
pub fn create_pack(app_data: &Path, name: &str, description: &str) -> Result<PackInfo> {
    create_pack_with_space(app_data, name, description, "")
}

/// Пространство нужно вызывающему, чтобы новые отпечатки не смешались с чужими.
pub fn create_pack_with_space(
    app_data: &Path,
    name: &str,
    description: &str,
    embedding_space: &str,
) -> Result<PackInfo> {
    let clean = name.trim();
    if clean.is_empty() {
        return Err(PacksError::Other(
            "Название пакета не может быть пустым".to_string(),
        ));
    }
    ensure_default_pack(app_data)?;
    let root = packs_root_dir(app_data);
    let mut pid = super::slugify(clean);
    let base = pid.clone();
    let mut idx = 2;
    while root.join(&pid).exists() {
        pid = format!("{base}-{idx}");
        idx += 1;
    }
    let dir = root.join(&pid);
    let m = PackManifest {
        id: pid.clone(),
        name: clean.to_string(),
        version: 2,
        enabled: true,
        description: description.trim().to_string(),
        created_at: now_epoch_secs(),
    };
    let staging = super::transfer::staging_dir_path(&root, &pid);
    let result = (|| -> Result<()> {
        fs::create_dir_all(staging.join("snippets"))?;
        write_json_atomic(&staging.join("manifest.json"), &m)?;
        write_json_atomic(&staging.join("people.json"), &json!([]))?;
        write_json_atomic(
            &staging.join("voiceprints.json"),
            &super::voiceprints_v3(vec![], embedding_space),
        )?;
        fs::rename(&staging, &dir)?;
        Ok(())
    })();
    if let Err(err) = result {
        let _ = fs::remove_dir_all(&staging);
        return Err(err);
    }
    Ok(PackInfo {
        id: m.id,
        name: m.name,
        version: m.version,
        enabled: m.enabled,
        description: m.description,
        created_at: m.created_at,
        path: dir,
        people_count: 0,
        voiceprints_count: 0,
        snippets_count: 0,
    })
}

pub fn delete_pack(app_data: &Path, pack_id: &str) -> Result<bool> {
    let pack_id = validate_pack_id(pack_id)?;
    if pack_id == "default" {
        return Ok(false);
    }
    let dir = packs_root_dir(app_data).join(pack_id);
    if !dir.is_dir() {
        return Ok(false);
    }
    fs::remove_dir_all(&dir)?;
    Ok(!dir.exists())
}

pub fn pack_info_of(app_data: &Path, pack_id: &str) -> Result<PackInfo> {
    let pack_id = validate_pack_id(pack_id)?;
    let infos = list_packs(app_data)?;
    infos
        .into_iter()
        .find(|p| p.id == pack_id)
        .ok_or_else(|| PacksError::NotFound(pack_id.to_string()))
}

pub fn get_pack_manifest(app_data: &Path, pack_id: &str) -> Result<PackManifest> {
    let pack_id = validate_pack_id(pack_id)?;
    let dir = packs_root_dir(app_data).join(pack_id);
    if !dir.is_dir() {
        return Err(PacksError::NotFound(pack_id.to_string()));
    }
    read_manifest(&dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::tmp_app;

    #[test]
    fn toggle_and_delete() {
        let (_g, app) = tmp_app("toggle");
        let pack = create_pack(&app, "Временный", "").unwrap();
        assert!(set_pack_enabled(&app, &pack.id, false).unwrap());
        let infos = list_packs(&app).unwrap();
        assert!(infos.iter().any(|p| p.id == "default"));
        let found = infos.iter().find(|p| p.id == pack.id).unwrap();
        assert!(!found.enabled);
        assert!(delete_pack(&app, &pack.id).unwrap());
        assert!(!delete_pack(&app, "default").unwrap());
    }

    #[test]
    fn traversal_rejected() {
        let (_g, app) = tmp_app("traversal");
        for bad in ["../evil", "a/b", "a\\b", "..", "", "C:evil", "pack:stream"] {
            assert!(set_pack_enabled(&app, bad, true).is_err(), "{bad:?}");
            assert!(delete_pack(&app, bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn corrupted_manifest_is_error_not_silent_reset() {
        let (_g, app) = tmp_app("corrupt");
        let pack = create_pack(&app, "Имя пакета", "описание").unwrap();
        let dir = packs_root_dir(&app).join(&pack.id);
        std::fs::write(dir.join("manifest.json"), "{ битый json").unwrap();
        let err = set_pack_enabled(&app, &pack.id, false).unwrap_err();
        assert!(err.to_string().contains("JSON"), "{err}");
        assert_eq!(
            std::fs::read_to_string(dir.join("manifest.json")).unwrap(),
            "{ битый json"
        );
    }

    #[test]
    fn active_packs_light_path_skips_disabled() {
        let (_g, app) = tmp_app("active");
        let off = create_pack(&app, "Выключенный", "").unwrap();
        assert!(set_pack_enabled(&app, &off.id, false).unwrap());
        let active = get_active_packs(&app).unwrap();
        assert!(active.iter().any(|p| p.ends_with("default")));
        assert_eq!(active.len(), 1);
    }

    #[test]
    fn toggle_preserves_unknown_manifest_fields() {
        let (_g, app) = tmp_app("toggle-extra");
        let pack = create_pack(&app, "Пакет", "").unwrap();
        let file = packs_root_dir(&app).join(&pack.id).join("manifest.json");
        let mut value: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        value["future_field"] = json!("keep");
        std::fs::write(&file, serde_json::to_string(&value).unwrap()).unwrap();
        assert!(set_pack_enabled(&app, &pack.id, false).unwrap());
        let after: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(after["enabled"], false);
        assert_eq!(after["future_field"], "keep");
    }

    #[test]
    fn created_pack_writes_v3_voiceprints() {
        let (_g, app) = tmp_app("v3");
        let pack = create_pack(&app, "Пакет", "").unwrap();
        let v: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(packs_root_dir(&app).join(&pack.id).join("voiceprints.json"))
                .unwrap(),
        )
        .unwrap();
        assert_eq!(v["version"], 3);
        assert_eq!(v["profiles"].as_array().unwrap().len(), 0);

        let known = create_pack_with_space(&app, "Пакет со space", "", "space-a").unwrap();
        let v: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(
                packs_root_dir(&app)
                    .join(&known.id)
                    .join("voiceprints.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(v["version"], 3);
        assert_eq!(v["embedding_space"], "space-a");
    }

    #[test]
    fn list_packs_skips_corrupted_manifest() {
        let (_g, app) = tmp_app("skip-corrupt");
        let good = create_pack(&app, "Хороший", "").unwrap();
        let bad = create_pack(&app, "Плохой", "").unwrap();
        std::fs::write(
            packs_root_dir(&app).join(&bad.id).join("manifest.json"),
            "{ битый",
        )
        .unwrap();
        let packs = list_packs(&app).unwrap();
        assert!(packs.iter().any(|p| p.id == good.id));
        assert!(!packs.iter().any(|p| p.id == bad.id));
    }

    #[test]
    fn hidden_dot_dirs_are_skipped_by_list_and_active() {
        let (_g, app) = tmp_app("skip-dot");
        let hidden = packs_root_dir(&app).join(".staging-123");
        fs::create_dir_all(&hidden).unwrap();
        write_json_atomic(
            &hidden.join("manifest.json"),
            &PackManifest {
                id: "staging".to_string(),
                name: "Hidden".to_string(),
                version: 2,
                enabled: true,
                description: String::new(),
                created_at: String::new(),
            },
        )
        .unwrap();

        let packs = list_packs(&app).unwrap();
        assert!(!packs.iter().any(|p| p.id == "staging" || p.path == hidden));
        let active = get_active_packs(&app).unwrap();
        assert!(!active.iter().any(|p| p == &hidden));
    }
}
