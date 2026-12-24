use std::borrow::Cow;

use mr_ml::onnx::rnnt::GigaAM;
use mr_ml::onnx::vad::VAD_WINDOW;

use super::super::super::diag::{mel_stats, percentile, VAD_THRESHOLD};
use super::super::quiet_blank_penalty;
pub(super) struct SegmentPrep<'a> {
    pub(super) seg_index: usize,
    pub(super) ch: usize,
    pub(super) label: &'a str,
    pub(super) a: f64,
    pub(super) b: f64,
    pub(super) raw_chunk: &'a [f32],
    pub(super) chunk_buf: Cow<'a, [f32]>,
    pub(super) rms_raw: f32,
    pub(super) rms: f32,
    pub(super) vad_speech_sec: f64,
    pub(super) mel: Option<Vec<Vec<f32>>>,
    pub(super) mel_frames: usize,
    pub(super) gigaam_is_v4: bool,
    pub(super) blank_penalty: f32,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn next_whisper_segment<'a>(
    spans: &[(f64, f64)],
    cursor: &mut usize,
    seg_index: &mut usize,
    ch: usize,
    label: &'a str,
    samples: &'a [f32],
    vad_probs: Option<&[f32]>,
) -> Result<Option<SegmentPrep<'a>>, String> {
    while let Some(&(s, e)) = spans.get(*cursor) {
        *cursor += 1;
        let idx = *seg_index;
        *seg_index += 1;
        if let Some(prep) = prepare_segment(idx, ch, label, (s, e), samples, vad_probs, None)? {
            return Ok(Some(prep));
        }
    }
    Ok(None)
}

fn vad_speech_sec_for_span(vad_probs: Option<&[f32]>, start_sec: f64, end_sec: f64) -> f64 {
    let Some(probs) = vad_probs else {
        return 0.0;
    };
    let win_sec = VAD_WINDOW as f64 / 16_000.0;
    let lo = (start_sec.max(0.0) / win_sec).floor().max(0.0) as usize;
    let hi = ((end_sec.max(0.0) / win_sec).ceil().max(0.0) as usize).min(probs.len());
    let Some(slice) = probs.get(lo..hi) else {
        return 0.0;
    };
    let active = slice
        .iter()
        .filter(|&&prob| prob.is_finite() && prob >= VAD_THRESHOLD)
        .count();
    active as f64 * win_sec
}

pub(super) fn prepare_segment<'a>(
    seg_index: usize,
    ch: usize,
    label: &'a str,
    (s, e): (f64, f64),
    samples: &'a [f32],
    vad_probs: Option<&[f32]>,
    gigaam: Option<&GigaAM>,
) -> Result<Option<SegmentPrep<'a>>, String> {
    let a = s;
    let b = e.min(samples.len() as f64 / 16000.0);
    if b <= a {
        log::debug!(
            target: "asr",
            i = seg_index,
            reason = "degenerate_after_padding";
            "ev=asr.empty"
        );
        return Ok(None); // вырожденный сегмент после отсечения границей файла
    }
    let lo = (a * 16000.0) as usize;
    let hi = ((b * 16000.0) as usize).min(samples.len());
    let raw_chunk = &samples[lo..hi];
    let vad_speech_sec = vad_speech_sec_for_span(vad_probs, a, b);

    let (chunk_buf, rms_raw) = normalize_asr_chunk(raw_chunk);
    let chunk: &[f32] = chunk_buf.as_ref();
    let rms = if log::log_enabled!(target: "asr", log::Level::Debug)
        || (cfg!(debug_assertions) && crate::logging::dump_enabled())
    {
        (chunk.iter().map(|x| x * x).sum::<f32>() / chunk.len().max(1) as f32).sqrt()
    } else {
        0.0
    };
    let (mel, gigaam_is_v4) = if let Some(g) = gigaam {
        (Some(g.compute_mel(chunk)), g.is_v4())
    } else {
        (None, false)
    };
    // Штраф на blank поддерживает только декодер GigaAM-v3; у v4 декодирование
    // зашито в rnnt_advance.onnx без этого входа.
    let blank_penalty = if gigaam.is_some() && !gigaam_is_v4 {
        quiet_blank_penalty(e - s, rms_raw)
    } else {
        0.0
    };
    log::trace!(
        target: "asr",
        i = seg_index,
        dur_sec = e - s,
        rms = rms,
        blank_penalty = blank_penalty;
        "ev=asr.blank_penalty"
    );
    let mel_frames = mel.as_ref().map(|m| m.len()).unwrap_or(0);
    if log::log_enabled!(target: "asr", log::Level::Debug) {
        let (mel_min, mel_max, mel_nan) = mel.as_deref().map(mel_stats).unwrap_or((0.0, 0.0, 0));
        log::debug!(
            target: "asr",
            i = seg_index,
            ch = ch as i64,
            start_sec = a,
            end_sec = b,
            dur_sec = b - a,
            rms = rms,
            blank_penalty = blank_penalty,
            mel_frames = mel_frames,
            mel_min = mel_min,
            mel_max = mel_max,
            mel_nan = mel_nan;
            "ev=asr.seg.start"
        );
    }
    Ok(Some(SegmentPrep {
        seg_index,
        ch,
        label,
        a,
        b,
        raw_chunk,
        chunk_buf,
        rms_raw,
        rms,
        vad_speech_sec,
        mel,
        mel_frames,
        gigaam_is_v4,
        blank_penalty,
    }))
}
pub(super) fn normalize_asr_chunk(raw_chunk: &[f32]) -> (Cow<'_, [f32]>, f32) {
    const TARGET_PEAK: f32 = 0.9;
    // Ниже 1e-4 (−80 dBFS) — фоновый шум и квантование; их растяжение до 0.9
    // даёт галлюцинации ASR, тогда как реальная тихая дальняя речь >= 3e-4.
    const QUIET_RMS_FLOOR: f32 = 1e-4;
    const ACTIVE_RMS_FLOOR: f32 = 1e-4;

    if raw_chunk.is_empty() {
        return (Cow::Borrowed(raw_chunk), 0.0);
    }
    let mut peak = 0.0f32;
    let mut sum_sq = 0.0f32;
    for &x in raw_chunk {
        peak = peak.max(x.abs());
        sum_sq += x * x;
    }
    let rms_raw = (sum_sq / raw_chunk.len() as f32).sqrt();
    if rms_raw <= QUIET_RMS_FLOOR || peak <= f32::EPSILON {
        return (Cow::Borrowed(raw_chunk), rms_raw);
    }

    let active_rms = if raw_chunk.len() > 1600 {
        let mut frame_rms: Vec<f32> = raw_chunk
            .chunks(1600)
            .map(|c| (c.iter().map(|&x| x * x).sum::<f32>() / c.len() as f32).sqrt())
            .collect();
        frame_rms.sort_unstable_by(f32::total_cmp);
        percentile(&frame_rms, 0.9)
    } else {
        rms_raw
    };

    let peak_scale = TARGET_PEAK / peak;
    let rms_scale = if active_rms > ACTIVE_RMS_FLOOR
        && active_rms * peak_scale < mr_audio::dsp::TARGET_RMS * 0.8
    {
        Some((mr_audio::dsp::TARGET_RMS / active_rms).min(mr_audio::dsp::MAX_GAIN))
    } else {
        None
    };

    let Some(scale) = rms_scale
        .map(|s| s.max(peak_scale))
        .or_else(|| ((peak - TARGET_PEAK).abs() > 0.05).then_some(peak_scale))
    else {
        return (Cow::Borrowed(raw_chunk), rms_raw);
    };

    // ЗАЧЕМ: одиночный щелчок не даёт peak-нормализации поднять тихую речь;
    // при разгоне до TARGET_RMS пик выброса мягко сжимаем через tanh.
    let soft_clip = scale * peak > 1.0;
    let scaled = raw_chunk
        .iter()
        .map(|&x| {
            let y = x * scale;
            if soft_clip {
                y.tanh()
            } else {
                y.clamp(-1.0, 1.0)
            }
        })
        .collect();
    (Cow::Owned(scaled), rms_raw)
}
