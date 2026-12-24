use std::path::Path;

use super::super::{AudioError, Result};
use super::media::is_video_path;
use super::symphonia::{decode_symphonia_channels, decode_to_channels_16k};

/// Декодирование с fallback: сначала чистый Rust (symphonia), при неудаче —
/// извлечение аудиодорожки через `ffmpeg` во временный WAV (нужно для MKV/WebM/MOV/AVI,
/// у которых нет symphonia-демuxера).
/// shortcut: внешний ffmpeg только как fallback для контейнеров без symphonia-поддержки; upgrade: нативный demuxer при появлении в symphonia.
fn too_many_decode_errors(errors: usize, total: usize) -> bool {
    errors > 0 && errors.saturating_mul(200) > total.max(1)
}

pub fn decode_to_channels_16k_auto(path: &Path) -> Result<Vec<Vec<f32>>> {
    match decode_symphonia_channels(path, None, false) {
        Ok((ch, errs, total)) => {
            if too_many_decode_errors(errs, total) {
                log::warn!(
                    "decode: symphonia пропустил {errs}/{total} пакетов, пробую ffmpeg для сохранения тайминга и речи"
                );
                if let Ok(tmp) = ffmpeg_extract_to_wav(path, None) {
                    let res = decode_to_channels_16k(&tmp);
                    let _ = std::fs::remove_file(&tmp);
                    if let Ok(ff_ch) = res {
                        return Ok(ff_ch);
                    }
                }
            }
            Ok(ch)
        }
        Err(e) if !is_video_path(path) => Err(e),
        Err(_) => ffmpeg_extract_to_wav(path, None).and_then(|tmp| {
            let res = decode_to_channels_16k(&tmp);
            let _ = std::fs::remove_file(&tmp);
            res
        }),
    }
}

/// Диапазонное декодирование с fallback на `ffmpeg` для видеоконтейнеров и сбойных MP3.
/// Разворот фрагмента в 16 кГц экономит память на длинных MP3/M4A/OGG/MP4.
pub fn decode_range_16k_auto(path: &Path, start_sec: f64, end_sec: f64) -> Result<Vec<Vec<f32>>> {
    match decode_symphonia_channels(path, Some((start_sec, end_sec)), false) {
        Ok((ch, errs, total)) => {
            if too_many_decode_errors(errs, total) {
                if let Ok(tmp) = ffmpeg_extract_to_wav(path, Some((start_sec, end_sec))) {
                    let res = decode_to_channels_16k(&tmp);
                    let _ = std::fs::remove_file(&tmp);
                    if let Ok(ff_ch) = res {
                        return Ok(ff_ch);
                    }
                }
            }
            Ok(ch)
        }
        Err(e) if !is_video_path(path) => Err(e),
        Err(_) => ffmpeg_extract_to_wav(path, Some((start_sec, end_sec))).and_then(|tmp| {
            let res = decode_to_channels_16k(&tmp);
            let _ = std::fs::remove_file(&tmp);
            res
        }),
    }
}

fn ffmpeg_extract_to_wav(path: &Path, range: Option<(f64, f64)>) -> Result<std::path::PathBuf> {
    let tmp = std::env::temp_dir().join(format!(
        "mr-extract-{}-{}.wav",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    // create_new: не перезаписываем чужой файл и не идём по подложенной ссылке.
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .map_err(|e| AudioError::Other(format!("не создан временный WAV: {e}")))?;
    let mut cmd = crate::tools::external_command(crate::tools::ffmpeg_path());
    cmd.args(["-nostdin", "-v", "error", "-y"]);
    if let Some((start_sec, end_sec)) = range {
        let dur = (end_sec - start_sec).max(0.01);
        cmd.args(["-ss", &format!("{start_sec:.3}")]);
        cmd.args(["-t", &format!("{dur:.3}")]);
    }
    cmd.arg("-i").arg(path).arg("-vn");
    if range.is_none() {
        cmd.args(["-ac", "2"]);
    }
    let out = cmd
        .args(["-ar", "16000", "-f", "wav"])
        .arg(&tmp)
        .output()
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            AudioError::Other(format!(
                "ffmpeg не найден ({e}). Для видео MKV, WebM, MOV, AVI установите ffmpeg."
            ))
        })?;
    if !out.status.success() || !tmp.exists() {
        let _ = std::fs::remove_file(&tmp);
        let err_raw = String::from_utf8_lossy(&out.stderr);
        if err_raw.contains("does not contain any stream")
            || err_raw.contains("Output file does not contain any stream")
            || err_raw.contains("matches no streams")
        {
            return Err(AudioError::Other(
                "Файл не содержит аудиодорожки".to_string(),
            ));
        }
        let err = err_raw.chars().take(200).collect::<String>();
        return Err(AudioError::Other(format!(
            "ffmpeg не смог извлечь звук из видео: {}",
            err.trim()
        )));
    }
    Ok(tmp)
}
