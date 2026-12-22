use std::path::{Path, PathBuf};

use mr_packs as packs;
use serde_json::json;

use super::super::transcript_names::rename_voiceprint_names_scoped;
use super::super::{lock_people, lock_voiceprints};
use super::packs::{people_json_files, resolve_target_pack};
use crate::config::app_data_dir;
use crate::fsutil::write_atomic_private;

fn external_people_path() -> PathBuf {
    app_data_dir().join("external_people.json")
}

pub(crate) fn load_external_people() -> Vec<serde_json::Value> {
    let path = external_people_path();
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                log::warn!(
                    target: "json",
                    path = crate::logging::file_token(&path),
                    error = error.to_string();
                    "ev=json.load"
                );
            }
            return Vec::new();
        }
    };
    match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(value) => value.as_array().cloned().unwrap_or_default(),
        Err(error) => {
            log::warn!(
                target: "json",
                path = crate::logging::file_token(&path),
                error = error.to_string();
                "ev=json.load"
            );
            Vec::new()
        }
    }
}

pub(crate) fn save_external_people(list: &[serde_json::Value]) {
    let _ = write_atomic_private(
        &external_people_path(),
        serde_json::to_string_pretty(&json!(list))
            .unwrap_or_default()
            .as_bytes(),
    );
}

pub(crate) fn read_people_list(path: &Path) -> Option<Vec<serde_json::Value>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) => {
            if error.kind() != std::io::ErrorKind::NotFound {
                log::warn!(
                    target: "json",
                    path = crate::logging::file_token(path),
                    error = error.to_string();
                    "ev=json.load"
                );
            }
            return None;
        }
    };
    let v: serde_json::Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            log::warn!(
                target: "json",
                path = crate::logging::file_token(path),
                error = error.to_string();
                "ev=json.load"
            );
            return None;
        }
    };
    if let Some(arr) = v.as_array() {
        return Some(arr.clone());
    }
    v.as_object().map(|map| {
        map.iter()
            .map(|(k, r)| json!({"name": k, "role": r}))
            .collect()
    })
}

pub(crate) fn same_name(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

pub(crate) fn update_people(
    old: &str,
    new_name: &str,
    role: Option<&str>,
    target_pack_id: Option<&str>,
    from_pack_id: Option<&str>,
) -> bool {
    let _people = lock_people();
    let clean_target = target_pack_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let clean_from = from_pack_id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if clean_target
        .as_deref()
        .is_some_and(|id| packs::validate_pack_id(id).is_err())
        || clean_from
            .as_deref()
            .is_some_and(|id| packs::validate_pack_id(id).is_err())
    {
        return false;
    }
    let scoped_ids: Option<Vec<String>> = match (&clean_target, &clean_from) {
        (Some(target_id), from) => {
            let from_pack = from
                .clone()
                .unwrap_or_else(|| resolve_target_pack(old, None));
            let mut ids = vec![from_pack, target_id.clone()];
            ids.sort();
            ids.dedup();
            Some(ids)
        }
        (None, Some(from_pack)) => Some(vec![from_pack.clone()]),
        (None, None) => None,
    };
    let mut moved = false;
    if let Some(target_id) = clean_target.as_deref() {
        let from_pack = clean_from
            .clone()
            .unwrap_or_else(|| resolve_target_pack(old, None));
        if from_pack != target_id {
            let move_res = {
                let _vp = lock_voiceprints();
                packs::move_person_pack(&app_data_dir(), old, &from_pack, target_id)
            };
            if let Err(e) = move_res {
                crate::note!(
                    "[warn] move_person_pack {} from {} to {}: {}",
                    crate::logging::speaker_token(old),
                    from_pack,
                    target_id,
                    e
                );
                // Ошибка переноса прерывает операцию: иначе очистка дублей ниже удалит контакт везде.
                return false;
            }
            let mut ext = load_external_people();
            let before = ext.len();
            ext.retain(|p| !same_name(p.get("name").and_then(|x| x.as_str()).unwrap_or(""), old));
            if ext.len() != before {
                save_external_people(&ext);
            }
            moved = true;
        }
    }
    let files: Vec<std::path::PathBuf> = match &scoped_ids {
        Some(ids) => {
            let root = packs::packs_root_dir(&app_data_dir());
            let mut files: Vec<_> = ids
                .iter()
                .map(|id| root.join(id).join("people.json"))
                .filter(|path| path.is_file())
                .collect();
            files.sort();
            files.dedup();
            files
        }
        None => people_json_files(),
    };
    let mut found = moved;
    for file in files {
        let Some(mut list) = read_people_list(&file) else {
            continue;
        };
        let mut changed = false;
        for p in &mut list {
            let name = p.get("name").and_then(|x| x.as_str()).unwrap_or("");
            if same_name(name, old) {
                p["name"] = json!(new_name);
                if let Some(r) = role.filter(|r| !r.trim().is_empty()) {
                    p["role"] = json!(r);
                }
                changed = true;
                found = true;
            }
        }
        if changed {
            let _ = write_atomic_private(
                &file,
                serde_json::to_string_pretty(&list)
                    .unwrap_or_default()
                    .as_bytes(),
            );
        }
    }
    let mut ext = load_external_people();
    let mut changed = false;
    for p in &mut ext {
        let name = p.get("name").and_then(|x| x.as_str()).unwrap_or("");
        if same_name(name, old) {
            p["name"] = json!(new_name);
            if let Some(r) = role.filter(|r| !r.trim().is_empty()) {
                p["role"] = json!(r);
            }
            changed = true;
            found = true;
        }
    }
    if changed {
        save_external_people(&ext);
    }
    if found && !same_name(old, new_name) {
        rename_voiceprint_names_scoped(old, new_name, scoped_ids.as_deref());
    }
    found
}
