use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::json;

use super::json_response;
use super::media::{header_value, is_media_ext, safe_file_name};
use crate::config::save_dir;

const SIDECAR_SUFFIXES: [&str; 6] = [
    ".transcript.json",
    ".md",
    ".txt",
    ".summary.json",
    ".summary.md",
    ".perf.json",
];

/// Тот же stem у другого медиафайла означает общие sidecar-файлы: удалять или
/// переносить их вместе с одним из файлов нельзя.
fn other_media_with_stem(dir: &Path, stem: &str, exclude: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };
    entries.flatten().any(|e| {
        let p = e.path();
        p != exclude
            && p.is_file()
            && p.file_stem()
                .map(|s| s.to_string_lossy().as_ref() == stem)
                .unwrap_or(false)
            && p.extension()
                .map(|x| is_media_ext(&x.to_string_lossy().to_lowercase()))
                .unwrap_or(false)
    })
}

/// Переименование без перезаписи: `rename` на Unix молча заменяет приёмник,
/// поэтому имя занимаем жёсткой ссылкой (та же папка — та же ФС).
fn rename_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    match std::fs::hard_link(from, to) {
        Ok(()) => std::fs::remove_file(from),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Err(error),
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::Unsupported
                    | std::io::ErrorKind::InvalidInput
                    | std::io::ErrorKind::PermissionDenied
            ) =>
        {
            let mut src = std::fs::File::open(from)?;
            let mut dst = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(to)?;
            let copied = std::io::copy(&mut src, &mut dst)
                .and_then(|_| dst.sync_all())
                .and_then(|_| std::fs::set_permissions(to, src.metadata()?.permissions()));
            drop(dst);
            drop(src);
            if let Err(error) = copied {
                let _ = std::fs::remove_file(to);
                return Err(error);
            }
            std::fs::remove_file(from)
        }
        Err(error) => Err(error),
    }
}

/// Уникальное имя временного файла запроса: параллельные загрузки одного
/// аудио не должны писать в один и тот же `.video_in`.
fn request_temp_path(dir: &Path, stem: &str, kind: &str, ext: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    dir.join(format!(".{stem}.{kind}.{}.{seq}.{ext}", std::process::id()))
}

/// Публикация без перезаписи: между подбором имени и rename его мог занять
/// другой запрос, поэтому при коллизии подбираем следующее.
fn publish_unique(dir: &Path, fname: &str, temp: &Path) -> std::io::Result<PathBuf> {
    loop {
        let candidate = crate::recording::unique_media_path(dir, fname);
        match rename_no_replace(temp, &candidate) {
            Ok(()) => return Ok(candidate),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
}

pub(super) fn handle_recording_rename(
    request: tiny_http::Request,
    body: serde_json::Value,
    blocked: Option<&'static str>,
) {
    if let Some(error) = blocked {
        json_response(request, json!({"ok": false, "error": error}), 409);
        return;
    }
    let old = body
        .get("path")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if old.is_empty() {
        json_response(
            request,
            json!({"ok": false, "error": "Не указан файл"}),
            400,
        );
        return;
    }
    let Some(old_path) = crate::config::resolve_in_save_dir(&old).filter(|p| p.is_file()) else {
        json_response(
            request,
            json!({"ok": false, "error": "Файл не найден в папке записей"}),
            404,
        );
        return;
    };
    let old_resolved = old_path.to_string_lossy().to_string();
    let raw = body.get("name").and_then(|x| x.as_str()).unwrap_or("");
    let clean: String = raw
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*')
        })
        .collect();
    let stem = clean.trim().trim_matches('.').trim().to_string();
    if stem.is_empty() {
        json_response(
            request,
            json!({"ok": false, "error": "Имя не может быть пустым"}),
            400,
        );
        return;
    }
    let ext = old_path
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_else(|| "wav".to_string());
    let lower = stem.to_lowercase();
    let new_stem = match lower.rsplit_once('.') {
        Some((base, tail)) if is_media_ext(tail) => base.to_string(),
        _ => stem.clone(),
    };
    if new_stem.trim().is_empty() {
        json_response(
            request,
            json!({"ok": false, "error": "Имя не может быть пустым"}),
            400,
        );
        return;
    }
    let new_name = format!("{new_stem}.{ext}");
    let dir = old_path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(save_dir);
    let new_path = dir.join(&new_name);
    if new_path == old_path {
        json_response(
            request,
            json!({"ok": true, "path": old, "name": old_path.file_name().map(|s| s.to_string_lossy()).unwrap_or_default()}),
            200,
        );
        return;
    }
    let was_owned = crate::media_registry::load_registry().is_owned(&old_path);
    let rename_err = {
        // Держим TRANSCRIPT_WRITE от проверки transcribing_path до переноса sidecar-файлов.
        let _write = crate::fsutil::TRANSCRIPT_WRITE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if super::transcribing_path(&old_resolved) {
            Some((409, "Сначала дождитесь окончания расшифровки"))
        } else if new_path.exists() {
            Some((409, "Файл с таким именем уже есть"))
        } else if SIDECAR_SUFFIXES
            .iter()
            .any(|suffix| dir.join(format!("{new_stem}{suffix}")).exists())
        {
            // Sidecar-файлы переименовываются без замены: чужую расшифровку не теряем.
            Some((409, "Файлы расшифровки с таким именем уже есть"))
        } else {
            match rename_no_replace(&old_path, &new_path) {
                Ok(()) => {
                    let old_stem = old_path
                        .file_stem()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default();
                    if !other_media_with_stem(&dir, &old_stem, &old_path) {
                        for suffix in SIDECAR_SUFFIXES {
                            let from = dir.join(format!("{old_stem}{suffix}"));
                            if from.exists() {
                                let _ = rename_no_replace(
                                    &from,
                                    &dir.join(format!("{new_stem}{suffix}")),
                                );
                            }
                        }
                    }
                    None
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    // Имя заняли между проверкой и переименованием: чужой файл не трогаем.
                    Some((409, "Файл с таким именем уже есть"))
                }
                Err(_) => Some((500, "Не удалось переименовать файл")),
            }
        }
    };
    if let Some((status, error)) = rename_err {
        json_response(request, json!({"ok": false, "error": error}), status);
        return;
    }
    crate::media_registry::path_renamed(&old_path, &new_path);
    #[cfg(feature = "onnx")]
    crate::transcribe::rename_in_queue(&old_path, &new_path);
    // Старые записи узнаём по имени файла: после переименования шаблон уже
    // не совпадёт, поэтому фиксируем путь в реестре явно.
    if was_owned {
        crate::media_registry::mark_owned(&new_path);
    }
    json_response(
        request,
        json!({"ok": true, "path": new_path.to_string_lossy(), "name": new_name}),
        200,
    );
}

pub(super) fn handle_recording_delete(
    request: tiny_http::Request,
    body: serde_json::Value,
    blocked: Option<&'static str>,
) {
    if let Some(error) = blocked {
        json_response(request, json!({"ok": false, "error": error}), 409);
        return;
    }
    let path = body
        .get("path")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if path.is_empty() {
        json_response(
            request,
            json!({"ok": false, "error": "Не указан файл"}),
            400,
        );
        return;
    }
    let Some(p) = crate::config::resolve_in_save_dir(&path).filter(|p| p.is_file()) else {
        json_response(
            request,
            json!({"ok": false, "error": "Файл не найден в папке записей"}),
            404,
        );
        return;
    };
    let resolved = p.to_string_lossy().to_string();
    let is_owned = crate::media_registry::load_registry().is_owned(&p);
    enum DeleteOutcome {
        Transcribing,
        Hidden,
        RemoveFailed(std::io::Error),
        Deleted(Vec<String>),
    }
    let outcome = {
        // Держим TRANSCRIPT_WRITE от проверки transcribing_path до удаления sidecar-файлов.
        let _write = crate::fsutil::TRANSCRIPT_WRITE
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if super::transcribing_path(&resolved) {
            DeleteOutcome::Transcribing
        } else if !is_owned {
            DeleteOutcome::Hidden
        } else {
            let dir = p.parent().map(|d| d.to_path_buf()).unwrap_or_else(save_dir);
            let stem = p
                .file_stem()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_default();
            let shared_sidecars = other_media_with_stem(&dir, &stem, &p);
            match std::fs::remove_file(&p) {
                Ok(()) => {
                    let mut deleted = vec![p
                        .file_name()
                        .map(|s| s.to_string_lossy().to_string())
                        .unwrap_or_default()];
                    if !shared_sidecars {
                        for suffix in SIDECAR_SUFFIXES {
                            let side = dir.join(format!("{stem}{suffix}"));
                            if side.exists() && std::fs::remove_file(&side).is_ok() {
                                deleted.push(
                                    side.file_name()
                                        .map(|s| s.to_string_lossy().to_string())
                                        .unwrap_or_default(),
                                );
                            }
                        }
                    }
                    DeleteOutcome::Deleted(deleted)
                }
                Err(error) => DeleteOutcome::RemoveFailed(error),
            }
        }
    };
    match outcome {
        DeleteOutcome::Transcribing => {
            json_response(
                request,
                json!({"ok": false, "error": "Сначала дождитесь окончания расшифровки"}),
                409,
            );
        }
        DeleteOutcome::Hidden => {
            // Файл, который приложение не создавало (положили в папку вручную или
            // принесли извне), не удаляем: убираем только запись из списка.
            crate::media_registry::hide(&p);
            #[cfg(feature = "onnx")]
            crate::transcribe::remove_from_queue(&resolved);
            json_response(
                request,
                json!({
                    "ok": true,
                    "kept": true,
                    "deleted": [],
                    "name": p.file_name().map(|s| s.to_string_lossy()).unwrap_or_default(),
                }),
                200,
            );
        }
        DeleteOutcome::RemoveFailed(error) => {
            json_response(
                request,
                json!({"ok": false, "error": format!("Не удалось удалить файл: {error}")}),
                500,
            );
        }
        DeleteOutcome::Deleted(deleted) => {
            crate::media_registry::unmark_owned(&p);
            #[cfg(feature = "onnx")]
            crate::transcribe::remove_from_queue(&resolved);
            json_response(request, json!({"ok": true, "deleted": deleted}), 200);
        }
    }
}

/// Пишет потоком в `.part` с переименованием; лимит 4 ГБ против OOM.
pub(super) fn handle_upload(mut request: tiny_http::Request) {
    const MAX_UPLOAD: u64 = 4 * 1024 * 1024 * 1024;
    if let Some(cl) = header_value(&request, "Content-Length") {
        if cl
            .trim()
            .parse::<u64>()
            .map(|n| n > MAX_UPLOAD)
            .unwrap_or(false)
        {
            json_response(
                request,
                json!({"ok": false, "error": "Файл больше 4 ГБ. Разбейте его на части."}),
                413,
            );
            return;
        }
    }
    let raw = header_value(&request, "X-Filename").unwrap_or_else(|| "uploaded_media".to_string());
    let fname = safe_file_name(raw.trim());
    let dir = save_dir();
    let _ = std::fs::create_dir_all(&dir);
    let dest = crate::recording::unique_media_path(&dir, &fname);
    // Уникальный суффикс: две параллельные загрузки одного имени не должны делить `.part`.
    let part_name = format!(
        ".{}.{}.part",
        dest.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("upload"),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let part = dir.join(part_name);
    let mut out = match std::fs::File::create(&part) {
        Ok(f) => f,
        Err(e) => {
            json_response(
                request,
                json!({"ok": false, "error": format!("Не удалось сохранить файл: {e}")}),
                500,
            );
            return;
        }
    };
    let mut reader = request.as_reader();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        match std::io::Read::read(&mut reader, &mut buf) {
            Ok(0) => break,
            Ok(n) => {
                total += n as u64;
                if total > MAX_UPLOAD {
                    drop(out);
                    let _ = std::fs::remove_file(&part);
                    json_response(
                        request,
                        json!({"ok": false, "error": "Файл больше 4 ГБ. Разбейте его на части."}),
                        413,
                    );
                    return;
                }
                if std::io::Write::write_all(&mut out, &buf[..n]).is_err() {
                    drop(out);
                    let _ = std::fs::remove_file(&part);
                    json_response(
                        request,
                        json!({"ok": false, "error": "Не удалось записать файл на диск"}),
                        500,
                    );
                    return;
                }
            }
            Err(_) => {
                drop(out);
                let _ = std::fs::remove_file(&part);
                json_response(
                    request,
                    json!({"ok": false, "error": "Не удалось прочитать загруженный файл"}),
                    400,
                );
                return;
            }
        }
    }
    drop(out);
    if total == 0 {
        let _ = std::fs::remove_file(&part);
        json_response(
            request,
            json!({"ok": false, "error": "Файл пуст. Загрузите непустой файл."}),
            400,
        );
        return;
    }
    let dest = match publish_unique(&dir, &fname, &part) {
        Ok(path) => path,
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            json_response(
                request,
                json!({"ok": false, "error": format!("Не удалось сохранить файл: {e}")}),
                500,
            );
            return;
        }
    };
    crate::media_registry::mark_imported(&dest);
    json_response(
        request,
        json!({"ok": true, "path": dest.to_string_lossy(), "name": dest.file_name().map(|s| s.to_string_lossy()).unwrap_or_default()}),
        200,
    );
}
pub(super) fn handle_extract_audio(request: tiny_http::Request, body: serde_json::Value) {
    let media = body
        .get("file")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let codec = body
        .get("codec")
        .and_then(|v| v.as_str())
        .unwrap_or("mp3")
        .to_string();
    // Защита от зондирования чужих путей по тексту ошибки.
    let Some(src) = crate::config::resolve_in_save_dir(&media).filter(|_| !media.is_empty()) else {
        json_response(
            request,
            json!({"ok": false, "error": "Файл вне папки записей"}),
            400,
        );
        return;
    };
    if !src.is_file() {
        json_response(
            request,
            json!({"ok": false, "error": "Видеофайл не найден. Проверьте путь и повторите."}),
            400,
        );
        return;
    }
    let dir = src.parent().unwrap_or(Path::new("."));
    let ext = if codec == "wav" { "wav" } else { "mp3" };
    let candidate = format!(
        "{}.{ext}",
        src.file_stem()
            .map(|s| s.to_string_lossy())
            .unwrap_or_default()
    );
    // Извлечение поверх исходника стёрло бы видео.
    if dir.join(&candidate) == src {
        json_response(
            request,
            json!({"ok": false, "error": "Имя результата совпадает с исходным файлом"}),
            400,
        );
        return;
    }
    let out = crate::recording::unique_media_path(dir, &candidate);
    let src_arg = src.to_string_lossy().to_string();
    let args: Vec<String> = if codec == "wav" {
        vec![
            "-y".into(),
            "-i".into(),
            src_arg,
            "-vn".into(),
            "-ac".into(),
            "1".into(),
            "-ar".into(),
            "16000".into(),
            out.to_string_lossy().to_string(),
        ]
    } else {
        vec![
            "-y".into(),
            "-i".into(),
            src_arg,
            "-vn".into(),
            "-codec:a".into(),
            "libmp3lame".into(),
            "-q:a".into(),
            "4".into(),
            out.to_string_lossy().to_string(),
        ]
    };
    match mr_audio::tools::external_command(mr_audio::tools::ffmpeg_path())
        .args(&args)
        .output()
    {
        Ok(o) if o.status.success() && out.exists() => {
            crate::media_registry::mark_owned(&out);
            json_response(
                request,
                json!({"ok": true, "path": out.to_string_lossy(), "name": out.file_name().map(|s| s.to_string_lossy()).unwrap_or_default()}),
                200,
            )
        }
        Ok(o) => {
            // ffmpeg мог оставить недописанный контейнер.
            let _ = std::fs::remove_file(&out);
            let err = String::from_utf8_lossy(&o.stderr)
                .chars()
                .take(300)
                .collect::<String>();
            json_response(
                request,
                json!({"ok": false, "error": format!("ffmpeg: {}", err.trim())}),
                500,
            )
        }
        Err(e) => {
            let _ = std::fs::remove_file(&out);
            json_response(
                request,
                json!({"ok": false, "error": format!("ffmpeg не найден: {e}")}),
                500,
            )
        }
    }
}

pub(super) fn handle_attach_video(mut request: tiny_http::Request, blocked: bool) {
    const MAX_UPLOAD: u64 = 4 * 1024 * 1024 * 1024;
    if blocked {
        json_response(
            request,
            json!({"ok": false, "error": "Сначала остановите запись"}),
            409,
        );
        return;
    }
    let audio_path_raw = header_value(&request, "X-Audio-Path").unwrap_or_default();
    if audio_path_raw.trim().is_empty() {
        json_response(
            request,
            json!({"ok": false, "error": "Не указан путь к аудиофайлу"}),
            400,
        );
        return;
    }
    let Some(audio_path) =
        crate::config::resolve_in_save_dir(audio_path_raw.trim()).filter(|p| p.is_file())
    else {
        json_response(
            request,
            json!({"ok": false, "error": "Аудиозапись не найдена в папке записей"}),
            404,
        );
        return;
    };

    let ctype = header_value(&request, "Content-Type").unwrap_or_default();
    let is_mp4 = ctype.contains("mp4");
    let video_ext = if is_mp4 { "mp4" } else { "webm" };

    let dir = audio_path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(save_dir);
    let stem = audio_path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "record".to_string());
    let temp_video = request_temp_path(&dir, &stem, "video_in", video_ext);

    let mut out = match std::fs::File::create(&temp_video) {
        Ok(f) => f,
        Err(e) => {
            json_response(
                request,
                json!({"ok": false, "error": format!("Не удалось создать временный файл: {e}")}),
                500,
            );
            return;
        }
    };
    let mut reader = request.as_reader();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total: u64 = 0;
    loop {
        match std::io::Read::read(&mut reader, &mut buf) {
            Ok(0) => break,
            Ok(n) => {
                total += n as u64;
                if total > MAX_UPLOAD {
                    drop(out);
                    let _ = std::fs::remove_file(&temp_video);
                    json_response(
                        request,
                        json!({"ok": false, "error": "Видео больше 4 ГБ"}),
                        413,
                    );
                    return;
                }
                if std::io::Write::write_all(&mut out, &buf[..n]).is_err() {
                    drop(out);
                    let _ = std::fs::remove_file(&temp_video);
                    json_response(
                        request,
                        json!({"ok": false, "error": "Не удалось записать видео на диск"}),
                        500,
                    );
                    return;
                }
            }
            Err(e) => {
                drop(out);
                let _ = std::fs::remove_file(&temp_video);
                json_response(
                    request,
                    json!({"ok": false, "error": format!("Ошибка чтения потока: {e}")}),
                    500,
                );
                return;
            }
        }
    }
    drop(out);

    if total < 250 {
        let _ = std::fs::remove_file(&temp_video);
        crate::note!("[ATTACH_VIDEO] Видеопоток слишком мал ({total} байт), отклонён как пустой");
        json_response(
            request,
            json!({"ok": false, "error": "Видеопоток пуст или не содержит видеокадров"}),
            400,
        );
        return;
    }

    crate::note!(
        "[ATTACH_VIDEO] Получен видеопоток: {total} байт для аудио {}",
        crate::logging::file_token(&audio_path)
    );

    let ffmpeg_available = mr_audio::tools::ffmpeg_available();

    if !ffmpeg_available {
        let companion = match publish_unique(
            &dir,
            &format!("{stem}.video.{video_ext}"),
            &temp_video,
        ) {
            Ok(path) => path,
            Err(error) => {
                let _ = std::fs::remove_file(&temp_video);
                json_response(
                    request,
                    json!({"ok": false, "error": format!("Не удалось сохранить видео: {error}")}),
                    500,
                );
                return;
            }
        };
        crate::media_registry::mark_owned(&companion);
        crate::recording::maybe_autotranscribe(&audio_path.to_string_lossy());
        json_response(
            request,
            json!({
                "ok": true,
                "path": companion.to_string_lossy(),
                "filename": companion.file_name().map(|s| s.to_string_lossy()).unwrap_or_default(),
                "is_video": true,
                "warning": "ffmpeg_not_found",
                "standalone_audio": audio_path.to_string_lossy()
            }),
            200,
        );
        return;
    }

    let mux_video = request_temp_path(&dir, &stem, "video_out", video_ext);
    let run_ffmpeg = |extra_args: &[&str]| -> std::io::Result<std::process::Output> {
        let mut cmd = mr_audio::tools::external_command(mr_audio::tools::ffmpeg_path());
        cmd.arg("-y")
            .arg("-i")
            .arg(&temp_video)
            .arg("-i")
            .arg(&audio_path)
            .arg("-map")
            .arg("0:v:0")
            .arg("-map")
            .arg("1:a:0");
        cmd.args(extra_args);
        cmd.arg(&mux_video);
        cmd.output()
    };

    let copy_args = if is_mp4 {
        vec!["-c:v", "copy", "-c:a", "aac", "-shortest"]
    } else {
        vec!["-c:v", "copy", "-c:a", "libopus", "-shortest"]
    };

    let mut success = false;
    let mut last_err = String::new();

    match run_ffmpeg(&copy_args) {
        Ok(o) if o.status.success() && mux_video.exists() => {
            success = true;
        }
        Ok(o) => {
            last_err = String::from_utf8_lossy(&o.stderr)
                .chars()
                .take(300)
                .collect::<String>();
            crate::note!(
                "ffmpeg copy mux failed: {}",
                crate::privacy::redact_text(last_err.trim())
            );
        }
        Err(e) => {
            last_err = e.to_string();
            crate::note!("ffmpeg execution error: {e}");
        }
    }

    if !success {
        let _ = std::fs::remove_file(&mux_video);
        let transcode_args = if is_mp4 {
            vec![
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-crf",
                "23",
                "-c:a",
                "aac",
                "-shortest",
            ]
        } else {
            vec![
                "-c:v",
                "libvpx",
                "-crf",
                "30",
                "-b:v",
                "2M",
                "-c:a",
                "libopus",
                "-shortest",
            ]
        };
        match run_ffmpeg(&transcode_args) {
            Ok(o) if o.status.success() && mux_video.exists() => {
                success = true;
            }
            Ok(o) => {
                last_err = String::from_utf8_lossy(&o.stderr)
                    .chars()
                    .take(300)
                    .collect::<String>();
                crate::note!(
                    "ffmpeg transcode mux failed: {}",
                    crate::privacy::redact_text(last_err.trim())
                );
            }
            Err(e) => {
                last_err = e.to_string();
            }
        }
    }

    let _ = std::fs::remove_file(&temp_video);

    if success {
        let final_video = match publish_unique(&dir, &format!("{stem}.{video_ext}"), &mux_video) {
            Ok(path) => path,
            Err(error) => {
                let _ = std::fs::remove_file(&mux_video);
                json_response(
                    request,
                    json!({"ok": false, "error": format!("Не удалось сохранить видео: {error}")}),
                    500,
                );
                return;
            }
        };
        crate::note!(
            "[ATTACH_VIDEO] Склейка успешна -> {}",
            crate::logging::file_token(&final_video)
        );
        let _ = std::fs::remove_file(&audio_path);
        crate::media_registry::unmark_owned(&audio_path);
        crate::media_registry::mark_owned(&final_video);
        crate::recording::maybe_autotranscribe(&final_video.to_string_lossy());
        json_response(
            request,
            json!({
                "ok": true,
                "path": final_video.to_string_lossy(),
                "filename": final_video.file_name().map(|s| s.to_string_lossy()).unwrap_or_default(),
                "is_video": true
            }),
            200,
        );
    } else {
        let _ = std::fs::remove_file(&mux_video);
        crate::note!(
            "[ATTACH_VIDEO] Ошибка склейки ffmpeg: {}",
            crate::privacy::redact_text(&last_err)
        );
        json_response(
            request,
            json!({
                "ok": false,
                "error": format!("ffmpeg: {}", last_err.trim()),
                "audio_path": audio_path.to_string_lossy()
            }),
            500,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_temp_paths_are_unique_per_request() {
        let dir = Path::new("/tmp/rec");
        let a = request_temp_path(dir, "meeting", "video_in", "mp4");
        let b = request_temp_path(dir, "meeting", "video_in", "mp4");
        assert_ne!(
            a, b,
            "параллельные загрузки не должны делить временный файл"
        );
    }

    #[test]
    fn publish_unique_never_overwrites_existing() {
        let dir = std::env::temp_dir().join(format!("mr-publish-unique-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let existing = dir.join("clip.mp4");
        std::fs::write(&existing, b"old").unwrap();
        let temp = dir.join(".clip.video_out.1.mp4");
        std::fs::write(&temp, b"new").unwrap();

        let published = publish_unique(&dir, "clip.mp4", &temp).unwrap();

        assert_eq!(published, dir.join("clip (2).mp4"));
        assert_eq!(std::fs::read(&existing).unwrap(), b"old");
        assert_eq!(std::fs::read(&published).unwrap(), b"new");
        assert!(
            !temp.exists(),
            "временный файл опубликован, а не скопирован"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_no_replace_keeps_both_files_on_collision() {
        let dir = std::env::temp_dir().join(format!("mr-rename-no-replace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let from = dir.join("recording.wav");
        let to = dir.join("taken.wav");
        std::fs::write(&from, b"audio").unwrap();
        std::fs::write(&to, b"foreign").unwrap();

        let error = rename_no_replace(&from, &to).expect_err("занятое имя не перезаписываем");
        assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read(&to).unwrap(), b"foreign");
        assert!(from.exists(), "источник остаётся на месте");

        let free = dir.join("free.wav");
        rename_no_replace(&from, &free).unwrap();
        assert_eq!(std::fs::read(&free).unwrap(), b"audio");
        assert!(!from.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn extract_audio_rejects_outside_paths_without_existence_oracle() {
        let (env, save) = crate::TempDataDir::new("extract-oracle").with_save_dir("rec");
        let outside_dir = env.path().join("outside");
        std::fs::create_dir_all(&outside_dir).unwrap();
        let outside_existing = outside_dir.join("secret.mp4");
        std::fs::write(&outside_existing, b"secret").unwrap();
        let outside_missing = outside_dir.join("missing.mp4");
        let inside_missing = save.join("missing.mp4");

        assert!(crate::config::inside_save_dir(&inside_missing));
        assert!(!crate::config::inside_save_dir(&outside_missing));
        assert!(!crate::config::inside_save_dir(&outside_existing));

        let call = |file: &str| -> (u16, serde_json::Value) {
            let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
            let port = server.server_addr().to_ip().unwrap().port();
            let body = serde_json::to_vec(&json!({"file": file})).unwrap();
            let client = std::thread::spawn(move || {
                use std::io::{Read, Write};
                let mut s = std::net::TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
                let head = format!(
                    "POST /api/media/extract_audio HTTP/1.0\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                s.write_all(head.as_bytes()).unwrap();
                s.write_all(&body).unwrap();
                let mut raw = Vec::new();
                s.read_to_end(&mut raw).unwrap();
                let text = String::from_utf8_lossy(&raw).into_owned();
                let (h, bstart) = text.find("\r\n\r\n").map(|i| (&text[..i], i + 4)).unwrap();
                let status: u16 = h
                    .lines()
                    .next()
                    .unwrap()
                    .split_whitespace()
                    .nth(1)
                    .unwrap()
                    .parse()
                    .unwrap();
                let v: serde_json::Value = serde_json::from_slice(&raw[bstart..]).unwrap();
                (status, v)
            });
            let mut req = server.recv().unwrap();
            let body = super::super::read_body_to_json(&mut req);
            handle_extract_audio(req, body);
            client.join().unwrap()
        };

        let r_existing = call(&outside_existing.to_string_lossy());
        let r_missing = call(&outside_missing.to_string_lossy());
        assert_eq!(r_existing, r_missing);
        assert_eq!(r_existing.0, 400);
        assert_eq!(r_existing.1["error"], "Файл вне папки записей");
        assert_eq!(call("").0, 400);

        let r_inside = call(&inside_missing.to_string_lossy());
        assert_eq!(r_inside.0, 400);
        assert_eq!(
            r_inside.1["error"],
            "Видеофайл не найден. Проверьте путь и повторите."
        );
    }
}
