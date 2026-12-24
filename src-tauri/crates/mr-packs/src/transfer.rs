use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::{
    ensure_default_pack, packs_root_dir, validate_pack_id, write_json_atomic, PacksError, Result,
};

mod import;
mod merge;

use self::import::{import_json, import_zip};
pub(crate) use merge::{plan_snippets, remap_profile_snippets};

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

#[cfg(test)]
#[path = "transfer_tests.rs"]
mod tests;
