use mr_audio::ChannelMode;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use super::recover::recover_one;
use super::{recording_name, unique_media_path};

/// Сессия экрана, которую нужно остановить на любом пути выхода из финализации.
pub(super) struct ScreenGuard(
    pub(super) Option<Arc<Mutex<Option<crate::screen::ScreenCaptureSession>>>>,
);

impl ScreenGuard {
    pub(super) fn take(&mut self) -> Option<crate::screen::ScreenCaptureSession> {
        let arc = self.0.take()?;
        let session = arc.lock().ok()?.take();
        session
    }
}

impl Drop for ScreenGuard {
    fn drop(&mut self) {
        if let Some(session) = self.take() {
            let _ = session.stop();
        }
    }
}

pub(super) fn finalize_recording_name(file: &str, start: u64, end: u64) -> (String, String) {
    let old = PathBuf::from(file);
    let dir = old.parent().unwrap_or_else(|| Path::new("."));
    let old_name = old
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let wanted = recording_name(start, Some(end));
    if wanted == old_name {
        return (file.to_string(), old_name);
    }
    let dest = unique_media_path(dir, &wanted);
    if std::fs::rename(&old, &dest).is_err() {
        return (file.to_string(), old_name);
    }
    let name = dest
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or(wanted);
    (dest.to_string_lossy().to_string(), name)
}

pub(super) fn finalize_tracks(
    mic_path: Option<&Path>,
    sys_path: Option<&Path>,
    session_peak: f32,
    out_path: &Path,
    mode: &str,
) -> std::result::Result<(f32, Vec<String>, bool, Option<f32>), String> {
    // Ошибка чтения дорожки — не «тишина»: иначе WAV с нулями и `ok: true`.
    let (mic, mic_error) = match mic_path {
        Some(path) => match mr_audio::capture::read_raw_f32(path) {
            Ok(samples) => (samples, None),
            Err(e) => (Vec::new(), Some(format!("микрофон: {e}"))),
        },
        None => (Vec::new(), None),
    };
    let (sys, sys_error) = match sys_path {
        Some(path) => match mr_audio::capture::read_raw_f32(path) {
            Ok(samples) => (samples, None),
            Err(e) => (Vec::new(), Some(format!("система: {e}"))),
        },
        None => (Vec::new(), None),
    };
    let warnings: Vec<String> = [mic_error, sys_error].into_iter().flatten().collect();
    let mic_missing = mic_path.is_some() && mic.is_empty();
    if mic.is_empty() && sys.is_empty() {
        // При ошибке чтения сохраняем сырые файлы на диске для восстановления по частям.
        if warnings.is_empty() {
            for p in [mic_path, sys_path].into_iter().flatten() {
                let _ = std::fs::remove_file(p);
            }
        }
        let hint = if cfg!(target_os = "macos") {
            ": проверьте доступ к микрофону в «Системные настройки» → «Конфиденциальность и безопасность» → «Микрофон»"
        } else {
            ""
        };
        if let Some(warning) = warnings.first() {
            return Err(format!("дорожки не прочитаны ({warning}){hint}"));
        }
        return Err(format!("запись пустая (0 сэмплов){hint}"));
    }
    let mut mic = mic;
    let mut sys = sys;
    let max_len = mic.len().max(sys.len());
    mic.resize(max_len, 0.0);
    sys.resize(max_len, 0.0);
    let sys_peak = sys_path.map(|_| sys.iter().fold(0.0f32, |acc, &s| acc.max(s.abs())));
    let mic_peak = mic.iter().fold(0.0f32, |acc, &s| acc.max(s.abs()));
    let (l, r) = if mode == "mix" && sys_path.is_none() {
        (std::mem::take(&mut mic), Vec::new())
    } else {
        mr_audio::mix_channels(mic, sys, ChannelMode::parse(mode))
    };
    // Финал пишем во временный файл рядом с целевым: сбой не обрезает
    // уже сохранённый WAV, а rename атомарно подменяет его целиком.
    let parent = out_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = out_path
        .file_stem()
        .map(|s| s.to_string_lossy())
        .unwrap_or_else(|| std::borrow::Cow::Borrowed("take"));
    let tmp_path = parent.join(format!(".{stem}.tmp.wav"));
    let written = if mode == "mix" {
        mr_audio::write_mono_wav(&tmp_path, &l, 16000)
    } else {
        mr_audio::write_stereo_wav(&tmp_path, &l, &r, 16000)
    };
    if let Err(e) = written.map_err(|e| e.to_string()) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp_path, out_path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e.to_string());
    }
    for p in [mic_path, sys_path].into_iter().flatten() {
        let _ = std::fs::remove_file(p);
    }
    let _ = std::fs::remove_file(parent.join(format!(".{stem}.mode")));
    let true_peak = mic_peak.max(sys_peak.unwrap_or(0.0)).max(session_peak);
    Ok((true_peak, warnings, mic_missing, sys_peak))
}

pub(super) fn recover_after_finalize_failure(
    out_path: &Path,
    mode: &str,
    sys_none: Option<bool>,
    err: &str,
) -> std::result::Result<String, (String, bool)> {
    let dir = out_path.parent().unwrap_or_else(|| Path::new("."));
    let stem = out_path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "take".to_string());
    let mic_raw = dir.join(format!(".{stem}.mic.f32"));
    let sys_raw = dir.join(format!(".{stem}.sys.f32"));
    let sys_missing = sys_none.unwrap_or_else(|| !sys_raw.is_file());
    if mic_raw.is_file() && (mode != "mix" || sys_missing) {
        match recover_one(dir, &stem) {
            Ok(frames) if frames > 0 => {
                return Ok(format!("восстановлено из сырья: {err}"));
            }
            Ok(_) => {}
            Err(rec_err) => {
                crate::note!("[RECORD] Немедленное восстановление не удалось: {rec_err}");
            }
        }
    }
    let raw_preserved = mic_raw.is_file() || sys_raw.is_file();
    let msg = if raw_preserved {
        format!("Не удалось склеить запись: {err}; сырые дорожки сохранены")
    } else {
        format!("Не удалось склеить запись: {err}")
    };
    Err((msg, !out_path.is_file()))
}
