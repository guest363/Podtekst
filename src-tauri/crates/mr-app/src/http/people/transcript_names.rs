#[cfg(feature = "onnx")]
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::Path;

use serde_json::{json, Value};

use mr_packs as packs;

use super::lists::{people_json_files, same_name};
use super::lock_voiceprints;
use super::voiceprints::{parse_profiles, vp_v3_with_space};
use crate::config::inside_save_dir;
use crate::config::{app_data_dir, save_dir};
use crate::fsutil::{write_atomic, write_atomic_private};

/// Ограниченный набор пакетов: правка одного пакета не переименовывает
/// одноимённого участника в другом пакете.
pub(super) fn rename_voiceprint_names_scoped(
    old: &str,
    new: &str,
    scope: Option<&[String]>,
) -> bool {
    let mut files = Vec::new();
    match scope {
        Some(ids) => {
            if ids.iter().any(|id| id == "default") {
                files.push(app_data_dir().join("voiceprints.json"));
            }
            for id in ids {
                if packs::validate_pack_id(id).is_err() {
                    continue;
                }
                files.push(
                    packs::packs_root_dir(&app_data_dir())
                        .join(id)
                        .join("voiceprints.json"),
                );
            }
        }
        None => {
            files.push(app_data_dir().join("voiceprints.json"));
            for p in people_json_files() {
                if let Some(dir) = p.parent() {
                    files.push(dir.join("voiceprints.json"));
                }
            }
        }
    }
    files.sort();
    files.dedup();
    let mut found = false;
    for file in files {
        let _guard = lock_voiceprints();
        if let Ok(text) = std::fs::read_to_string(&file) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) {
                let mut profiles = parse_profiles(&v);
                // Коллизия с уже существующим профилем в том же файле породила бы дубль.
                let target_exists = !same_name(old, new)
                    && profiles.iter().any(|p| {
                        p.get("name")
                            .and_then(|x| x.as_str())
                            .is_some_and(|n| same_name(n, new))
                    });
                if target_exists {
                    continue;
                }
                let mut changed = false;
                for p in &mut profiles {
                    if p.get("name")
                        .and_then(|x| x.as_str())
                        .map(|n| same_name(n, old))
                        .unwrap_or(false)
                    {
                        p["name"] = json!(new);
                        changed = true;
                        found = true;
                    }
                }
                if changed {
                    let space = v.get("embedding_space").and_then(|x| x.as_str());
                    let _ = write_atomic_private(
                        &file,
                        serde_json::to_string_pretty(&vp_v3_with_space(profiles, space))
                            .unwrap_or_default()
                            .as_bytes(),
                    );
                }
            }
        }
    }
    found
}

/// Удалённый голос больше не должен показываться как «узнанный» в открытом
/// transcript.json: снимаем matched-флаг, имя кластера оставляем для контекста.
pub(super) fn clear_matched_in_transcript(audio: &Path, name: &str) {
    if !inside_save_dir(audio) {
        return;
    }
    let _write = crate::fsutil::TRANSCRIPT_WRITE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if crate::http::transcribing_path(&audio.to_string_lossy()) {
        return;
    }
    let stem = audio
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let parent = audio
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(save_dir);
    let json_p = parent.join(format!("{stem}.transcript.json"));
    let Ok(t) = std::fs::read_to_string(&json_p) else {
        return;
    };
    let Ok(mut data) = serde_json::from_str::<serde_json::Value>(&t) else {
        return;
    };
    let mut changed = false;
    if let Some(arr) = data
        .get_mut("meta")
        .and_then(|m| m.get_mut("speakers_info"))
        .and_then(|a| a.as_array_mut())
    {
        for spk in arr.iter_mut() {
            let hit = spk
                .get("matched_name")
                .and_then(|x| x.as_str())
                .map(|n| same_name(n, name))
                .unwrap_or(false)
                || spk
                    .get("name")
                    .and_then(|x| x.as_str())
                    .map(|n| same_name(n, name))
                    .unwrap_or(false);
            if hit && spk.get("matched").and_then(|x| x.as_bool()) == Some(true) {
                spk["matched"] = json!(false);
                spk["matched_name"] = serde_json::Value::Null;
                changed = true;
            }
        }
    }
    if changed {
        let _ = write_atomic(
            &json_p,
            serde_json::to_string_pretty(&data)
                .unwrap_or_default()
                .as_bytes(),
        );
    }
}

fn non_empty_str<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn speaker_card_key(info: &Value) -> Option<String> {
    non_empty_str(info, "matched_name")
        .or_else(|| non_empty_str(info, "name"))
        .map(str::to_lowercase)
}

#[cfg(feature = "onnx")]
fn card_samples(info: &Value) -> Vec<Value> {
    if let Some(arr) = info.get("samples").and_then(Value::as_array) {
        if !arr.is_empty() {
            return arr.clone();
        }
    }
    if let Some(sample) = info.get("sample").filter(|v| !v.is_null()) {
        return vec![sample.clone()];
    }
    Vec::new()
}

#[cfg(feature = "onnx")]
fn push_alias(aliases: &mut Vec<String>, candidate: Option<&str>) {
    let Some(name) = candidate.map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    if !aliases.iter().any(|existing| same_name(existing, name)) {
        aliases.push(name.to_string());
    }
}

#[cfg(feature = "onnx")]
fn merge_speaker_card(dst: &mut Value, src: &Value) {
    let mut merged_samples = card_samples(dst);
    let mut seen_texts: HashSet<String> = merged_samples
        .iter()
        .filter_map(|s| non_empty_str(s, "text").map(str::to_lowercase))
        .collect();
    for sample in card_samples(src) {
        let text = non_empty_str(&sample, "text").map(str::to_lowercase);
        if text.as_ref().is_some_and(|t| seen_texts.contains(t)) {
            continue;
        }
        if let Some(t) = text {
            seen_texts.insert(t);
        }
        merged_samples.push(sample);
    }
    if !merged_samples.is_empty() {
        if dst.get("sample").is_none_or(Value::is_null) {
            dst["sample"] = merged_samples[0].clone();
        }
        dst["samples"] = json!(merged_samples);
    }

    if src.get("matched").and_then(Value::as_bool) == Some(true) {
        dst["matched"] = json!(true);
        for key in ["matched_name", "matched_pack_id", "matched_pack_name"] {
            if non_empty_str(dst, key).is_none() {
                if let Some(val) = non_empty_str(src, key) {
                    dst[key] = json!(val);
                }
            }
        }
        let dst_sim = dst.get("similarity").and_then(Value::as_f64).unwrap_or(0.0);
        let src_sim = src.get("similarity").and_then(Value::as_f64).unwrap_or(0.0);
        if src_sim > dst_sim {
            dst["similarity"] = json!(src_sim);
        }
    }

    if dst
        .get("embedding")
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty)
    {
        if let Some(emb) = src
            .get("embedding")
            .filter(|v| v.as_array().is_some_and(|arr| !arr.is_empty()))
        {
            dst["embedding"] = emb.clone();
        }
    }
    if dst
        .get("candidates")
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty)
    {
        if let Some(candidates) = src
            .get("candidates")
            .filter(|v| v.as_array().is_some_and(|arr| !arr.is_empty()))
        {
            dst["candidates"] = candidates.clone();
        }
    }

    if dst.get("channel") != src.get("channel") {
        dst["channel"] = Value::Null;
    }
}

#[cfg(feature = "onnx")]
pub(crate) fn consolidate_speakers_info(speakers_info: &mut Vec<Value>, utterances: &[Value]) {
    let mut order: Vec<String> = Vec::new();
    let mut grouped: HashMap<String, (Value, Vec<String>)> = HashMap::new();

    for info in speakers_info.drain(..) {
        if !info.is_object() {
            continue;
        }
        let key = speaker_card_key(&info).unwrap_or_else(|| "спикер".to_string());
        let name = non_empty_str(&info, "name").map(str::to_string);
        let matched_name = non_empty_str(&info, "matched_name").map(str::to_string);
        if let Some((dst, aliases)) = grouped.get_mut(&key) {
            merge_speaker_card(dst, &info);
            push_alias(aliases, name.as_deref());
            push_alias(aliases, matched_name.as_deref());
        } else {
            let mut aliases = Vec::new();
            push_alias(&mut aliases, name.as_deref());
            push_alias(&mut aliases, matched_name.as_deref());
            order.push(key.clone());
            grouped.insert(key, (info, aliases));
        }
    }

    for key in order {
        let Some((mut info, aliases)) = grouped.remove(&key) else {
            continue;
        };
        if utterances.is_empty() {
            speakers_info.push(info);
            continue;
        }
        let matching: Vec<&Value> = utterances
            .iter()
            .filter(|u| {
                u.get("speaker")
                    .and_then(Value::as_str)
                    .is_some_and(|spk| aliases.iter().any(|alias| same_name(spk, alias)))
            })
            .collect();
        if matching.is_empty() {
            continue;
        }
        let speech: f64 = matching
            .iter()
            .map(|u| {
                let start = u.get("start").and_then(Value::as_f64).unwrap_or(0.0);
                let end = u.get("end").and_then(Value::as_f64).unwrap_or(start);
                (end - start).max(0.0)
            })
            .sum();
        info["utterances_count"] = json!(matching.len());
        info["total_speech_sec"] = json!((speech * 10.0).round() / 10.0);

        if card_samples(&info).is_empty() {
            let samples: Vec<Value> = matching
                .iter()
                .take(3)
                .map(|u| {
                    let start = u.get("start").and_then(Value::as_f64).unwrap_or(0.0);
                    let end = u.get("end").and_then(Value::as_f64).unwrap_or(start);
                    let dur = (end - start).max(0.0);
                    let text = u.get("text").and_then(Value::as_str).unwrap_or("");
                    let ch = u.get("channel").and_then(Value::as_i64);
                    json!({
                        "start": start,
                        "end": end,
                        "dur": dur,
                        "text": text,
                        "full_text": text,
                        "channel": ch,
                    })
                })
                .collect();
            if !samples.is_empty() {
                if info.get("sample").is_none_or(Value::is_null) {
                    info["sample"] = samples[0].clone();
                }
                info["samples"] = json!(samples);
            }
        }
        speakers_info.push(info);
    }
}

pub(crate) fn count_unique_speakers(data: &Value) -> usize {
    let has_utterances = data
        .get("utterances")
        .and_then(Value::as_array)
        .is_some_and(|u| !u.is_empty());
    if let Some(arr) = data
        .get("meta")
        .and_then(|m| m.get("speakers_info"))
        .and_then(Value::as_array)
    {
        let keys: HashSet<String> = arr
            .iter()
            .filter(|info| {
                !has_utterances || info.get("utterances_count").and_then(Value::as_u64) != Some(0)
            })
            .filter_map(speaker_card_key)
            .collect();
        if !keys.is_empty() {
            return keys.len();
        }
    }
    if let Some(arr) = data
        .get("meta")
        .and_then(|m| m.get("speakers"))
        .and_then(Value::as_array)
    {
        let keys: HashSet<String> = arr
            .iter()
            .filter_map(Value::as_str)
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        if !keys.is_empty() {
            return keys.len();
        }
    }
    data.get("utterances")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|u| u.get("speaker").and_then(Value::as_str))
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty())
                .collect::<HashSet<String>>()
                .len()
        })
        .unwrap_or(0)
}

#[cfg(feature = "onnx")]
pub(super) fn rename_speaker_in_files(
    audio: &Path,
    new_name: &str,
    old_name: Option<&str>,
) -> Option<serde_json::Value> {
    let stem = audio
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let parent = audio
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(save_dir);
    let json_p = parent.join(format!("{stem}.transcript.json"));
    let md_p = parent.join(format!("{stem}.md"));
    let txt_p = parent.join(format!("{stem}.txt"));
    // Без исходного имени не знаем, кого переименовывать: молча не трогаем файлы.
    let old = old_name?;
    let _write = crate::fsutil::TRANSCRIPT_WRITE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if crate::http::transcribing_path(&audio.to_string_lossy()) {
        return None;
    }
    let source = std::fs::read_to_string(&json_p).ok()?;
    let mut data: serde_json::Value = serde_json::from_str(&source).ok()?;

    // У одной персоны бывает две карточки: профиль и прежний анонимный кластер.
    // Собираем все её имена, иначе переименуется только часть реплик.
    let mut aliases: Vec<String> = Vec::new();
    if let Some(arr) = data
        .get("meta")
        .and_then(|m| m.get("speakers_info"))
        .and_then(|v| v.as_array())
    {
        for spk in arr {
            let cur = spk.get("name").and_then(|x| x.as_str()).unwrap_or("");
            let matched = spk
                .get("matched_name")
                .and_then(|x| x.as_str())
                .unwrap_or("");
            if same_name(cur, old) || same_name(matched, old) {
                for value in [cur, matched] {
                    if !value.is_empty() && !aliases.iter().any(|a| a == value) {
                        aliases.push(value.to_string());
                    }
                }
            }
        }
    }
    if !aliases.iter().any(|a| same_name(a, old)) {
        aliases.push(old.to_string());
    }
    if let Some(arr) = data
        .get_mut("meta")
        .and_then(|m| m.get_mut("speakers_info"))
        .and_then(|v| v.as_array_mut())
    {
        for spk in arr.iter_mut() {
            let cur = spk.get("name").and_then(|x| x.as_str()).unwrap_or("");
            let matched = spk
                .get("matched_name")
                .and_then(|x| x.as_str())
                .unwrap_or("");
            if aliases
                .iter()
                .any(|a| same_name(cur, a) || same_name(matched, a))
            {
                spk["name"] = json!(new_name);
                spk["matched"] = json!(true);
                spk["matched_name"] = json!(new_name);
            }
        }
    }
    if let Some(list) = data
        .get_mut("meta")
        .and_then(|m| m.get_mut("speakers"))
        .and_then(|v| v.as_array_mut())
    {
        for s in list.iter_mut() {
            if s.as_str()
                .is_some_and(|name| aliases.iter().any(|a| same_name(name, a)))
            {
                *s = json!(new_name);
            }
        }
        let mut deduped: Vec<serde_json::Value> = Vec::new();
        for s in list.drain(..) {
            let dup = s.as_str().is_some_and(|name| {
                deduped
                    .iter()
                    .any(|prev| prev.as_str().is_some_and(|p| same_name(p, name)))
            });
            if !dup {
                deduped.push(s);
            }
        }
        *list = deduped;
    }
    if let Some(arr) = data.get_mut("utterances").and_then(|v| v.as_array_mut()) {
        for u in arr.iter_mut() {
            let hit = u
                .get("speaker")
                .and_then(|x| x.as_str())
                .is_some_and(|name| aliases.iter().any(|a| same_name(name, a)));
            if hit {
                u["speaker"] = json!(new_name);
            }
        }
    }
    let utterances_snapshot = data
        .get("utterances")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if let Some(arr) = data
        .get_mut("meta")
        .and_then(|m| m.get_mut("speakers_info"))
        .and_then(Value::as_array_mut)
    {
        consolidate_speakers_info(arr, &utterances_snapshot);
    }
    let _ = write_atomic(
        &json_p,
        serde_json::to_string_pretty(&data)
            .unwrap_or_default()
            .as_bytes(),
    );

    let utterances: Vec<crate::transcribe::Utterance> =
        serde_json::from_value(data["utterances"].clone()).ok()?;
    let markdown = crate::transcribe::report::build_markdown(&data["meta"], &utterances);
    let text = crate::transcribe::report::build_text(&utterances);
    for (path, contents) in [(&md_p, markdown.clone()), (&txt_p, text)] {
        let _ = write_atomic(path, contents.as_bytes());
    }
    let rev = serde_json::from_value::<Vec<mr_summarize::Utterance>>(data["utterances"].clone())
        .ok()
        .map(|items| mr_summarize::artifact::source_rev(&items));
    crate::summary::rename_speaker_in_summary(&parent, &stem, &aliases, new_name, rev.as_deref());
    Some(json!({
        "utterances": data["utterances"],
        "speakers_info": data["meta"]["speakers_info"],
        "markdown": markdown,
        "rev": rev,
    }))
}

// Без onnx нет конвейера отчётов: .md и .txt после переименования не пересобрать.
#[cfg(not(feature = "onnx"))]
pub(super) fn rename_speaker_in_files(
    _audio: &Path,
    _new_name: &str,
    _old_name: Option<&str>,
) -> Option<serde_json::Value> {
    None
}
