use std::collections::HashSet;
use std::fs;
use std::path::Path;

use serde_json::{json, Value};

use super::super::{voiceprint_parts, voiceprints_v3, PacksError, Result};

/// Слияние людей: битый существующий файл — ошибка (иначе потеряем всех участников).
pub(super) fn prepare_people(target_dir: &Path, new_people: &Value) -> Result<Vec<Value>> {
    let p_file = target_dir.join("people.json");
    let mut merged: Vec<Value> = match fs::read_to_string(&p_file) {
        Ok(text) => serde_json::from_str(&text)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
        Err(e) => return Err(e.into()),
    };
    let mut seen: HashSet<String> = merged
        .iter()
        .filter_map(|p| p.get("name")?.as_str().map(|s| s.trim().to_lowercase()))
        .collect();
    if let Some(arr) = new_people.as_array() {
        for item in arr {
            if let Some(name) = item.get("name").and_then(|n| n.as_str()) {
                let key = name.trim().to_lowercase();
                if !key.is_empty() && !seen.contains(&key) {
                    seen.insert(key);
                    merged.push(item.clone());
                }
            }
        }
    }
    Ok(merged)
}

/// Чужое пространство сохраняем: иначе импорт теряет привязку векторов.
pub(super) fn normalize_voiceprints(vp: Value, embedding_space: &str) -> Result<Value> {
    let (profiles, space) = voiceprint_parts(&vp)?;
    let space = if space.is_empty() {
        embedding_space.to_string()
    } else {
        space
    };
    Ok(voiceprints_v3(profiles, &space))
}

fn profile_key(profile: &Value) -> Option<String> {
    let name = profile.get("name")?.as_str()?.trim().to_lowercase();
    (!name.is_empty()).then_some(name)
}

/// Существующий профиль важнее импортированного: импорт не должен затирать
/// накопленную биометрию. Пространства не смешиваем: несовпадение — ошибка.
pub(super) fn prepare_voiceprints_with_accepted(
    target_dir: &Path,
    new_vp: &Value,
    embedding_space: &str,
) -> Result<(Value, Vec<Value>)> {
    let vp_file = target_dir.join("voiceprints.json");
    let existing = match fs::read_to_string(&vp_file) {
        Ok(text) => serde_json::from_str::<Value>(&text)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            json!({"version": 3, "profiles": []})
        }
        Err(e) => return Err(e.into()),
    };
    let (mut profiles, existing_space) = voiceprint_parts(&existing)?;
    let (incoming, incoming_space) = voiceprint_parts(new_vp)?;
    if !existing_space.is_empty() && !incoming_space.is_empty() && existing_space != incoming_space
    {
        return Err(PacksError::Other(format!(
            "несовместимые пространства отпечатков: {existing_space} vs {incoming_space}"
        )));
    }
    let space = if !existing_space.is_empty() {
        existing_space
    } else if !incoming_space.is_empty() {
        incoming_space
    } else {
        embedding_space.to_string()
    };
    let mut seen: HashSet<String> = profiles.iter().filter_map(profile_key).collect();
    let mut accepted = Vec::new();
    for profile in incoming {
        let Some(key) = profile_key(&profile) else {
            continue;
        };
        if seen.insert(key) {
            accepted.push(profile.clone());
            profiles.push(profile);
        }
    }
    Ok((voiceprints_v3(profiles, &space), accepted))
}

pub(super) fn prepare_voiceprints(
    target_dir: &Path,
    new_vp: &Value,
    embedding_space: &str,
) -> Result<Value> {
    prepare_voiceprints_with_accepted(target_dir, new_vp, embedding_space).map(|(vp, _)| vp)
}

type SnippetBlob = (String, Vec<u8>);
type SnippetRename = (String, String);

/// Сниппеты из импорта не затирают чужие файлы: при совпадении имени выдаём
/// новое имя и перенаправляем ссылки импортированных профилей.
pub(crate) fn plan_snippets(
    dir: &Path,
    blobs: Vec<SnippetBlob>,
) -> (Vec<SnippetBlob>, Vec<SnippetRename>) {
    let mut planned: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(blobs.len());
    let mut remap = Vec::new();
    for (fname, blob) in blobs {
        let mut new_name = fname.clone();
        let mut idx = 2;
        // Сравнение без регистра: на macOS/Windows разные имена могут быть одним файлом.
        while dir.join(&new_name).exists() || planned.contains(&new_name.to_lowercase()) {
            let stem = fname.strip_suffix(".wav").unwrap_or(&fname);
            new_name = format!("{stem}-{idx}.wav");
            idx += 1;
        }
        if new_name != fname {
            remap.push((format!("snippets/{fname}"), format!("snippets/{new_name}")));
        }
        planned.insert(new_name.to_lowercase());
        out.push((new_name, blob));
    }
    (out, remap)
}

pub(crate) fn remap_profile_snippets(profile: &mut Value, remap: &[(String, String)]) {
    if remap.is_empty() {
        return;
    }
    let Some(protos) = profile.get_mut("prototypes").and_then(Value::as_array_mut) else {
        return;
    };
    for proto in protos {
        let current = proto
            .get("snippet_relpath")
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(current) = current {
            if let Some((_, new)) = remap.iter().find(|(old, _)| old == &current) {
                proto["snippet_relpath"] = Value::String(new.clone());
            }
        }
    }
}

pub(super) fn remap_snippet_paths(vp: &mut Value, remap: &[(String, String)]) {
    if remap.is_empty() {
        return;
    }
    let Some(profiles) = vp.get_mut("profiles").and_then(Value::as_array_mut) else {
        return;
    };
    for profile in profiles {
        remap_profile_snippets(profile, remap);
    }
}

pub(super) fn referenced_snippets(profiles: &[Value]) -> HashSet<String> {
    profiles
        .iter()
        .filter_map(|profile| profile.get("prototypes").and_then(Value::as_array))
        .flatten()
        .filter_map(|proto| proto.get("snippet_relpath").and_then(Value::as_str))
        .map(str::to_string)
        .collect()
}
