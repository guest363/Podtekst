use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use mr_ml::onnx::vad::{SileroVad, VadRunStats, VAD_WINDOW};

use super::super::channel_mix;
use super::super::diag::{
    log_vad_segments, log_vad_summary, log_vad_windows, stage_begin, stage_end,
    VAD_MIN_SILENCE_SEC, VAD_MIN_SPEECH_SEC, VAD_THRESHOLD,
};
use super::super::diarize;
use super::super::echo::{self, EchoEvidence};
use super::super::perf;
use super::{MAX_SEGMENT_SEC, SEGMENT_GAP_SEC};

/// Сегмент выбрасывается, только если эхо в нём почти без локальной речи:
/// двойная речь и «неясно» остаются, иначе теряется тихая локальная фраза.
const ECHO_SEGMENT_ECHO_ONLY: f32 = 0.80;
const ECHO_SEGMENT_DOUBLE_TALK: f32 = 0.05;
const ECHO_SEGMENT_LOCAL_ONLY: f32 = 0.15;
const MIN_LOCAL_KEEP_SEC: f64 = 0.3;

// Порог VAD 0.20 / min_speech 0.03 с нужен, чтобы не резать тихие хвосты фраз,
// но пропускает одиночные 32 мс щелчки и всплески шума после AGC, на которых
// GigaAM-v4 галлюцинирует филлеры; тихую дальнюю речь хранит ветка ≥ 8 окон.
const WEAK_SEGMENT_PEAK_PROB: f32 = 0.50;
const WEAK_SEGMENT_MIN_ACTIVE: usize = 3;
const SUSTAINED_WEAK_MIN_ACTIVE: usize = 8;
const AGC_RESCUE_PEAK_PROB: f32 = 0.65;
const AGC_RESCUE_MIN_RMS: f32 = 1e-3;

pub(super) struct VadOutput {
    pub(super) channel_vad: HashMap<usize, Vec<f32>>,
    pub(super) channel_grouped: HashMap<usize, Vec<(f64, f64)>>,
    pub(super) echo: Option<EchoEvidence>,
}

fn combine_probabilities(original: &[f32], normalized: &[f32]) -> Vec<f32> {
    (0..original.len().max(normalized.len()))
        .map(|index| {
            original
                .get(index)
                .copied()
                .unwrap_or(0.0)
                .max(normalized.get(index).copied().unwrap_or(0.0))
        })
        .collect()
}

fn filter_echo_segments(
    segments: Vec<(f32, f32)>,
    evidence: &EchoEvidence,
    ch: i32,
) -> Vec<(f32, f32)> {
    let total = segments.len();
    let mut out: Vec<(f32, f32)> = Vec::with_capacity(total);
    let mut dropped = 0usize;
    for (start, end) in segments {
        let profile = echo::segment_profile(evidence, start as f64, end as f64);
        if profile.echo_only >= ECHO_SEGMENT_ECHO_ONLY
            && profile.double_talk <= ECHO_SEGMENT_DOUBLE_TALK
            && profile.local_only <= ECHO_SEGMENT_LOCAL_ONLY
        {
            log::debug!(
                target: "vad",
                ch = ch,
                at_sec = start,
                dur_sec = end - start,
                echo_only = profile.echo_only,
                residual = echo::mean_residual(evidence, start as f64, end as f64);
                "ev=vad.echo_drop"
            );
            dropped += 1;
            continue;
        }
        match echo::trim_echo_edges(evidence, start as f64, end as f64, MIN_LOCAL_KEEP_SEC) {
            Some((trimmed_start, trimmed_end)) => {
                out.push((trimmed_start as f32, trimmed_end as f32));
            }
            None => dropped += 1,
        }
    }
    if dropped > 0 {
        log::debug!(
            target: "vad",
            ch = ch,
            dropped = dropped,
            total = total;
            "ev=vad.echo_filter"
        );
    }
    out
}

fn segment_prob_stats(probs: &[f32], start_sec: f32, end_sec: f32) -> (f32, usize) {
    let win_sec = VAD_WINDOW as f32 / 16000.0;
    let lo = (start_sec / win_sec).floor().max(0.0) as usize;
    let hi = ((end_sec / win_sec).ceil().max(0.0) as usize).min(probs.len());
    let Some(slice) = probs.get(lo..hi) else {
        return (0.0, 0);
    };
    let mut max_prob = 0.0f32;
    let mut active = 0usize;
    for &p in slice {
        if p.is_finite() {
            max_prob = max_prob.max(p);
            if p >= VAD_THRESHOLD {
                active += 1;
            }
        }
    }
    (max_prob, active)
}

fn segment_rms(samples: &[f32], start_sec: f32, end_sec: f32) -> f32 {
    let lo = (start_sec.max(0.0) * 16000.0) as usize;
    let hi = ((end_sec.max(0.0) * 16000.0) as usize).min(samples.len());
    if hi <= lo {
        return 0.0;
    }
    let slice = &samples[lo..hi];
    (slice.iter().map(|&x| x * x).sum::<f32>() / slice.len() as f32).sqrt()
}

fn has_speech_support(
    probs: &[f32],
    raw_probs: Option<&[f32]>,
    samples: &[f32],
    start_sec: f32,
    end_sec: f32,
) -> bool {
    let (max_prob, active) = segment_prob_stats(probs, start_sec, end_sec);
    let gated_ok = (max_prob >= WEAK_SEGMENT_PEAK_PROB && active >= WEAK_SEGMENT_MIN_ACTIVE)
        || active >= SUSTAINED_WEAK_MIN_ACTIVE;
    if !gated_ok {
        return false;
    }
    let Some(raw) = raw_probs else {
        return true;
    };
    let (raw_max, raw_active) = segment_prob_stats(raw, start_sec, end_sec);
    if (raw_max >= WEAK_SEGMENT_PEAK_PROB && raw_active >= WEAK_SEGMENT_MIN_ACTIVE)
        || raw_active >= SUSTAINED_WEAK_MIN_ACTIVE
    {
        return true;
    }
    max_prob >= AGC_RESCUE_PEAK_PROB
        && active >= SUSTAINED_WEAK_MIN_ACTIVE
        && segment_rms(samples, start_sec, end_sec) >= AGC_RESCUE_MIN_RMS
}

fn filter_weak_segments(
    segments: Vec<(f32, f32)>,
    probs: &[f32],
    raw_probs: Option<&[f32]>,
    samples: &[f32],
    ch: i32,
) -> Vec<(f32, f32)> {
    let total = segments.len();
    let out: Vec<(f32, f32)> = segments
        .into_iter()
        .filter(|&(start, end)| {
            let keep = has_speech_support(probs, raw_probs, samples, start, end);
            if !keep {
                let (max_prob, active) = segment_prob_stats(probs, start, end);
                log::debug!(
                    target: "vad",
                    ch = ch,
                    at_sec = start,
                    dur_sec = end - start,
                    p_max = max_prob,
                    active = active;
                    "ev=vad.weak_drop"
                );
            }
            keep
        })
        .collect();
    if out.len() < total {
        log::debug!(
            target: "vad",
            ch = ch,
            dropped = total - out.len(),
            total = total;
            "ev=vad.weak_filter"
        );
    }
    out
}

pub(super) fn run(
    channel_samples: &HashMap<usize, Cow<'_, [f32]>>,
    original_samples: &HashMap<usize, Vec<f32>>,
    chan_list: &[(usize, String)],
    is_stereo: bool,
    vad: &mut SileroVad,
    on_event: &dyn Fn(u8, &str),
) -> Result<VadOutput, String> {
    let mut channel_grouped: HashMap<usize, Vec<(f64, f64)>> = HashMap::new();
    let mut channel_vad: HashMap<usize, Vec<f32>> = HashMap::new();
    let mut raw_channel_vad: HashMap<usize, Vec<f32>> = HashMap::new();
    let mut channel_vad_stats: HashMap<usize, VadRunStats> = HashMap::new();
    let channel_count = chan_list.len().max(1) as f64;
    let vad_stage = Instant::now();
    let _perf = perf::stage("vad");
    stage_begin("vad");
    let mut second_vad: Option<SileroVad> = None;
    for (ch_i, (ch, label)) in chan_list.iter().enumerate() {
        let samples = &channel_samples[ch];
        let base = 6.0 + 8.0 * ch_i as f64 / channel_count;
        let span = 8.0 / channel_count;
        let windows = samples.len().div_ceil(VAD_WINDOW);
        log::debug!(
            target: "vad",
            ch = *ch as i64,
            samples = samples.len(),
            windows = windows,
            threshold = VAD_THRESHOLD,
            min_speech_sec = VAD_MIN_SPEECH_SEC,
            min_silence_sec = VAD_MIN_SILENCE_SEC;
            "ev=vad.start"
        );
        let original = &original_samples[ch];
        let original_windows = original.len().div_ceil(VAD_WINDOW);
        // Cow::Borrowed указывает на тот же буфер; сравнение содержимого
        // стоило полного прохода по каналу.
        let normalized =
            !std::ptr::eq(original.as_ptr(), samples.as_ptr()) || original.len() != samples.len();
        let total_windows = original_windows + if normalized { windows } else { 0 };
        let progress = |done: usize| {
            let pct = (base + span * done as f64 / total_windows.max(1) as f64) as u8;
            on_event(
                pct.clamp(6, 14),
                &format!("Поиск речи ({label}): {done} из {total_windows} окон"),
            );
        };
        if normalized && samples.len() >= 160_000 && second_vad.is_none() {
            match super::super::models::load_vad() {
                Ok(model) => second_vad = Some(model),
                Err(e) => {
                    log::warn!(target: "vad", error = e; "ev=vad.second_fallback");
                }
            }
        }
        let (original_probs, original_stats, norm_run) = if let (true, Some(vad2)) =
            (normalized && samples.len() >= 160_000, second_vad.as_mut())
        {
            let norm_done = AtomicUsize::new(0);
            let (orig_res, norm_res) = std::thread::scope(|scope| {
                let norm_done_ref = &norm_done;
                let norm_handle = scope.spawn(move || {
                    vad2.process_all_with_stats(samples, |done, _| {
                        norm_done_ref.store(done, Ordering::Relaxed);
                    })
                });
                let orig_res = vad.process_all_with_stats(original, |done, _| {
                    progress(done + norm_done.load(Ordering::Relaxed));
                });
                let norm_res = norm_handle
                    .join()
                    .unwrap_or_else(|_| Err("VAD: поток распознавания упал".to_string()));
                (orig_res, norm_res)
            });
            progress(total_windows);
            let (original_probs, original_stats) =
                orig_res.map_err(|e| format!("VAD (исходный звук): {e}"))?;
            let norm_pair = norm_res.map_err(|e| format!("VAD (нормализованный звук): {e}"))?;
            (original_probs, original_stats, Some(norm_pair))
        } else {
            let (original_probs, original_stats) = vad
                .process_all_with_stats(original, |done, _| progress(done))
                .map_err(|e| format!("VAD (исходный звук): {e}"))?;
            let norm_pair = if normalized {
                Some(
                    vad.process_all_with_stats(samples, |done, _| {
                        progress(original_windows + done)
                    })
                    .map_err(|e| format!("VAD (нормализованный звук): {e}"))?,
                )
            } else {
                None
            };
            (original_probs, original_stats, norm_pair)
        };
        write_pass(*ch, "raw", &original_probs, None);
        let (probs, stats, raw_rescued, new_norm_speech) =
            if let Some((normalized_probs, stats)) = norm_run {
                write_pass(*ch, "frontend", &normalized_probs, None);
                let probs = combine_probabilities(&original_probs, &normalized_probs);
                let mut raw_rescued = 0;
                let mut new_norm_speech = 0;
                for index in 0..probs.len() {
                    let raw = original_probs
                        .get(index)
                        .is_some_and(|&prob| prob >= VAD_THRESHOLD);
                    let normalized = normalized_probs
                        .get(index)
                        .is_some_and(|&prob| prob >= VAD_THRESHOLD);
                    raw_rescued += usize::from(raw && !normalized);
                    new_norm_speech += usize::from(normalized && !raw);
                }
                // Классификация эха сравнивает исходную огибающую микрофона с её
                // шумовым полом: вероятности с AGC превращают тихий хвост реверберации в LocalOnly.
                raw_channel_vad.insert(*ch, original_probs);
                (probs, stats, raw_rescued, new_norm_speech)
            } else {
                write_pass(*ch, "frontend", &original_probs, Some("raw"));
                (original_probs, original_stats, 0, 0)
            };
        log::debug!(
            target: "vad",
            ch = *ch as i64,
            normalized = normalized,
            raw_rescued = raw_rescued,
            new_norm_speech = new_norm_speech;
            "ev=vad.frontend"
        );
        channel_vad_stats.insert(*ch, stats);
        channel_vad.insert(*ch, probs);
    }
    let mut evidence: Option<EchoEvidence> = None;
    if is_stereo {
        if let (Some(mic), Some(system)) = (original_samples.get(&0), original_samples.get(&1)) {
            let mic_probs = raw_channel_vad
                .get(&0)
                .or_else(|| channel_vad.get(&0))
                .map(Vec::as_slice);
            let detected = channel_mix::classify_echo(mic, system, mic_probs);
            if let Some(echo) = detected.filter(EchoEvidence::is_strong) {
                let suppressed = channel_vad
                    .get_mut(&0)
                    .map(|probs| channel_mix::apply_vad_gate(probs, &echo))
                    .unwrap_or(0);
                log::info!(
                    target: "audio",
                    ch = 0,
                    mode = "frame_classes",
                    delay = echo.delay_samples,
                    delay_sec = echo.delay_sec,
                    prom = echo.prominence,
                    stability = echo.stability,
                    gain = echo.gain,
                    noise_floor = echo.noise_floor,
                    suppressed = suppressed,
                    total = echo.frames.len(),
                    probe_sec = echo::PROBE_SEC as f64;
                    "ev=audio.bleed"
                );
                if suppressed > 0 {
                    on_event(
                        14,
                        &format!("Микрофон: подавлено эхо в {suppressed} кадрах"),
                    );
                }
                evidence = Some(echo);
            } else if let Some(probs) = channel_vad.get_mut(&0) {
                let stats = channel_mix::suppress_mic_bleed_with_stats(mic, system, probs);
                log::info!(
                    target: "audio",
                    ch = 0,
                    mode = "legacy",
                    delay = stats.delay,
                    prom = stats.prominence,
                    suppressed = stats.suppressed,
                    total = stats.frames,
                    probe_sec = stats.probe_sec;
                    "ev=audio.bleed"
                );
            }
        }
    }
    for (ch, label) in chan_list {
        let samples = &original_samples[ch];
        let probs = &channel_vad[ch];
        let stats = channel_vad_stats.get(ch).copied().unwrap_or_default();
        let mut segs = log_vad_summary(*ch as i32, probs, stats);
        if *ch == 0 {
            if let Some(echo) = &evidence {
                segs = filter_echo_segments(segs, echo, *ch as i32);
            }
        }
        log_vad_windows(*ch as i32, samples, probs);
        log_vad_segments(*ch as i32, probs, &segs);
        let grouped = diarize::merge_quiet_short_with_evidence(
            samples,
            diarize::group_segments(&segs, probs, MAX_SEGMENT_SEC, SEGMENT_GAP_SEC, *ch as i32),
            *ch as i32,
            if *ch == 0 { evidence.as_ref() } else { None },
            if *ch == 0 {
                original_samples.get(&1).map(Vec::as_slice)
            } else {
                None
            },
        );
        // Отсеиваем одиночные слабые всплески после склейки хвостов, чтобы не терять
        // тихие окончания реальных фраз, привязанные к длинной реплике.
        let grouped = filter_weak_segments(
            grouped,
            probs,
            raw_channel_vad.get(ch).map(Vec::as_slice),
            samples,
            *ch as i32,
        );
        if cfg!(debug_assertions) && crate::logging::dump_enabled() {
            let channel = format!("ch{ch}");
            crate::logging::write_artifact_f32(&format!("vad/{channel}.probs.f32"), probs);
            crate::logging::write_artifact_json(
                &format!("vad/{channel}.segments.json"),
                &serde_json::json!({
                    "raw": segs,
                    "grouped": grouped,
                }),
            );
        }
        on_event(
            14,
            &format!("{label}: найдено {} фрагментов", grouped.len()),
        );
        channel_grouped.insert(
            *ch,
            grouped
                .into_iter()
                .map(|(a, b)| (a as f64, b as f64))
                .collect(),
        );
    }
    stage_end("vad", vad_stage);
    Ok(VadOutput {
        channel_vad,
        channel_grouped,
        echo: evidence,
    })
}

fn write_pass(
    channel: usize,
    pass: &'static str,
    probabilities: &[f32],
    reused_from: Option<&str>,
) {
    if !cfg!(debug_assertions) || !crate::logging::dump_enabled() {
        return;
    }
    crate::logging::write_artifact_f32(&format!("vad/ch{channel}.{pass}.probs.f32"), probabilities);
    let segments = super::super::diag::speech_segments(probabilities);
    crate::logging::write_artifact_json(
        &format!("vad/ch{channel}.{pass}.segments.json"),
        &serde_json::json!({"segments": segments, "reused_from": reused_from}),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcribe::echo::FrameClass;

    const WIN: f64 = VAD_WINDOW as f64 / 16_000.0;

    fn evidence(spans: &[(f64, f64, FrameClass)], total_sec: f64) -> EchoEvidence {
        let n = (total_sec / WIN).ceil() as usize;
        let frames = (0..n)
            .map(|i| {
                let t = i as f64 * WIN;
                spans
                    .iter()
                    .find(|(a, b, _)| t >= *a && t < *b)
                    .map(|(_, _, class)| *class)
                    .unwrap_or(FrameClass::Uncertain)
            })
            .collect::<Vec<_>>();
        EchoEvidence {
            delay_samples: 1000,
            delay_sec: 1000.0 / 16_000.0,
            prominence: 12.0,
            stability: 1.0,
            gain: 0.1,
            noise_floor: 1e-4,
            residual: vec![0.0; n],
            frames,
        }
    }

    #[test]
    fn combined_frames_retain_raw_and_find_quiet_normalized_speech() {
        assert_eq!(
            combine_probabilities(&[0.8, 0.4, 0.1, 0.7], &[0.2, 0.95, 0.05, 0.3]),
            vec![0.8, 0.95, 0.1, 0.7]
        );
    }

    #[test]
    fn combined_frames_preserve_either_mismatched_tail() {
        assert_eq!(combine_probabilities(&[0.8, 0.7], &[0.2]), vec![0.8, 0.7]);
        assert_eq!(combine_probabilities(&[0.2], &[0.8, 0.7]), vec![0.8, 0.7]);
    }

    #[test]
    fn echo_dominant_segment_is_dropped() {
        let ev = evidence(
            &[
                (0.0, 3.0, FrameClass::EchoOnly),
                (3.0, 6.0, FrameClass::LocalOnly),
            ],
            6.0,
        );
        let out = filter_echo_segments(vec![(0.0, 3.0), (3.0, 6.0)], &ev, 0);
        assert_eq!(out.len(), 1, "{out:?}");
        assert!(
            (out[0].0 - 3.0).abs() < 0.05 && (out[0].1 - 6.0).abs() < 0.05,
            "{out:?}"
        );
    }

    #[test]
    fn segment_with_local_speech_is_kept() {
        let ev = evidence(
            &[
                (0.0, 2.0, FrameClass::DoubleTalk),
                (2.0, 5.0, FrameClass::Uncertain),
            ],
            5.0,
        );
        let out = filter_echo_segments(vec![(0.0, 5.0)], &ev, 0);
        assert_eq!(out.len(), 1, "{out:?}");
    }

    #[test]
    fn echo_edges_are_trimmed_from_mixed_segment() {
        let ev = evidence(
            &[
                (0.0, 2.0, FrameClass::EchoOnly),
                (2.0, 5.0, FrameClass::LocalOnly),
            ],
            5.0,
        );
        let out = filter_echo_segments(vec![(0.0, 5.0)], &ev, 0);
        assert_eq!(out.len(), 1, "{out:?}");
        assert!(out[0].0 >= 2.0, "{out:?}");
        assert!((out[0].1 - 5.0).abs() < 0.05, "{out:?}");
    }

    #[test]
    fn segment_without_evidence_is_untouched() {
        let segs = vec![(0.0, 1.0), (2.0, 4.0)];
        let ev = evidence(&[], 4.0);
        assert_eq!(filter_echo_segments(segs.clone(), &ev, 0), segs);
    }

    #[test]
    fn weak_single_frame_click_is_filtered_while_quiet_farfield_stays() {
        let mut click_probs = vec![0.0f32; 32];
        click_probs[4] = 0.31;
        let samples = vec![0.002f32; 32 * VAD_WINDOW];
        assert!(filter_weak_segments(vec![(0.0, 0.6)], &click_probs, None, &samples, 0).is_empty());

        let mut farfield_probs = vec![0.0f32; 40];
        for p in &mut farfield_probs[4..16] {
            *p = 0.42;
        }
        assert_eq!(
            filter_weak_segments(vec![(0.0, 0.8)], &farfield_probs, None, &samples, 0),
            vec![(0.0, 0.8)]
        );
    }

    #[test]
    fn agc_false_positive_on_silent_raw_is_filtered() {
        let raw_probs = vec![0.05f32; 32];
        let mut combined_probs = vec![0.05f32; 32];
        combined_probs[4] = 0.45;
        combined_probs[5] = 0.30;
        let quiet_samples = vec![5e-5f32; 32 * VAD_WINDOW];
        assert!(filter_weak_segments(
            vec![(0.0, 0.6)],
            &combined_probs,
            Some(&raw_probs),
            &quiet_samples,
            1,
        )
        .is_empty());

        let mut strong_norm = vec![0.05f32; 32];
        for p in &mut strong_norm[4..14] {
            *p = 0.80;
        }
        let quiet_speech = vec![0.002f32; 32 * VAD_WINDOW];
        assert_eq!(
            filter_weak_segments(
                vec![(0.0, 0.6)],
                &strong_norm,
                Some(&raw_probs),
                &quiet_speech,
                1,
            ),
            vec![(0.0, 0.6)]
        );
    }
}
