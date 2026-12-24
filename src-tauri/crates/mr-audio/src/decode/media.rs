use std::path::Path;

use super::symphonia::ts_to_sec;

pub fn is_video_path(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(ext.as_str(), "mp4" | "mkv" | "mov" | "avi" | "webm" | "m4v")
}

pub(super) fn symphonia_media_info(path: &Path, count_packets: bool) -> Option<(f64, usize, u32)> {
    let file = std::fs::File::open(path).ok()?;
    let mss = symphonia::core::io::MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = symphonia::core::probe::Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut probed = symphonia::default::get_probe()
        .format(&hint, mss, &Default::default(), &Default::default())
        .ok()?;
    let track = probed
        .format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != symphonia::core::codecs::CODEC_TYPE_NULL)?;
    let track_id = track.id;
    let channels = track.codec_params.channels.map(|c| c.count()).unwrap_or(0);
    let sample_rate = track.codec_params.sample_rate.unwrap_or(0);
    let time_base = track.codec_params.time_base.or_else(|| {
        track
            .codec_params
            .sample_rate
            .filter(|&r| r > 0)
            .map(|r| symphonia::core::units::TimeBase::new(1, r))
    })?;
    if let Some(n_frames) = track.codec_params.n_frames.filter(|&n| n > 0) {
        let dur = ts_to_sec(time_base, 0, n_frames);
        if dur > 0.0 {
            return Some((dur, channels, sample_rate));
        }
    }
    if !count_packets {
        // Длительность неизвестна, но каналы и частота уже прочитаны.
        return Some((0.0, channels, sample_rate));
    }
    let mut total_dur: u64 = 0;
    while let Ok(pkt) = probed.format.next_packet() {
        if pkt.track_id() == track_id {
            total_dur = total_dur.saturating_add(pkt.dur);
        }
    }
    if total_dur == 0 {
        return None;
    }
    Some((ts_to_sec(time_base, 0, total_dur), channels, sample_rate))
}

fn ffprobe_media_info(path: &Path) -> Option<(Option<f64>, usize, u32)> {
    let out = crate::tools::external_command(crate::tools::ffprobe_path())
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "format=duration:stream=channels,sample_rate",
            "-of",
            "default=nw=1",
        ])
        .arg(path)
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let text = String::from_utf8_lossy(&out.stdout);
    let (mut duration, mut channels, mut rate) = (None, 0usize, 0u32);
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("duration=") {
            duration = v.trim().parse::<f64>().ok().filter(|&d| d > 0.0);
        } else if let Some(v) = line.strip_prefix("channels=") {
            channels = v.trim().parse().unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("sample_rate=") {
            rate = v.trim().parse().unwrap_or(0);
        }
    }
    Some((duration, channels, rate))
}

/// Длительность, число каналов и частота без полного декодирования: WAV — из заголовка,
/// форматы symphonia (MP3/M4A/OGG/FLAC) — нативно, остальное — `ffprobe` с
/// пакетным fallback через symphonia для MP3 без Xing-заголовка.
pub fn media_info(path: &Path) -> Option<(f64, usize, u32)> {
    let is_wav = path
        .extension()
        .map(|e| e.eq_ignore_ascii_case("wav"))
        .unwrap_or(false);
    if is_wav {
        if let Ok(reader) = hound::WavReader::open(path) {
            let spec = reader.spec();
            let rate = u64::from(spec.sample_rate).max(1);
            let ch = u64::from(spec.channels).max(1);
            let dur = reader.len() as f64 / ch as f64 / rate as f64;
            return Some((dur, ch as usize, spec.sample_rate));
        }
    }
    if let Some((dur, channels, rate)) = symphonia_media_info(path, false) {
        if dur > 0.0 {
            return Some((dur, channels, rate));
        }
    }
    if let Some((Some(dur), channels, rate)) = ffprobe_media_info(path) {
        return Some((dur, channels, rate));
    }
    symphonia_media_info(path, true)
}

/// Только число каналов: не считает пакеты ради длительности.
pub fn media_channels(path: &Path) -> Option<usize> {
    let is_wav = path
        .extension()
        .map(|e| e.eq_ignore_ascii_case("wav"))
        .unwrap_or(false);
    if is_wav {
        if let Ok(reader) = hound::WavReader::open(path) {
            return Some(reader.spec().channels as usize);
        }
    }
    if let Some((_, channels, _)) = symphonia_media_info(path, false) {
        if channels > 0 {
            return Some(channels);
        }
    }
    // Некоторые контейнеры (MP4/AAC) не отдают каналы из заголовка трека:
    // 0 здесь означал бы «каналов нет» и ломал извлечение образца.
    ffprobe_media_info(path)
        .map(|(_, channels, _)| channels)
        .filter(|&channels| channels > 0)
}

pub fn has_audio_track(path: &Path) -> bool {
    if !path.exists() {
        return false;
    }
    let is_wav = path
        .extension()
        .map(|e| e.eq_ignore_ascii_case("wav"))
        .unwrap_or(false);
    if is_wav {
        // hound читает только PCM: ADPCM/μ-law WAV от диктофонов он не открывает,
        // и отказ hound не значит «дорожки нет» — решает symphonia-зонд ниже.
        if let Ok(reader) = hound::WavReader::open(path) {
            return reader.spec().channels > 0 && reader.len() > 0;
        }
    }

    // Сначала пробуем нативный symphonia-зонд (MP3, M4A, OGG, FLAC, WAV, MP4 с AAC).
    if let Ok(file) = std::fs::File::open(path) {
        let mss = symphonia::core::io::MediaSourceStream::new(Box::new(file), Default::default());
        let mut hint = symphonia::core::probe::Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }
        if let Ok(probed) = symphonia::default::get_probe().format(
            &hint,
            mss,
            &Default::default(),
            &Default::default(),
        ) {
            if probed
                .format
                .tracks()
                .iter()
                .any(|t| t.codec_params.codec != symphonia::core::codecs::CODEC_TYPE_NULL)
            {
                return true;
            }
            if !is_video_path(path) {
                return false;
            }
        }
    }

    // Для видео-контейнеров (MKV, WebM, MOV, AVI) или MP4 с кодеками вне symphonia — ffprobe:
    if let Ok(out) = crate::tools::external_command(crate::tools::ffprobe_path())
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "stream=codec_type",
            "-of",
            "default=nw=1",
        ])
        .arg(path)
        .output()
    {
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            return text.contains("codec_type=audio");
        }
    }

    // Фолбэк на ffmpeg, если ffprobe не установлен в системе:
    if let Ok(out) = crate::tools::external_command(crate::tools::ffmpeg_path())
        .args(["-nostdin", "-v", "error", "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-f", "null", "-"])
        .output()
    {
        if out.status.success() {
            return true;
        }
        let err = String::from_utf8_lossy(&out.stderr);
        if err.contains("matches no streams")
            || err.contains("Output file does not contain any stream")
            || err.contains("does not contain any stream")
        {
            return false;
        }
    }

    false
}

pub fn media_duration_sec(path: &Path) -> Option<f64> {
    media_info(path).map(|(d, _, _)| d)
}
