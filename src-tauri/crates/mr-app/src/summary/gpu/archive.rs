use flate2::read::GzDecoder;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use tar::Archive;

pub(super) const MAX_LIBRARY_BYTES: u64 = 128 * 1024 * 1024;

pub(super) fn copy_limited(
    reader: impl Read,
    target: &Path,
    library: &str,
    declared: Option<u64>,
    limit: u64,
) -> Result<(), String> {
    if declared.is_some_and(|size| size > limit) {
        return Err(format!(
            "{library}: превышен лимит {} МиБ",
            limit / (1024 * 1024)
        ));
    }
    let mut out = std::fs::File::create(target).map_err(|e| format!("файл пакета: {e}"))?;
    let mut limited = reader.take(limit + 1);
    let written = std::io::copy(&mut limited, &mut out).map_err(|e| format!("распаковка: {e}"))?;
    out.flush().map_err(|e| format!("запись пакета: {e}"))?;
    if written > limit {
        drop(out);
        let _ = std::fs::remove_file(target);
        return Err(format!(
            "{library}: превышен лимит {} МиБ",
            limit / (1024 * 1024)
        ));
    }
    Ok(())
}

/// Достаёт ровно один файл из архива: второй копии llama-server не нужно,
/// пакет — только backend-библиотека.
pub(super) fn extract_library(
    archive: &Path,
    format: &str,
    library: &str,
    dest: &Path,
) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dest).map_err(|e| format!("папка пакета: {e}"))?;
    let target = dest.join(library);
    let part = dest.join(format!("{library}.part"));
    let _ = std::fs::remove_file(&part);
    let extracted = match format {
        "tar.gz" => extract_tar(archive, library, &part),
        "zip" => extract_zip(archive, library, &part),
        other => return Err(format!("неизвестный формат пакета: {other}")),
    };
    if let Err(e) = extracted {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    std::fs::rename(&part, &target).map_err(|e| {
        let _ = std::fs::remove_file(&part);
        format!("фиксация пакета: {e}")
    })?;
    Ok(target)
}

pub(super) fn safe_entry(name: &str) -> bool {
    !name.is_empty()
        && !name.contains('\0')
        && !name.starts_with('/')
        && !name.starts_with('-')
        && !Path::new(name).components().any(|c| {
            matches!(
                c,
                Component::ParentDir | Component::RootDir | Component::Prefix(_)
            )
        })
}

fn extract_tar(archive: &Path, library: &str, target: &Path) -> Result<(), String> {
    let file = std::fs::File::open(archive).map_err(|e| format!("архив: {e}"))?;
    let mut archive = Archive::new(GzDecoder::new(file));
    let entries = archive
        .entries()
        .map_err(|e| format!("архив не читается tar: {e}"))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("архив не читается tar: {e}"))?;
        let Ok(path) = entry.path() else {
            continue;
        };
        let Some(raw) = path.to_str() else {
            continue;
        };
        if !safe_entry(raw) || path.file_name().and_then(|n| n.to_str()) != Some(library) {
            continue;
        }
        let kind = entry.header().entry_type();
        if kind.is_symlink() {
            return Err(format!("{library} — симлинк, пакет отклонён"));
        }
        if kind.is_hard_link() {
            return Err(format!("{library} — жёсткая ссылка, пакет отклонён"));
        }
        if !kind.is_file() {
            return Err(format!("{library} — не обычный файл, пакет отклонён"));
        }
        let declared = entry.size();
        return copy_limited(entry, target, library, Some(declared), MAX_LIBRARY_BYTES);
    }
    Err(format!("в архиве нет {library}"))
}

fn extract_zip(archive: &Path, library: &str, target: &Path) -> Result<(), String> {
    let file = std::fs::File::open(archive).map_err(|e| format!("архив: {e}"))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("zip: {e}"))?;
    for index in 0..zip.len() {
        let entry = zip.by_index(index).map_err(|e| format!("zip entry: {e}"))?;
        let Ok(raw) = entry.name() else {
            continue;
        };
        let raw = raw.as_ref();
        if raw.contains('\\') || raw.contains(':') || raw.contains('\0') {
            continue;
        }
        let Some(path) = entry.enclosed_name() else {
            continue;
        };
        if path.file_name().and_then(|n| n.to_str()) != Some(library) {
            continue;
        }
        // Симлинк в zip на Windows не нужен и опасен: файл пакета — обычный файл.
        if entry
            .unix_mode()
            .is_some_and(|mode| mode & 0o170000 == 0o120000)
        {
            return Err(format!("{library} — симлинк, пакет отклонён"));
        }
        let declared = entry.size();
        return copy_limited(entry, target, library, Some(declared), MAX_LIBRARY_BYTES);
    }
    Err(format!("в архиве нет {library}"))
}
