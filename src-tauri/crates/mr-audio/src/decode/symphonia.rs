use std::path::Path;

use opus_decoder::OpusDecoder;
use symphonia::core::codecs::{CODEC_TYPE_AAC, CODEC_TYPE_OPUS};

use super::super::capture::stream::resample_to;
use super::super::{AudioError, Result};
use super::{sanitize_sample, MAX_CHANNELS};

/// Реалистичные границы частоты дискретизации: всё вне — битый заголовок.
const MIN_RATE: u32 = 4000;
const MAX_RATE: u32 = 384_000;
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

pub(super) fn ts_to_sec(
    time_base: symphonia::core::units::TimeBase,
    start_ts: u64,
    ts: u64,
) -> f64 {
    let t = time_base.calc_time(ts.saturating_sub(start_ts));
    t.seconds as f64 + t.frac
}

pub(super) fn decode_symphonia_channels(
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
    let mut channels_fixed = is_opus || header_channels.is_some();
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
        // На месте: держать все исходные каналы и все ресемплированные копии сразу нельзя.
        for c in chans.iter_mut() {
            *c = resample_to(c, src_rate, 16000);
        }
        chans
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
