//! Декодирование любых аудио/видео-контейнеров в 16 кГц float32 (чистый Rust, `symphonia`).
//! Заменяет внешний `ffmpeg` для Drag & Drop расшифровки (MP3, M4A, OGG, FLAC, WAV, MP4…).

use std::path::Path;

use opus_decoder::OpusDecoder;
use symphonia::core::codecs::{CODEC_TYPE_AAC, CODEC_TYPE_OPUS};

use super::capture::stream::resample_to;
use super::{AudioError, Result};

/// Реалистичные границы частоты дискретизации: всё вне — битый заголовок.
const MIN_RATE: u32 = 4000;
const MAX_RATE: u32 = 384_000;
/// Верхняя граница каналов: файл с сотней каналов — это атака на память, не музыка.
pub const MAX_CHANNELS: usize = 8;

/// Контракт формата: моно-дорожки 16 кГц `[-1, 1]`. В стерео: [0] = микрофон, [1] = система.
fn sanitize_sample(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-1.0, 1.0)
    } else {
        0.0
    }
}

const SEEK_PREROLL_SEC: f64 = 0.25;
const SEEK_POSTROLL_SEC: f64 = 0.05;

fn push_interleaved_frames(
    chans: &mut [Vec<f32>],
    samples: &[f32],
    stride: usize,
    frames: usize,
    rem_pre_skip: &mut usize,
) {
    let skip = (*rem_pre_skip).min(frames);
    *rem_pre_skip -= skip;
    for frame in samples.chunks(stride).take(frames).skip(skip) {
        for (c, ch) in chans.iter_mut().enumerate() {
            ch.push(sanitize_sample(frame.get(c).copied().unwrap_or(0.0)));
        }
    }
}

fn ts_to_sec(time_base: symphonia::core::units::TimeBase, start_ts: u64, ts: u64) -> f64 {
    let t = time_base.calc_time(ts.saturating_sub(start_ts));
    t.seconds as f64 + t.frac
}

fn decode_symphonia_channels(
    path: &Path,
    range: Option<(f64, f64)>,
    skip_seek: bool,
) -> Result<(Vec<Vec<f32>>, usize, usize)> {
    if let Some((s, e)) = range {
        if !s.is_finite() || !e.is_finite() || s < 0.0 || e <= s {
            return Err(AudioError::Other(
                "некорректный диапазон времени".to_string(),
            ));
        }
    }
    let file = std::fs::File::open(path).map_err(AudioError::Io)?;
    let mss = symphonia::core::io::MediaSourceStream::new(Box::new(file), Default::default());
    let hint = {
        let mut h = symphonia::core::probe::Hint::new();
        if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
            h.with_extension(ext);
        }
        h
    };
    let probed = symphonia::default::get_probe()
        .format(&hint, mss, &Default::default(), &Default::default())
        .map_err(|e| AudioError::Other(format!("probe: {e}")))?;
    let mut format = probed.format;
    let track = format
        .tracks()
        .iter()
        .find(|t| t.codec_params.codec != symphonia::core::codecs::CODEC_TYPE_NULL)
        .ok_or_else(|| AudioError::Other("Файл не содержит аудиодорожки".to_string()))?;
    let track_id = track.id;
    let codec_params = track.codec_params.clone();
    let src_rate = codec_params
        .sample_rate
        .filter(|r| (MIN_RATE..=MAX_RATE).contains(r))
        .ok_or_else(|| {
            AudioError::Other("в файле неизвестная частота дискретизации".to_string())
        })?;
    let is_opus = codec_params.codec == CODEC_TYPE_OPUS;
    let header_channels = codec_params.channels.map(|c| c.count());
    if header_channels.is_some_and(|c| c == 0 || c > MAX_CHANNELS) {
        return Err(AudioError::Other(format!(
            "неподдерживаемое число каналов: {}",
            header_channels.unwrap_or_default()
        )));
    }
    let n_ch = header_channels.unwrap_or(if is_opus { 2 } else { 1 });
    // OGG/Opus: symphonia отдаёт пакеты, но своего декодера Opus в 0.5 нет.
    let mut opus = if is_opus {
        Some(
            OpusDecoder::new(src_rate, n_ch)
                .map_err(|e| AudioError::Other(format!("opus: {e}")))?,
        )
    } else {
        None
    };
    let mut pre_skip = codec_params.delay.unwrap_or(0) as usize;
    // Symphonia не достаёт AAC priming из edit list MP4: без отсечения
    // речь в VAD смещается на ~21 мс, и тихие короткие слова теряются.
    // shortcut: AAC-LC priming 1024; для HE-AAC (редко) может быть 2048.
    // upgrade: читать edit list / iTunSMPB.
    if pre_skip == 0 && codec_params.codec == CODEC_TYPE_AAC {
        pre_skip = 1024;
    }
    let mut decoder = if opus.is_some() {
        None
    } else {
        Some(
            symphonia::default::get_codecs()
                .make(&codec_params, &Default::default())
                .map_err(|e| AudioError::Other(format!("codec: {e}")))?,
        )
    };

    let time_base = codec_params
        .time_base
        .unwrap_or_else(|| symphonia::core::units::TimeBase::new(1, src_rate));
    let start_ts = codec_params.start_ts;
    let pre_skip_sec = pre_skip as f64 / src_rate as f64;
    let seek_target_sec = range
        .map(|(s, _)| (s + pre_skip_sec - SEEK_PREROLL_SEC).max(0.0))
        .unwrap_or(0.0);

    // Не перематываем малые смещения (<0.5 с): старт с начала обходится без крайних случаев seek.
    if !skip_seek && range.is_some() && seek_target_sec > 0.5 {
        let base = time_base.calc_time(start_ts);
        let target = base.seconds as f64 + base.frac + seek_target_sec;
        let seek_time = symphonia::core::units::Time::new(target.floor() as u64, target.fract());
        match format.seek(
            symphonia::core::formats::SeekMode::Accurate,
            symphonia::core::formats::SeekTo::Time {
                time: seek_time,
                track_id: Some(track_id),
            },
        ) {
            Ok(_) => {}
            Err(symphonia::core::errors::Error::SeekError(
                symphonia::core::errors::SeekErrorKind::OutOfRange,
            )) => return Err(AudioError::Other("пустой аудиофрагмент".to_string())),
            Err(symphonia::core::errors::Error::IoError(ref io))
                if io.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                return Err(AudioError::Other("пустой аудиофрагмент".to_string()));
            }
            // Неперематываемый поток читаем с начала без декодирования лишних пакетов.
            Err(_) => return decode_symphonia_channels(path, range, true),
        }
    }

    // `n_frames` из заголовка — только хинт: общий бюджет не даёт битому
    // заголовку зарезервировать гигабайты, а для фрагмента не аллоцируем весь файл.
    const RESERVE_SAMPLES: u64 = 256 * 1024 * 1024;
    let max_hint = (RESERVE_SAMPLES / n_ch as u64) as usize;
    let hint = match range {
        Some((s, e)) => {
            ((e - s + SEEK_PREROLL_SEC + SEEK_POSTROLL_SEC) * src_rate as f64).ceil() as usize
        }
        None => codec_params.n_frames.unwrap_or(0) as usize,
    }
    .min(max_hint);
    let mut chans: Vec<Vec<f32>> = (0..n_ch).map(|_| Vec::new()).collect();
    for channel in chans.iter_mut() {
        channel
            .try_reserve(hint)
            .map_err(|e| AudioError::Other(format!("нет памяти под аудио: {e}")))?;
    }
    let mut channels_fixed = is_opus;
    // Буферы вне цикла: аллокация на каждый пакет — это тысячи malloc на файл.
    let mut opus_pcm = vec![0.0f32; 0usize];
    let mut pcm_buf: Option<symphonia::core::audio::SampleBuffer<f32>> = None;
    let mut rem_pre_skip = pre_skip;
    let mut window_start_out_sec = if range.is_some() { None } else { Some(0.0) };
    let mut total_packets: usize = 0;
    let mut decode_errors: usize = 0;

    loop {
        let packet = match format.next_packet() {
            Ok(p) if p.track_id() == track_id => p,
            Ok(_) => continue,
            Err(_) => break,
        };
        if skip_seek
            && window_start_out_sec.is_none()
            && packet.dur() > 0
            && ts_to_sec(
                time_base,
                start_ts,
                packet.ts().saturating_add(packet.dur()),
            ) < seek_target_sec
        {
            continue;
        }
        let packet_ts = packet.ts();
        total_packets += 1;

        if let Some(op) = opus.as_mut() {
            let need = op.max_frame_size_per_channel() * n_ch;
            if opus_pcm.len() < need {
                opus_pcm.resize(need, 0.0);
            }
            let pcm = &mut opus_pcm[..need];
            let frames = op
                .decode_float(&packet.data, pcm, false)
                .map_err(|e| AudioError::Other(format!("opus: {e}")))?;
            if window_start_out_sec.is_none() {
                let raw_sec = ts_to_sec(time_base, start_ts, packet_ts);
                let skipped_raw = (raw_sec * src_rate as f64).round() as usize;
                if skipped_raw < pre_skip {
                    rem_pre_skip = pre_skip - skipped_raw;
                    window_start_out_sec = Some(0.0);
                } else {
                    rem_pre_skip = 0;
                    window_start_out_sec = Some(raw_sec - pre_skip_sec);
                }
            }
            push_interleaved_frames(&mut chans, pcm, n_ch, frames, &mut rem_pre_skip);
        } else {
            let Some(dec) = decoder.as_mut() else {
                break;
            };
            let decoded = match dec.decode(&packet) {
                Ok(d) => d,
                Err(_) => {
                    decode_errors += 1;
                    // Сохраняем временную шкалу: пропуск пакета без тишины сдвигает
                    // все последующие таймкоды влево относительно оригинала в плеере.
                    if channels_fixed && window_start_out_sec.is_some() && packet.dur() > 0 {
                        let pad_sec = ts_to_sec(time_base, 0, packet.dur());
                        let pad_frames = (pad_sec * src_rate as f64).round() as usize;
                        if pad_frames > 0 && pad_frames <= src_rate as usize * 2 {
                            for ch in &mut chans {
                                ch.resize(ch.len() + pad_frames, 0.0);
                            }
                        }
                    }
                    continue;
                }
            };
            let spec = *decoded.spec();
            let got = spec.channels.count().max(1);
            if got > MAX_CHANNELS {
                return Err(AudioError::Other(format!(
                    "неподдерживаемое число каналов: {got}"
                )));
            }
            if !channels_fixed {
                if got != chans.len() {
                    chans = (0..got).map(|_| Vec::new()).collect();
                    for channel in &mut chans {
                        channel
                            .try_reserve(hint)
                            .map_err(|e| AudioError::Other(format!("нет памяти под аудио: {e}")))?;
                    }
                }
                channels_fixed = true;
            }
            if got != chans.len() {
                return Err(AudioError::Other(format!(
                    "число каналов изменилось при декодировании: {} -> {got}",
                    chans.len()
                )));
            }
            let frames_cap = decoded.frames().max(decoded.capacity());
            let need = frames_cap * spec.channels.count();
            if pcm_buf.as_ref().is_none_or(|b| b.capacity() < need) {
                pcm_buf = Some(symphonia::core::audio::SampleBuffer::new(
                    frames_cap as u64,
                    spec,
                ));
            }
            let buf = pcm_buf.as_mut().expect("буфер только что создан");
            buf.copy_interleaved_ref(decoded);
            // AAC/MP3 отдают priming-сэмплы в начале: без их отсечения VAD
            // слышит речь на 20+ мс позже и теряет тихие короткие слова.
            let frames = buf.samples().len() / got;
            if window_start_out_sec.is_none() {
                let raw_sec = ts_to_sec(time_base, start_ts, packet_ts);
                let skipped_raw = (raw_sec * src_rate as f64).round() as usize;
                if skipped_raw < pre_skip {
                    rem_pre_skip = pre_skip - skipped_raw;
                    window_start_out_sec = Some(0.0);
                } else {
                    rem_pre_skip = 0;
                    window_start_out_sec = Some(raw_sec - pre_skip_sec);
                }
            }
            push_interleaved_frames(&mut chans, buf.samples(), got, frames, &mut rem_pre_skip);
        }

        if let (Some((_, end_sec)), Some(start_out)) = (range, window_start_out_sec) {
            if start_out + (chans[0].len() as f64 / src_rate as f64) >= end_sec + SEEK_POSTROLL_SEC
            {
                break;
            }
        }
    }
    if chans.iter().all(|c| c.is_empty()) {
        return Err(AudioError::Other("пустой аудиопоток".to_string()));
    }
    let mut out = if src_rate == 16_000 {
        chans
    } else {
        chans
            .into_iter()
            .map(|c| resample_to(&c, src_rate, 16000))
            .collect()
    };
    if let Some((start_sec, end_sec)) = range {
        let buf_start = window_start_out_sec.unwrap_or(0.0);
        let lo = ((start_sec - buf_start).max(0.0) * 16_000.0).round() as usize;
        let slice_start = buf_start.max(start_sec);
        let want = ((end_sec - slice_start).max(0.0) * 16_000.0).round() as usize;
        for c in &mut out {
            let s = lo.min(c.len());
            let e = s.saturating_add(want).min(c.len());
            *c = c[s..e].to_vec();
        }
        if out.iter().all(|c| c.is_empty()) {
            return Err(AudioError::Other("пустой аудиофрагмент".to_string()));
        }
    }
    Ok((out, decode_errors, total_packets))
}

pub fn decode_to_channels_16k(path: &Path) -> Result<Vec<Vec<f32>>> {
    decode_symphonia_channels(path, None, false).map(|(ch, _, _)| ch)
}

/// Быстрое декодирование интервала `[start_sec, end_sec]` в 16 кГц по каналам.
/// Позиция считается в той же шкале времени, что и у `decode_to_channels_16k`.
pub fn decode_range_16k(path: &Path, start_sec: f64, end_sec: f64) -> Result<Vec<Vec<f32>>> {
    decode_symphonia_channels(path, Some((start_sec, end_sec)), false).map(|(ch, _, _)| ch)
}

pub fn decode_wav_range_16k(
    path: &Path,
    start_sec: f64,
    end_sec: f64,
    channel: Option<usize>,
) -> Result<Vec<f32>> {
    let mut reader =
        hound::WavReader::open(path).map_err(|e| AudioError::Other(format!("wav: {e}")))?;
    let spec = reader.spec();
    if spec.sample_rate != 16_000 {
        return Err(AudioError::Other("WAV не 16 кГц".to_string()));
    }
    let channels = spec.channels as usize;
    if channels == 0 {
        return Err(AudioError::Other("в WAV нет каналов".to_string()));
    }
    let duration = reader.duration();
    let first = ((start_sec.max(0.0) * 16_000.0).floor() as u32).min(duration);
    let last = ((end_sec.max(start_sec) * 16_000.0).ceil() as u32).min(duration);
    if last <= first {
        return Err(AudioError::Other("пустой фрагмент WAV".to_string()));
    }
    let target = channel.filter(|ch| *ch < channels).unwrap_or(0);
    reader
        .seek(first)
        .map_err(|e| AudioError::Other(format!("wav seek: {e}")))?;
    let need = (last - first) as usize * channels;
    let mut out = Vec::with_capacity((last - first) as usize);
    match spec.sample_format {
        hound::SampleFormat::Float => {
            for (index, sample) in reader.samples::<f32>().take(need).enumerate() {
                let sample = sample.map_err(|e| AudioError::Other(format!("wav: {e}")))?;
                if index % channels == target {
                    out.push(sanitize_sample(sample));
                }
            }
        }
        hound::SampleFormat::Int => {
            let bits = spec.bits_per_sample.clamp(1, 32);
            let scale = 1.0 / (1i64 << (bits - 1)) as f32;
            for (index, sample) in reader.samples::<i32>().take(need).enumerate() {
                let sample = sample.map_err(|e| AudioError::Other(format!("wav: {e}")))?;
                if index % channels == target {
                    out.push((sample as f32 * scale).clamp(-1.0, 1.0));
                }
            }
        }
    }
    if out.is_empty() {
        return Err(AudioError::Other("пустой фрагмент WAV".to_string()));
    }
    Ok(out)
}

pub fn decode_to_mono_16k(path: &Path) -> Result<Vec<f32>> {
    let chans = decode_to_channels_16k(path)?;
    let n = chans.iter().map(|c| c.len()).max().unwrap_or(0);
    let mut mono = vec![0.0f32; n];
    for ch in &chans {
        for (i, &x) in ch.iter().enumerate() {
            mono[i] += x / chans.len() as f32;
        }
    }
    Ok(mono)
}

pub fn is_video_path(path: &Path) -> bool {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(ext.as_str(), "mp4" | "mkv" | "mov" | "avi" | "webm" | "m4v")
}

fn symphonia_media_info(path: &Path, count_packets: bool) -> Option<(f64, usize)> {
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
            return Some((dur, channels));
        }
    }
    if !count_packets {
        return None;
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
    Some((ts_to_sec(time_base, 0, total_dur), channels))
}

/// Длительность и число каналов без полного декодирования: WAV — из заголовка,
/// форматы symphonia (MP3/M4A/OGG/FLAC) — нативно, остальное — `ffprobe` с
/// пакетным fallback через symphonia для MP3 без Xing-заголовка.
pub fn media_info(path: &Path) -> Option<(f64, usize)> {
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
            return Some((dur, ch as usize));
        }
    }
    if let Some(info) = symphonia_media_info(path, false) {
        return Some(info);
    }
    if let Some(out) = crate::tools::external_command(crate::tools::ffprobe_path())
        .args([
            "-v",
            "error",
            "-select_streams",
            "a:0",
            "-show_entries",
            "format=duration:stream=channels",
            "-of",
            "default=nw=1",
        ])
        .arg(path)
        .output()
        .ok()
        .filter(|o| o.status.success())
    {
        let text = String::from_utf8_lossy(&out.stdout);
        let (mut duration, mut channels) = (None, 0usize);
        for line in text.lines() {
            if let Some(v) = line.strip_prefix("duration=") {
                duration = v.trim().parse::<f64>().ok().filter(|&d| d > 0.0);
            } else if let Some(v) = line.strip_prefix("channels=") {
                channels = v.trim().parse().unwrap_or(0);
            }
        }
        if let Some(dur) = duration {
            return Some((dur, channels));
        }
    }
    symphonia_media_info(path, true)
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
    media_info(path).map(|(d, _)| d)
}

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

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "mr-{tag}-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn has_ffmpeg() -> bool {
        std::process::Command::new("ffmpeg")
            .arg("-version")
            .output()
            .is_ok()
    }

    #[test]
    fn wav_range_reads_only_requested_slice() {
        let dir = TempDir::new("wav-range");
        let path = dir.0.join("stereo.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 16_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut writer = hound::WavWriter::create(&path, spec).unwrap();
        for i in 0..16_000 * 2 {
            let left = ((i % 1000) + 1) as i16;
            writer.write_sample(left).unwrap();
            writer.write_sample(-left).unwrap();
        }
        writer.finalize().unwrap();

        let left = decode_wav_range_16k(&path, 0.5, 1.0, Some(0)).expect("левый канал");
        let right = decode_wav_range_16k(&path, 0.5, 1.0, Some(1)).expect("правый канал");
        assert_eq!(left.len(), 8_000);
        assert_eq!(right.len(), 8_000);
        assert!((left[0] * 32_768.0 - 1.0).abs() < 1e-3);
        assert!((left[0] + right[0]).abs() < 1e-9);
        assert!(decode_wav_range_16k(&path, 5.0, 6.0, None).is_err());
    }

    #[test]
    fn decode_missing_file_errors() {
        assert!(decode_to_mono_16k(Path::new("/nonexistent-xyz/file.mp3")).is_err());
        assert!(decode_to_channels_16k(Path::new("/nonexistent-xyz/file.mp3")).is_err());
    }

    /// Диктофонные WAV пишутся в IMA ADPCM, который hound не открывает:
    /// has_audio_track должен решать через symphonia-зонд, декодер — нативно.
    #[test]
    fn adpcm_wav_has_audio_and_decodes() {
        let dir = TempDir::new("adpcm");
        let path = dir.0.join("adpcm.wav");
        let (block_align, samples_per_block, blocks) = (512u16, 1017u16, 3u16);
        let le16 = |v: &mut Vec<u8>, x: u16| v.extend_from_slice(&x.to_le_bytes());
        let le32 = |v: &mut Vec<u8>, x: u32| v.extend_from_slice(&x.to_le_bytes());
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF");
        le32(
            &mut wav,
            4 + 8 + 20 + 8 + block_align as u32 * blocks as u32,
        );
        wav.extend_from_slice(b"WAVEfmt ");
        le32(&mut wav, 20);
        le16(&mut wav, 0x0011); // WAVE_FORMAT_IMA_ADPCM
        le16(&mut wav, 1);
        le32(&mut wav, 22_050);
        le32(
            &mut wav,
            22_050 * u32::from(block_align) / u32::from(samples_per_block),
        );
        le16(&mut wav, block_align);
        le16(&mut wav, 4);
        le16(&mut wav, 2);
        le16(&mut wav, samples_per_block);
        wav.extend_from_slice(b"data");
        le32(&mut wav, u32::from(block_align) * u32::from(blocks));
        for _ in 0..blocks {
            le16(&mut wav, 1000);
            wav.push(0);
            wav.push(20);
            wav.extend(vec![0x77; block_align as usize - 4]);
        }
        std::fs::write(&path, &wav).unwrap();

        assert!(has_audio_track(&path), "ADPCM WAV признан без аудио");
        let (dur, ch) = media_info(&path).expect("длительность ADPCM WAV");
        assert!(
            dur > 0.1 && ch == 1,
            "ожидалась длительность >0.1 с и 1 канал, получено {dur}, {ch}"
        );
        assert!(symphonia_media_info(&path, true).is_some());
        let chans = decode_to_channels_16k(&path).expect("декодирование IMA ADPCM");
        assert_eq!(chans.len(), 1);
        let n = chans[0].len();
        let expected = blocks as usize * samples_per_block as usize * 16_000 / 22_050;
        assert!(
            (expected * 9 / 10..=expected * 11 / 10).contains(&n),
            "ожидалось ~{expected} сэмплов @16кГц, получено {n}"
        );
        assert!(
            chans[0].iter().any(|&x| x > 0.5),
            "декодер выдал тишину вместо нарастающего тона"
        );
    }

    /// Видео требует ffmpeg-извлечения: MKV symphonia не берёт, `auto` — берёт.
    /// Пропускается без ffmpeg в PATH (как onnx_real без моделей).
    #[test]
    fn video_needs_ffmpeg_fallback() {
        if !has_ffmpeg() {
            return;
        }
        let dir = TempDir::new("av");
        let mkv = dir.0.join("probe.mkv");
        let mkv_mp4 = dir.0.join("probe.mp4");
        // 1 с тона + 64x64 видео; mpeg4/aac — всегда встроенные кодировщики ffmpeg.
        for out in [&mkv, &mkv_mp4] {
            let st = std::process::Command::new("ffmpeg")
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:duration=1",
                    "-f",
                    "lavfi",
                    "-i",
                    "color=c=black:s=64x64:d=1:r=5",
                    "-c:v",
                    "mpeg4",
                    "-c:a",
                    "aac",
                    "-shortest",
                    &out.to_string_lossy(),
                ])
                .status();
            if st.map(|s| s.success()).unwrap_or(false) {
                let chans = decode_to_channels_16k_auto(out)
                    .expect("auto-декодер обязан взять видео через ffmpeg");
                let n = chans.iter().map(|c| c.len()).max().unwrap_or(0);
                assert!(
                    (15_000..=17_500).contains(&n),
                    "ожидалась ~1 с @16кГц, получено {n}"
                );
                assert!(
                    chans.iter().any(|c| c.iter().any(|&x| x.abs() > 0.01)),
                    "тишина вместо тона 440 Гц"
                );
            }
        }
        assert!(
            decode_to_channels_16k(&mkv).is_err(),
            "symphonia не должен брать MKV напрямую"
        );
    }

    /// OGG Vorbis и OGG Opus декодируются нативно (второй — без ffmpeg-фолбэка).
    /// Пропускается без ffmpeg или без нужного кодировщика.
    #[test]
    fn ogg_vorbis_and_opus_decode_natively() {
        if !has_ffmpeg() {
            return;
        }
        let dir = TempDir::new("ogg");
        for (name, codec) in [
            ("probe-vorbis.ogg", "libvorbis"),
            ("probe-opus.ogg", "libopus"),
        ] {
            let path = dir.0.join(name);
            let ok = std::process::Command::new("ffmpeg")
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "sine=frequency=440:duration=1",
                    "-c:a",
                    codec,
                ])
                .arg(&path)
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !ok {
                continue;
            }
            let chans =
                decode_to_channels_16k_auto(&path).unwrap_or_else(|e| panic!("{name}: {e}"));
            let n = chans.iter().map(|c| c.len()).max().unwrap_or(0);
            assert!(
                (14_500..=17_500).contains(&n),
                "{name}: ожидалась ~1 с @16кГц, получено {n}"
            );
            assert!(
                chans.iter().any(|c| c.iter().any(|&x| x.abs() > 0.01)),
                "{name}: тишина вместо тона 440 Гц"
            );
        }
    }

    #[test]
    fn video_without_audio_detected_cleanly() {
        if !has_ffmpeg() {
            return;
        }
        let dir = TempDir::new("no-audio");
        let no_audio_mp4 = dir.0.join("no_audio.mp4");
        let with_audio_mp4 = dir.0.join("with_audio.mp4");

        let ok_no = std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=1:size=64x64:rate=10",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
            ])
            .arg(&no_audio_mp4)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

        let ok_with = std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=1:size=64x64:rate=10",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(&with_audio_mp4)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);

        if ok_no && ok_with {
            assert!(!has_audio_track(&no_audio_mp4));
            assert!(has_audio_track(&with_audio_mp4));

            let err = decode_to_channels_16k_auto(&no_audio_mp4).unwrap_err();
            assert_eq!(err.to_string(), "Файл не содержит аудиодорожки");
        }
    }

    #[test]
    fn float_wav_sanitizes_non_finite_samples() {
        let dir = TempDir::new("decode-nan");
        let wav = dir.0.join("nan.wav");
        let spec = hound::WavSpec {
            channels: 1,
            sample_rate: 16_000,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        };
        let mut writer = hound::WavWriter::create(&wav, spec).unwrap();
        for s in [0.25f32, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.5] {
            writer.write_sample(s).unwrap();
        }
        writer.finalize().unwrap();

        let full = decode_to_channels_16k(&wav).unwrap();
        assert!(full[0].iter().all(|s| s.is_finite()));
        assert_eq!(full[0][1], 0.0);
        assert_eq!(full[0][2], 0.0);

        let range = decode_wav_range_16k(&wav, 0.0, 0.01, Some(0)).unwrap();
        assert!(range.iter().all(|s| s.is_finite()));
        assert_eq!(range[1], 0.0);
    }

    #[test]
    fn compressed_range_decode_hits_target_window_without_resetting_to_start() {
        if !has_ffmpeg() {
            return;
        }
        let dir = TempDir::new("range-dec");
        // 0..1.5s тихо, 1.5..2.8s тон 0.6 в ch0 / тишина в ch1, 2.8..4.0s тихо:
        // если seek сбросится в 0, окно 1.7..2.6 получит тишину вместо сигнала.
        let src_wav = dir.0.join("fixture.wav");
        let n_total = 48_000 * 4;
        let mut ch0 = vec![0.005f32; n_total];
        let mut ch1 = vec![0.005f32; n_total];
        for (i, sample) in ch0
            .iter_mut()
            .enumerate()
            .take(48_000 * 28 / 10)
            .skip(48_000 * 15 / 10)
        {
            *sample = 0.6 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin();
        }
        for (i, sample) in ch1
            .iter_mut()
            .enumerate()
            .take(48_000 * 28 / 10)
            .skip(48_000 * 15 / 10)
        {
            *sample = 0.02 * (2.0 * std::f32::consts::PI * 880.0 * i as f32 / 48_000.0).sin();
        }
        crate::write_stereo_wav(&src_wav, &ch0, &ch1, 48_000).unwrap();

        let rms = |s: &[f32]| -> f64 {
            (s.iter().map(|&x| (x * x) as f64).sum::<f64>() / s.len().max(1) as f64).sqrt()
        };

        for (name, codec) in [
            ("sample.mp3", "libmp3lame"),
            ("sample.ogg", "libopus"),
            ("sample.flac", "flac"),
            ("sample.m4a", "aac"),
        ] {
            let path = dir.0.join(name);
            let ok = std::process::Command::new("ffmpeg")
                .args(["-nostdin", "-v", "error", "-y", "-i"])
                .arg(&src_wav)
                .args(["-c:a", codec])
                .arg(&path)
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !ok {
                continue;
            }
            let tone = decode_range_16k(&path, 1.7, 2.6).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(tone.len(), 2, "{name}: ожидалось стерео");
            assert!(
                (13_500..=15_200).contains(&tone[0].len()),
                "{name}: ожидалось ~0.9с @16кГц, получено {}",
                tone[0].len()
            );
            assert!(
                rms(&tone[0]) > 0.25,
                "{name}: ожидался тон в 1.7..2.6, rms0={:.4}",
                rms(&tone[0])
            );
            assert!(
                rms(&tone[1]) < 0.05,
                "{name}: утечка канала, rms1={:.4}",
                rms(&tone[1])
            );

            let quiet = decode_range_16k(&path, 0.2, 1.0).unwrap();
            assert!(
                rms(&quiet[0]) < 0.03,
                "{name}: ожидалась тишина в 0.2..1.0, rms0={:.4}",
                rms(&quiet[0])
            );

            let (no_seek, _, _) = decode_symphonia_channels(&path, Some((1.7, 2.6)), true).unwrap();
            assert!(
                rms(&no_seek[0]) > 0.25,
                "{name}: fallback без seek потерял окно, rms0={:.4}",
                rms(&no_seek[0])
            );

            assert!(decode_range_16k(&path, 10.0, 11.0).is_err());
            assert!(decode_range_16k(&path, 2.0, 2.0).is_err());
        }
    }
}
