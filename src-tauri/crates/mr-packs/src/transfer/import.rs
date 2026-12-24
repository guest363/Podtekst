use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::Path;

use serde_json::{json, Value};

use super::super::{
    now_epoch_secs, pack_info_of, packs_root_dir, slugify, write_json_atomic, PackInfo,
    PackManifest, PacksError, Result,
};
use super::merge::{
    normalize_voiceprints, plan_snippets, prepare_people, prepare_voiceprints,
    prepare_voiceprints_with_accepted, referenced_snippets, remap_snippet_paths,
};
use super::{staging_dir_path, TempGuard};

/// Потолки распаковки считаем по фактически прочитанным байтам: заголовок архива
/// может занижать размер, поэтому `read_to_end` без предела недопустим.
const MAX_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
/// Защита от архива из миллионов пустых записей.
const MAX_ENTRIES: usize = 4096;

#[derive(Clone, Copy)]
enum EntryKind {
    Json(&'static str),
    Snippet,
}

/// Разбор имени записи архива: только одиночный компонент пути.
/// `enclosed_name` отсекает `..` и абсолютные пути, а проверка исходной строки —
/// Windows-разделители и буквы дисков: на Linux они выглядят обычным компонентом
/// и после `Path::join` увели бы запись за пределы пакета.
fn classify_entry<R: Read>(f: &zip::read::ZipFile<'_, R>) -> Option<(EntryKind, String)> {
    let raw = f.name().ok()?;
    if raw.contains('\\') || raw.contains(':') || raw.contains('\0') {
        return None;
    }
    let enclosed = f.enclosed_name()?;
    let mut parts = enclosed.components();
    let first = parts.next()?.as_os_str().to_str()?.to_string();
    let second = parts.next();
    if parts.next().is_some() {
        return None;
    }
    match (first.as_str(), second) {
        ("manifest.json", None) => Some((EntryKind::Json("manifest.json"), first.clone())),
        ("people.json", None) => Some((EntryKind::Json("people.json"), first.clone())),
        ("voiceprints.json", None) => Some((EntryKind::Json("voiceprints.json"), first.clone())),
        ("snippets", Some(file)) => {
            let fname = file.as_os_str().to_str()?;
            if !fname.is_empty() && fname.ends_with(".wav") {
                Some((EntryKind::Snippet, fname.to_string()))
            } else {
                None
            }
        }
        _ => None,
    }
}

pub(super) fn read_entry_limited<R: Read>(
    f: &mut zip::read::ZipFile<'_, R>,
    consumed: &mut u64,
    max_entry: u64,
    max_total: u64,
) -> Result<Vec<u8>> {
    if f.size() > max_entry {
        return Err(PacksError::Zip(format!(
            "запись {} больше допустимых {max_entry} байт",
            f.name().as_deref().unwrap_or("<unnamed>")
        )));
    }
    let cap = max_entry.min(max_total.saturating_sub(*consumed));
    let mut buf = Vec::new();
    // +1 байт: видно, что запись не влезла, даже если размер в заголовке соврал.
    f.by_ref().take(cap + 1).read_to_end(&mut buf)?;
    if buf.len() as u64 > cap {
        return Err(PacksError::Zip(format!(
            "распаковка пакета превышает лимит {max_total} байт"
        )));
    }
    *consumed += buf.len() as u64;
    Ok(buf)
}

/// Первый проход по архиву: манифест/люди/отпечатки + сниппеты целиком в память;
/// повторного открытия архива не нужно.
pub(super) fn import_zip(
    app_data: &Path,
    source: &Path,
    merge_into_default: bool,
    embedding_space: &str,
) -> Result<PackInfo> {
    let file = fs::File::open(source)?;
    let mut archive = zip::ZipArchive::new(file).map_err(|e| PacksError::Zip(e.to_string()))?;
    if archive.len() > MAX_ENTRIES {
        return Err(PacksError::Zip(format!(
            "слишком много файлов в архиве: {} (максимум {MAX_ENTRIES})",
            archive.len()
        )));
    }
    let mut manifest_val: Option<Value> = None;
    let mut people_val: Option<Value> = None;
    let mut vp_val: Option<Value> = None;
    let mut snippet_blobs: Vec<(String, Vec<u8>)> = Vec::new();
    let mut snippet_names: HashSet<String> = HashSet::new();
    let mut consumed = 0u64;
    for i in 0..archive.len() {
        let mut f = archive
            .by_index(i)
            .map_err(|e| PacksError::Zip(e.to_string()))?;
        let Some((kind, fname)) = classify_entry(&f) else {
            continue;
        };
        let buf = read_entry_limited(&mut f, &mut consumed, MAX_ENTRY_BYTES, MAX_TOTAL_BYTES)?;
        match kind {
            EntryKind::Json(tag) => {
                let parsed = serde_json::from_slice::<Value>(&buf);
                // Битый people.json/voiceprints.json в архиве нельзя молча
                // считать пустым: импорт терял бы данные без предупреждения.
                if parsed.is_err() && !buf.iter().all(u8::is_ascii_whitespace) {
                    return Err(PacksError::Other(format!(
                        "{tag} в архиве повреждён — пакет не импортирован"
                    )));
                }
                let val = parsed.ok();
                match tag {
                    "manifest.json" => manifest_val = val,
                    "people.json" => people_val = val,
                    "voiceprints.json" => vp_val = val,
                    _ => {}
                }
            }
            EntryKind::Snippet => {
                // Одноимённые записи в архиве неразличимы по ссылке snippet_relpath:
                // одна из них молча потерялась бы, поэтому архив считаем повреждённым.
                // Регистр не различаем: на macOS/Windows это один и тот же файл.
                if !snippet_names.insert(fname.to_lowercase()) {
                    return Err(PacksError::Zip(format!(
                        "сниппет {fname} встречается в архиве несколько раз"
                    )));
                }
                snippet_blobs.push((fname, buf));
            }
        }
    }
    let people_val = match people_val {
        None | Some(Value::Null) => json!([]),
        Some(v) if v.is_array() => v,
        Some(_) => {
            return Err(PacksError::Other(
                "people.json в архиве повреждён — пакет не импортирован".to_string(),
            ))
        }
    };
    if manifest_val.as_ref().is_some_and(|m| !m.is_object()) {
        return Err(PacksError::Other(
            "manifest.json в архиве повреждён — пакет не импортирован".to_string(),
        ));
    }
    let vp_val = normalize_voiceprints(
        vp_val.unwrap_or_else(|| json!({"version": 3, "profiles": []})),
        embedding_space,
    )?;
    ensure_has_pack_data(manifest_val.as_ref(), &people_val, &vp_val)?;

    if merge_into_default {
        let target = packs_root_dir(app_data).join("default");
        let snippets_dir = target.join("snippets");
        fs::create_dir_all(&snippets_dir)?;
        let merged_people = prepare_people(&target, &people_val)?;
        let mut incoming_vp = vp_val.clone();
        let (blobs, remap) = plan_snippets(&snippets_dir, snippet_blobs);
        remap_snippet_paths(&mut incoming_vp, &remap);
        let (merged_vp, accepted) =
            prepare_voiceprints_with_accepted(&target, &incoming_vp, embedding_space)?;
        // Профиль, отброшенный слиянием по имени, не должен оставлять сниппет
        // или заполнять отсутствующий файл у существующего профиля.
        let referenced = referenced_snippets(&accepted);
        let mut written = Vec::new();
        for (name, blob) in blobs {
            if !referenced.contains(&format!("snippets/{name}")) {
                continue;
            }
            let guard = TempGuard::file(snippets_dir.join(name));
            fs::write(guard.path(), blob)?;
            // JSON пишется после сниппетов; при его ошибке TempGuard удалит файлы.
            written.push(guard);
        }
        write_json_atomic(&target.join("people.json"), &merged_people)?;
        write_json_atomic(&target.join("voiceprints.json"), &merged_vp)?;
        for guard in &mut written {
            guard.disarm();
        }
        return pack_info_of(app_data, "default");
    }

    let hint = pack_id_hint(manifest_val.as_ref(), source);
    let pid = unique_pid(app_data, &hint);
    let root = packs_root_dir(app_data);
    let target = root.join(&pid);
    let mut guard = TempGuard::dir(staging_dir_path(&root, &pid));
    let staging = guard.path().to_path_buf();
    fs::create_dir_all(staging.join("snippets"))?;
    let mut manifest_value = manifest_val.clone().unwrap_or_else(|| json!({}));
    let mut m: PackManifest = manifest_val
        .as_ref()
        .map(|v| serde_json::from_value(v.clone()))
        .transpose()?
        .unwrap_or(PackManifest {
            id: pid.clone(),
            name: pid.clone(),
            version: 2,
            enabled: true,
            description: String::new(),
            created_at: now_epoch_secs(),
        });
    m.id = pid.clone();
    if m.name.trim().is_empty() {
        m.name = pid.clone();
    }
    manifest_value["id"] = json!(m.id);
    manifest_value["name"] = json!(m.name);
    manifest_value["version"] = json!(m.version);
    manifest_value["enabled"] = json!(m.enabled);
    manifest_value["description"] = json!(m.description);
    manifest_value["created_at"] = json!(m.created_at);
    write_json_atomic(&staging.join("manifest.json"), &manifest_value)?;
    write_json_atomic(&staging.join("people.json"), &people_val)?;
    write_json_atomic(&staging.join("voiceprints.json"), &vp_val)?;
    for (fname, blob) in snippet_blobs {
        fs::write(staging.join("snippets").join(fname), blob)?;
    }
    fs::rename(&staging, &target)?;
    guard.disarm();
    pack_info_of(app_data, &pid)
}

pub(super) fn import_json(
    app_data: &Path,
    source: &Path,
    merge_into_default: bool,
    embedding_space: &str,
) -> Result<PackInfo> {
    // Тот же предел, что у zip-импорта: читать файл целиком без границы нельзя.
    let size = fs::metadata(source)?.len();
    if size > MAX_TOTAL_BYTES {
        return Err(PacksError::Other(format!(
            "файл пакета больше {} МБ",
            MAX_TOTAL_BYTES / (1024 * 1024)
        )));
    }
    let text = fs::read_to_string(source)?;
    let raw: Value = serde_json::from_str(&text)?;
    if raw
        .get("manifest")
        .is_some_and(|m| !m.is_object() && !m.is_null())
    {
        return Err(PacksError::Other("manifest.json повреждён".to_string()));
    }
    let people_val = match raw.get("people") {
        None | Some(Value::Null) => json!([]),
        Some(v) if v.is_array() => v.clone(),
        Some(_) => {
            return Err(PacksError::Other(
                "people.json в пакете повреждён".to_string(),
            ))
        }
    };
    let vp_val = normalize_voiceprints(
        match raw.get("voiceprints") {
            None | Some(Value::Null) => json!({"version": 3, "profiles": []}),
            Some(v) => v.clone(),
        },
        embedding_space,
    )?;
    ensure_has_pack_data(raw.get("manifest"), &people_val, &vp_val)?;
    if merge_into_default {
        let target = packs_root_dir(app_data).join("default");
        let merged_people = prepare_people(&target, &people_val)?;
        let merged_vp = prepare_voiceprints(&target, &vp_val, embedding_space)?;
        write_json_atomic(&target.join("people.json"), &merged_people)?;
        write_json_atomic(&target.join("voiceprints.json"), &merged_vp)?;
        return pack_info_of(app_data, "default");
    }
    let hint = pack_id_hint(raw.get("manifest"), source);
    let pid = unique_pid(app_data, &hint);
    let root = packs_root_dir(app_data);
    let target = root.join(&pid);
    let mut guard = TempGuard::dir(staging_dir_path(&root, &pid));
    let staging = guard.path().to_path_buf();
    fs::create_dir_all(staging.join("snippets"))?;
    let manifest_present = raw.get("manifest").is_some_and(|v| !v.is_null());
    let mut manifest_value = raw
        .get("manifest")
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or_else(|| json!({}));
    let mut m: PackManifest = serde_json::from_value(manifest_value.clone())?;
    if !manifest_present {
        m.description = "Импортированный голосовой пакет".to_string();
        m.created_at = now_epoch_secs();
    }
    m.id = pid.clone();
    if m.name.trim().is_empty() {
        m.name = pid.clone();
    }
    // Манифест пишется как есть: неизвестные поля переживают импорт, как в zip.
    manifest_value["id"] = json!(m.id);
    manifest_value["name"] = json!(m.name);
    manifest_value["version"] = json!(m.version);
    manifest_value["enabled"] = json!(m.enabled);
    manifest_value["description"] = json!(m.description);
    manifest_value["created_at"] = json!(m.created_at);
    write_json_atomic(&staging.join("manifest.json"), &manifest_value)?;
    write_json_atomic(&staging.join("people.json"), &people_val)?;
    write_json_atomic(&staging.join("voiceprints.json"), &vp_val)?;
    fs::rename(&staging, &target)?;
    guard.disarm();
    pack_info_of(app_data, &pid)
}

fn non_empty_str(val: Option<&Value>) -> Option<&str> {
    val.and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn pack_id_hint(manifest: Option<&Value>, source: &Path) -> String {
    manifest
        .and_then(|m| non_empty_str(m.get("id")).or_else(|| non_empty_str(m.get("name"))))
        .map(str::to_string)
        .or_else(|| {
            source
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                // Временные файлы HTTP-загрузки (`.import-*`) не должны становиться именем пакета.
                .filter(|s| !s.starts_with('.'))
        })
        .unwrap_or_else(|| "imported-pack".to_string())
}

/// Файл без манифеста, людей и отпечатков - не пакет (файл из распакованного
/// архива, чужой JSON): успех создал бы пустой пакет с именем временного файла.
fn ensure_has_pack_data(manifest: Option<&Value>, people: &Value, vp: &Value) -> Result<()> {
    let has_manifest = manifest.is_some_and(|m| {
        non_empty_str(m.get("id")).is_some() || non_empty_str(m.get("name")).is_some()
    });
    let has_data = has_manifest
        || people.as_array().is_some_and(|a| !a.is_empty())
        || vp["profiles"].as_array().is_some_and(|a| !a.is_empty());
    if has_data {
        return Ok(());
    }
    Err(PacksError::Other(
        "в файле нет данных голосового пакета - выберите файл .voicepack.zip целиком, без распаковки"
            .to_string(),
    ))
}

fn unique_pid(app_data: &Path, hint: &str) -> String {
    let mut pid = slugify(hint);
    if pid == "default" {
        pid = "imported-pack".to_string();
    }
    let root = packs_root_dir(app_data);
    let base = pid.clone();
    let mut idx = 2;
    while root.join(&pid).exists() {
        pid = format!("{base}-{idx}");
        idx += 1;
    }
    pid
}
