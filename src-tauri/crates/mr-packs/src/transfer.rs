use std::collections::HashSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::{
    ensure_default_pack, now_epoch_secs, pack_info_of, packs_root_dir, slugify, validate_pack_id,
    write_json_atomic, PackManifest, PacksError, Result,
};

/// Потолки распаковки считаем по фактически прочитанным байтам: заголовок архива
/// может занижать размер, поэтому `read_to_end` без предела недопустим.
const MAX_ENTRY_BYTES: u64 = 64 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 256 * 1024 * 1024;
/// Защита от архива из миллионов пустых записей.
const MAX_ENTRIES: usize = 4096;

enum CleanupKind {
    Dir,
    File,
}

pub(crate) struct TempGuard {
    path: PathBuf,
    kind: CleanupKind,
    armed: bool,
}

impl TempGuard {
    pub(crate) fn dir(path: PathBuf) -> Self {
        Self {
            path,
            kind: CleanupKind::Dir,
            armed: true,
        }
    }

    pub(crate) fn file(path: PathBuf) -> Self {
        Self {
            path,
            kind: CleanupKind::File,
            armed: true,
        }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if self.armed {
            match self.kind {
                CleanupKind::Dir => {
                    let _ = fs::remove_dir_all(&self.path);
                }
                CleanupKind::File => {
                    let _ = fs::remove_file(&self.path);
                }
            }
        }
    }
}

pub(crate) fn staging_dir_path(root: &Path, pid: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    root.join(format!(
        ".staging-{pid}-{}-{nanos}-{seq}",
        std::process::id()
    ))
}

/// Битый JSON — ошибка, а не пустое значение: иначе экспорт молча потеряет данные.
fn read_json_or_empty(path: &Path, empty: Value) -> Result<Value> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(serde_json::from_str(&text)?),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(empty),
        Err(e) => Err(e.into()),
    }
}

pub fn export_pack(
    app_data: &Path,
    pack_id: &str,
    out_path: &Path,
    include_snippets: bool,
) -> Result<PathBuf> {
    let pack_id = validate_pack_id(pack_id)?;
    let dir = packs_root_dir(app_data).join(pack_id);
    if !dir.is_dir() {
        return Err(PacksError::NotFound(pack_id.to_string()));
    }
    if let Some(parent) = out_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let is_json = out_path.extension().is_some_and(|e| e == "json");
    if is_json {
        // Манифест — как есть: неизвестные поля переживают экспорт/импорт, как в zip.
        let manifest: Value = serde_json::from_slice(&fs::read(dir.join("manifest.json"))?)?;
        let people = read_json_or_empty(&dir.join("people.json"), json!([]))?;
        let voiceprints = read_json_or_empty(
            &dir.join("voiceprints.json"),
            super::voiceprints_v3(vec![], ""),
        )?;
        let bundle = json!({
            "format": "meeting-recorder-voicepack-v2",
            "manifest": manifest,
            "people": people,
            "voiceprints": voiceprints,
        });
        write_json_atomic(out_path, &bundle)?;
        return Ok(out_path.to_path_buf());
    }
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let parent = out_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = out_path.file_name().unwrap_or_default().to_string_lossy();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = parent.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    let mut guard = TempGuard::file(tmp);
    let file = fs::File::create(guard.path())?;
    let mut zipw = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated);
    for fname in ["manifest.json", "people.json", "voiceprints.json"] {
        let src = dir.join(fname);
        if src.is_file() {
            let bytes = fs::read(&src)?;
            serde_json::from_slice::<Value>(&bytes)?;
            zipw.start_file(fname, opts)
                .map_err(|e| PacksError::Zip(e.to_string()))?;
            std::io::Write::write_all(&mut zipw, &bytes)?;
        }
    }
    if include_snippets {
        let snip = dir.join("snippets");
        if snip.is_dir() {
            for entry in fs::read_dir(&snip)?.filter_map(|e| e.ok()) {
                let p = entry.path();
                if p.extension().is_some_and(|e| e == "wav") {
                    let name = format!("snippets/{}", p.file_name().unwrap().to_string_lossy());
                    zipw.start_file(name, opts)
                        .map_err(|e| PacksError::Zip(e.to_string()))?;
                    std::io::Write::write_all(&mut zipw, &fs::read(&p)?)?;
                }
            }
        }
    }
    let file = zipw.finish().map_err(|e| PacksError::Zip(e.to_string()))?;
    // sync_all до rename: после переименования архив обязан уже быть на диске.
    file.sync_all()?;
    drop(file);
    fs::rename(guard.path(), out_path)?;
    guard.disarm();
    Ok(out_path.to_path_buf())
}

pub fn import_pack(
    app_data: &Path,
    source: &Path,
    merge_into_default: bool,
) -> Result<super::PackInfo> {
    import_pack_with_space(app_data, source, merge_into_default, "")
}

/// `embedding_space` — запасное пространство для отпечатков без своего; чужое
/// (импортированное) сохраняем, иначе теряется привязка векторов.
pub fn import_pack_with_space(
    app_data: &Path,
    source: &Path,
    merge_into_default: bool,
    embedding_space: &str,
) -> Result<super::PackInfo> {
    if !source.exists() {
        return Err(PacksError::NotFound(source.to_string_lossy().to_string()));
    }
    ensure_default_pack(app_data)?;
    let is_json = source.extension().is_some_and(|e| e == "json") || looks_like_json(source);

    if !is_json {
        return import_zip(app_data, source, merge_into_default, embedding_space);
    }
    import_json(app_data, source, merge_into_default, embedding_space)
}

/// JSON-сниффинг по первому байту: весь файл ради этого не читаем.
fn looks_like_json(path: &Path) -> bool {
    fs::File::open(path)
        .and_then(|mut f| {
            let mut b = [0u8; 1];
            f.read_exact(&mut b)?;
            Ok(b[0] == b'{')
        })
        .unwrap_or(false)
}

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

fn read_entry_limited<R: Read>(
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
fn import_zip(
    app_data: &Path,
    source: &Path,
    merge_into_default: bool,
    embedding_space: &str,
) -> Result<super::PackInfo> {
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

fn import_json(
    app_data: &Path,
    source: &Path,
    merge_into_default: bool,
    embedding_space: &str,
) -> Result<super::PackInfo> {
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

/// Слияние людей: битый существующий файл — ошибка (иначе потеряем всех участников).
fn prepare_people(target_dir: &Path, new_people: &Value) -> Result<Vec<Value>> {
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
fn normalize_voiceprints(vp: Value, embedding_space: &str) -> Result<Value> {
    let (profiles, space) = super::voiceprint_parts(&vp)?;
    let space = if space.is_empty() {
        embedding_space.to_string()
    } else {
        space
    };
    Ok(super::voiceprints_v3(profiles, &space))
}

fn profile_key(profile: &Value) -> Option<String> {
    let name = profile.get("name")?.as_str()?.trim().to_lowercase();
    (!name.is_empty()).then_some(name)
}

/// Существующий профиль важнее импортированного: импорт не должен затирать
/// накопленную биометрию. Пространства не смешиваем: несовпадение — ошибка.
fn prepare_voiceprints_with_accepted(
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
    let (mut profiles, existing_space) = super::voiceprint_parts(&existing)?;
    let (incoming, incoming_space) = super::voiceprint_parts(new_vp)?;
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
    Ok((super::voiceprints_v3(profiles, &space), accepted))
}

fn prepare_voiceprints(target_dir: &Path, new_vp: &Value, embedding_space: &str) -> Result<Value> {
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

fn remap_snippet_paths(vp: &mut Value, remap: &[(String, String)]) {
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

fn referenced_snippets(profiles: &[Value]) -> HashSet<String> {
    profiles
        .iter()
        .filter_map(|profile| profile.get("prototypes").and_then(Value::as_array))
        .flatten()
        .filter_map(|proto| proto.get("snippet_relpath").and_then(Value::as_str))
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::tmp_app;

    fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let file = std::fs::File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        for (name, data) in entries {
            writer.start_file(*name, options).unwrap();
            std::io::Write::write_all(&mut writer, data).unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn merge_voiceprints_rejects_mismatched_spaces() {
        let (_g, app) = tmp_app("vp-space-mismatch");
        let target = crate::packs_root_dir(&app).join("default");
        std::fs::create_dir_all(&target).unwrap();
        let existing = r#"{"version": 3, "embedding_space": "space-a", "profiles": []}"#;
        std::fs::write(target.join("voiceprints.json"), existing).unwrap();
        let new_vp = json!({
            "version": 3,
            "embedding_space": "space-b",
            "profiles": [{"name": "Голос"}],
        });
        assert!(prepare_voiceprints(&target, &new_vp, "space-b").is_err());
        assert_eq!(
            std::fs::read_to_string(target.join("voiceprints.json")).unwrap(),
            existing
        );
    }

    #[test]
    fn import_json_preserves_manifest_metadata() {
        let (_g, app) = tmp_app("json-meta");
        let pack = crate::create_pack(&app, "Пакет", "Описание пакета").unwrap();
        crate::set_pack_enabled(&app, &pack.id, false).unwrap();
        let out = app.join("pack.voicepack.json");
        export_pack(&app, &pack.id, &out, false).unwrap();
        let imported = import_pack(&app, &out, false).unwrap();
        assert_eq!(imported.description, "Описание пакета");
        assert_eq!(imported.version, 2);
        assert!(!imported.enabled);
    }

    #[test]
    fn export_import_roundtrip() {
        let (_g, app) = tmp_app("roundtrip");
        let pack = crate::create_pack(&app, "Тестовая команда", "roundtrip").unwrap();
        assert!(!pack.id.is_empty());
        crate::ensure_default_pack(&app).unwrap();
        std::fs::write(
            app.join("packs").join("default").join("people.json"),
            r#"[{"name": "Тестовый Голос", "role": "Роль"}]"#,
        )
        .unwrap();
        std::fs::write(
            app.join("packs").join("default").join("voiceprints.json"),
            r#"{"version": 3, "embedding_space": "test-space-192d", "profiles": [{"name": "Тестовый Голос"}]}"#,
        )
        .unwrap();
        let out = app.join("export.voicepack.zip");
        export_pack(&app, "default", &out, false).unwrap();
        assert!(out.exists());
        let imported = import_pack(&app, &out, false).unwrap();
        assert_ne!(imported.id, "default");
        assert_eq!((imported.people_count, imported.voiceprints_count), (1, 1));
        assert_eq!(
            imported.description,
            "Локальная база участников и голосовых отпечатков"
        );
    }

    #[test]
    fn import_rejects_file_without_pack_data() {
        let (_g, app) = tmp_app("import-no-data");
        let src = app.join("src");
        fs::create_dir_all(&src).unwrap();
        write_zip(
            &src.join("wrapped.voicepack.zip"),
            &[
                ("default.voicepack.zip", &b"PK\x05\x06"[..]),
                ("readme.txt", &b"not a pack"[..]),
            ],
        );
        write_zip(
            &src.join("empty-manifest.voicepack.zip"),
            &[("manifest.json", &b"{}"[..])],
        );
        for (name, text) in [
            ("foreign.json", r#"{"manifest": {}}"#),
            ("people.json", r#"[{"name": "Спикер 1"}]"#),
            (
                "voiceprints.json",
                r#"{"version": 3, "profiles": [{"name": "Спикер 1"}]}"#,
            ),
            (
                "manifest.json",
                r#"{"id": "default", "name": "Профиль", "version": 2, "enabled": true}"#,
            ),
        ] {
            fs::write(src.join(name), text).unwrap();
        }
        let mut files: Vec<PathBuf> = fs::read_dir(&src)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        files.sort();
        assert_eq!(files.len(), 6);
        for path in files {
            for merge in [false, true] {
                let error = import_pack(&app, &path, merge).unwrap_err();
                assert!(
                    error.to_string().contains("нет данных"),
                    "{path:?}: {error}"
                );
            }
        }

        let packs = crate::list_packs(&app).unwrap();
        assert_eq!(packs.len(), 1);
        assert_eq!(packs[0].id, "default");
        assert_eq!(packs[0].people_count, 0);

        let entries: Vec<String> = fs::read_dir(packs_root_dir(&app))
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(entries, vec!["default".to_string()]);
    }

    #[test]
    fn merge_people_keeps_existing_on_bad_import() {
        let (_g, app) = tmp_app("merge");
        let target = crate::packs_root_dir(&app).join("default");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("people.json"), r#"[{"name": "Анна"}]"#).unwrap();
        let new = json!([{"name": "Борис"}]);
        let merged = prepare_people(&target, &new).unwrap();
        write_json_atomic(&target.join("people.json"), &merged).unwrap();
        let text = std::fs::read_to_string(target.join("people.json")).unwrap();
        assert!(text.contains("Анна") && text.contains("Борис"));
    }

    #[test]
    fn merge_voiceprints_survives_non_object_existing() {
        let (_g, app) = tmp_app("vp");
        let target = crate::packs_root_dir(&app).join("default");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("voiceprints.json"), r#"[1,2]"#).unwrap();
        let new_vp = json!({"version": 2, "profiles": [{"name": "Голос"}]});
        let merged = prepare_voiceprints(&target, &new_vp, "space-a").unwrap();
        write_json_atomic(&target.join("voiceprints.json"), &merged).unwrap();
        let v: Value = serde_json::from_str(
            &std::fs::read_to_string(target.join("voiceprints.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(v["version"], 3);
        assert_eq!(v["embedding_space"], "space-a");
        assert_eq!(v["profiles"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn merge_voiceprints_keeps_existing_profile_on_collision() {
        let (_g, app) = tmp_app("vp-merge");
        let target = crate::packs_root_dir(&app).join("default");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(
            target.join("voiceprints.json"),
            r#"{"version": 3, "embedding_space": "s", "profiles": [{"name": "Профиль A", "embedding": [1.0]}]}"#,
        )
        .unwrap();
        let new_vp = json!({
            "version": 3,
            "embedding_space": "s",
            "profiles": [
                {"name": "профиль a", "embedding": [2.0]},
                {"name": "Профиль B", "embedding": [3.0]},
            ],
        });
        let merged = prepare_voiceprints(&target, &new_vp, "s").unwrap();
        write_json_atomic(&target.join("voiceprints.json"), &merged).unwrap();
        let v: Value = serde_json::from_str(
            &std::fs::read_to_string(target.join("voiceprints.json")).unwrap(),
        )
        .unwrap();
        let profiles = v["profiles"].as_array().unwrap();
        assert_eq!(profiles.len(), 2);
        let kept = profiles.iter().find(|p| p["name"] == "Профиль A").unwrap();
        assert_eq!(kept["embedding"][0].as_f64(), Some(1.0));
    }

    #[test]
    fn merge_voiceprints_errors_on_corrupted_existing() {
        let (_g, app) = tmp_app("corrupt-vp");
        let target = crate::packs_root_dir(&app).join("default");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("voiceprints.json"), "не json").unwrap();
        assert!(prepare_voiceprints(&target, &json!({}), "s").is_err());
        assert_eq!(
            std::fs::read_to_string(target.join("voiceprints.json")).unwrap(),
            "не json"
        );
    }

    #[test]
    fn merge_writes_snippets_only_for_surviving_profiles() {
        let (_g, app) = tmp_app("merge-snippets");
        crate::ensure_default_pack(&app).unwrap();
        let target = crate::packs_root_dir(&app).join("default");
        fs::create_dir_all(target.join("snippets")).unwrap();
        fs::write(
            target.join("voiceprints.json"),
            r#"{"version": 3, "embedding_space": "s", "profiles": [{"name": "Анна"}]}"#,
        )
        .unwrap();
        let src = app.join("in.voicepack.zip");
        write_zip(
            &src,
            &[
                (
                    "voiceprints.json",
                    r#"{"version": 3, "embedding_space": "s", "profiles": [
                        {"name": "Анна", "prototypes": [{"snippet_relpath": "snippets/anna.wav"}]},
                        {"name": "Борис", "prototypes": [{"snippet_relpath": "snippets/boris.wav"}]}
                    ]}"#
                    .as_bytes(),
                ),
                ("snippets/anna.wav", b"anna"),
                ("snippets/boris.wav", b"boris"),
            ],
        );
        import_pack(&app, &src, true).unwrap();
        assert!(!target.join("snippets/anna.wav").exists());
        assert!(target.join("snippets/boris.wav").is_file());
        let vp: Value =
            serde_json::from_str(&fs::read_to_string(target.join("voiceprints.json")).unwrap())
                .unwrap();
        assert_eq!(vp["profiles"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn duplicate_snippet_names_in_archive_are_rejected() {
        let (_g, app) = tmp_app("dup-snippets");
        let src = app.join("dup.voicepack.zip");
        write_zip(
            &src,
            &[
                ("people.json", r#"[{"name": "Спикер 1"}]"#.as_bytes()),
                ("snippets/a.wav", b"one"),
                ("snippets/./a.wav", b"two"),
            ],
        );
        let error = import_pack(&app, &src, false).unwrap_err();
        assert!(error.to_string().contains("несколько раз"), "{error}");
        assert_eq!(crate::list_packs(&app).unwrap().len(), 1);
    }

    #[test]
    fn export_errors_on_corrupted_people_json() {
        let (_g, app) = tmp_app("export-corrupt");
        crate::ensure_default_pack(&app).unwrap();
        let dir = crate::packs_root_dir(&app).join("default");
        std::fs::write(dir.join("people.json"), "не json").unwrap();
        let out = app.join("bad.voicepack.json");
        assert!(export_pack(&app, "default", &out, false).is_err());
    }

    #[test]
    fn corrupted_people_json_in_archive_blocks_import() {
        let (_g, app) = tmp_app("import-corrupt-people");
        let src = app.join("bad.voicepack.zip");
        write_zip(&src, &[("people.json", b"{ broken")]);
        let error = import_pack(&app, &src, false).unwrap_err();
        assert!(error.to_string().contains("повреждён"), "{error}");
    }

    #[test]
    fn zip_slip_entries_never_escape_target() {
        let (_g, app) = tmp_app("zip-slip");
        let src = app.join("evil.voicepack.zip");
        write_zip(
            &src,
            &[
                // Данные пакета - иначе импорт отвергается до записи сниппетов.
                ("people.json", r#"[{"name": "Спикер 1"}]"#.as_bytes()),
                ("snippets/../../escaped.wav", &b"RIFF"[..]),
                ("snippets/C:\\Users\\Public\\escaped.wav", &b"RIFF"[..]),
                ("../escaped.wav", &b"RIFF"[..]),
            ],
        );
        let imported = import_pack(&app, &src, false).unwrap();
        for path in [
            app.join("escaped.wav"),
            app.join("packs").join("escaped.wav"),
            app.parent().unwrap().join("escaped.wav"),
        ] {
            assert!(!path.exists(), "архив записал {path:?}");
        }
        let snippets = crate::packs_root_dir(&app)
            .join(&imported.id)
            .join("snippets");
        assert_eq!(std::fs::read_dir(snippets).unwrap().count(), 0);
    }

    #[test]
    fn oversized_zip_entry_is_rejected() {
        let (_g, app) = tmp_app("zip-bomb");
        let src = app.join("bomb.zip");
        let zeros = [0u8; 32];
        write_zip(&src, &[("snippets/a.wav", &zeros[..])]);

        let mut archive = zip::ZipArchive::new(std::fs::File::open(&src).unwrap()).unwrap();
        let mut entry = archive.by_index(0).unwrap();
        let mut consumed = 0;
        assert!(read_entry_limited(&mut entry, &mut consumed, 16, 1024).is_err());

        let mut archive = zip::ZipArchive::new(std::fs::File::open(&src).unwrap()).unwrap();
        let mut entry = archive.by_index(0).unwrap();
        let mut consumed = 0;
        assert!(read_entry_limited(&mut entry, &mut consumed, 1024, 24).is_err());
    }

    #[test]
    fn import_preserves_incoming_embedding_space() {
        let (_g, app) = tmp_app("import-space");
        let src = app.join("pack.json");
        std::fs::write(
            &src,
            r#"{"manifest":{"id":"x"},"people":[],"voiceprints":{"version":2,"embedding_space":"space-a","profiles":[{"name":"A"}]}}"#,
        )
        .unwrap();
        let pack = import_pack(&app, &src, false).unwrap();
        let v: Value = serde_json::from_str(
            &std::fs::read_to_string(
                crate::packs_root_dir(&app)
                    .join(&pack.id)
                    .join("voiceprints.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(v["version"], 3);
        assert_eq!(v["embedding_space"], "space-a");
        assert_eq!(v["profiles"].as_array().unwrap().len(), 1);

        let src2 = app.join(".import-123-tmp.json");
        std::fs::write(
            &src2,
            r#"{"voiceprints":{"version":2,"profiles":[{"name":"A"}]}}"#,
        )
        .unwrap();
        let pack2 = import_pack_with_space(&app, &src2, false, "space-b").unwrap();
        assert_eq!(pack2.id, "imported-pack");
        let v2: Value = serde_json::from_str(
            &std::fs::read_to_string(
                crate::packs_root_dir(&app)
                    .join(&pack2.id)
                    .join("voiceprints.json"),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(v2["version"], 3);
        assert_eq!(v2["embedding_space"], "space-b");
        assert_eq!(v2["profiles"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn failed_import_leaves_no_visible_pack_or_staging() {
        let (_g, app) = tmp_app("import-atomic-fail");
        let src = app.join("broken.voicepack.zip");
        write_zip(
            &src,
            &[
                ("people.json", r#"[{"name": "Спикер 1"}]"#.as_bytes()),
                ("manifest.json", br#"{"id": "broken", "name": 123}"#),
            ],
        );
        assert!(import_pack(&app, &src, false).is_err());

        let packs = crate::list_packs(&app).unwrap();
        assert_eq!(packs.len(), 1);
        assert_eq!(packs[0].id, "default");

        let entries: Vec<String> = fs::read_dir(packs_root_dir(&app))
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(entries, vec!["default".to_string()]);
    }

    #[test]
    fn zip_export_is_atomic_and_cleans_up_tmp() {
        let (_g, app) = tmp_app("zip-atomic-export");
        ensure_default_pack(&app).unwrap();

        let out_dir = app.join("exports");
        let ok_path = out_dir.join("ok.voicepack.zip");
        export_pack(&app, "default", &ok_path, false).unwrap();
        assert!(ok_path.is_file());

        let missing_path = out_dir.join("missing.voicepack.zip");
        assert!(matches!(
            export_pack(&app, "no-such-pack", &missing_path, false),
            Err(PacksError::NotFound(_))
        ));
        assert!(!missing_path.exists());

        fs::create_dir_all(packs_root_dir(&app).join("default/snippets/bad.wav")).unwrap();
        let fail_path = out_dir.join("fail.voicepack.zip");
        assert!(export_pack(&app, "default", &fail_path, true).is_err());
        assert!(!fail_path.exists());

        let dir_target = out_dir.join("existing-dir.voicepack.zip");
        fs::create_dir_all(&dir_target).unwrap();
        assert!(export_pack(&app, "default", &dir_target, false).is_err());

        let has_tmp = fs::read_dir(&out_dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .any(|e| e.file_name().to_string_lossy().ends_with(".tmp"));
        assert!(!has_tmp, "после экспорта не должно оставаться .tmp");
    }

    #[test]
    fn merge_dropped_duplicate_does_not_fill_missing_slot() {
        let (_g, app) = tmp_app("merge-missing-slot");
        crate::ensure_default_pack(&app).unwrap();
        let target = crate::packs_root_dir(&app).join("default");
        fs::create_dir_all(target.join("snippets")).unwrap();
        fs::write(
            target.join("voiceprints.json"),
            r#"{"version": 3, "embedding_space": "s", "profiles": [{"name": "Спикер 1", "prototypes": [{"snippet_relpath": "snippets/s1.wav"}]}]}"#,
        )
        .unwrap();
        let src = app.join("in.voicepack.zip");
        write_zip(
            &src,
            &[
                (
                    "voiceprints.json",
                    r#"{"version": 3, "embedding_space": "s", "profiles": [
                        {"name": "Спикер 1", "prototypes": [{"snippet_relpath": "snippets/s1.wav"}]},
                        {"name": "Спикер 2", "prototypes": [{"snippet_relpath": "snippets/s2.wav"}]}
                    ]}"#
                    .as_bytes(),
                ),
                ("snippets/s1.wav", b"foreign"),
                ("snippets/s2.wav", b"accepted"),
            ],
        );
        import_pack(&app, &src, true).unwrap();
        assert!(!target.join("snippets/s1.wav").exists());
        assert_eq!(
            fs::read(target.join("snippets/s2.wav")).unwrap(),
            b"accepted"
        );
    }

    #[test]
    fn temp_guard_removes_file_on_drop_and_keeps_on_disarm() {
        let (_g, app) = tmp_app("temp-guard");
        let drop_path = app.join("drop.wav");
        {
            let guard = TempGuard::file(drop_path.clone());
            fs::write(guard.path(), b"tmp").unwrap();
        }
        assert!(!drop_path.exists());

        let keep_path = app.join("keep.wav");
        {
            let mut guard = TempGuard::file(keep_path.clone());
            fs::write(guard.path(), b"ok").unwrap();
            guard.disarm();
        }
        assert!(keep_path.is_file());
    }
}
