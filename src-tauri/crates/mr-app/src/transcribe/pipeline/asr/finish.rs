use mr_ml::dictionary::Dictionary;
use mr_ml::onnx::ctc::{GigaCTC, TimedCtcHypothesis};
use mr_ml::onnx::rnnt::{DecodeStats, GigaAM};

use super::super::super::diag::{asr_loop_metrics, metrics_look_like_loop};
use super::super::super::perf;
use super::super::super::{TranscribeOptions, Utterance};
use super::ctc::{apply_ctc_result, run_ctc_mel, CtcOutcome};
use super::far_field::{
    is_gigaam_quiet_latin_hallucination, needs_far_field_rescue, rescue_far_field_segment,
};
use super::segment::SegmentPrep;
#[allow(clippy::too_many_arguments)]
pub(super) fn finish_segment(
    prep: &SegmentPrep<'_>,
    text: String,
    infer_ms: u64,
    decode_stats: Option<DecodeStats>,
    mut precomputed_ctc: Option<Result<TimedCtcHypothesis, String>>,
    gigaam_model: Option<&mut GigaAM>,
    mut ctc_model: Option<&mut GigaCTC>,
    use_gigaam: bool,
    opts: &TranscribeOptions,
    dictionary: &Dictionary,
    total_segs: usize,
    done_segs: &mut usize,
    ctc_used_any: &mut bool,
    dictionary_utts: &mut usize,
    dictionary_words: &mut usize,
    utts: &mut Vec<Utterance>,
    on_event: &dyn Fn(u8, &str),
) {
    let seg_index = prep.seg_index;
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let metrics = asr_loop_metrics(&text);
    let mut looped = metrics_look_like_loop(metrics);
    if looped {
        log::warn!(
            target: "asr",
            i = seg_index,
            max_run = metrics.max_run,
            unique_ratio = metrics.unique_ratio,
            max_count = metrics.max_count,
            words = metrics.words,
            text_preview = crate::logging::text_preview(&text);
            "ev=asr.loop"
        );
    }
    if text.is_empty() {
        log::debug!(
            target: "asr",
            i = seg_index,
            reason = "empty_text";
            "ev=asr.empty"
        );
    } else if looped {
        log::debug!(
            target: "asr",
            i = seg_index,
            reason = "loop";
            "ev=asr.empty"
        );
    }
    let (tokens, blank_ratio) = decode_stats
        .map(|stats| {
            (
                stats.tokens,
                if stats.frames == 0 {
                    0.0
                } else {
                    stats.blank as f64 / stats.frames as f64
                },
            )
        })
        .unwrap_or((0, 0.0));
    *done_segs += 1;
    let done = *done_segs;
    let pct = (15.0 + 65.0 * done as f64 / total_segs.max(1) as f64) as u8;
    // Второй проход CTC идёт внутри того же счётчика сегментов,
    // поэтому прогресс его уже учитывает без отдельных стадий.
    on_event(
        pct.min(80),
        &format!("Реплик распознано: {done} из {total_segs}"),
    );
    let mut ctc = CtcOutcome::default();
    let mut final_text = text;
    let rescued_ctc = if use_gigaam
        && needs_far_field_rescue(
            prep.gigaam_is_v4,
            prep.rms_raw,
            prep.b - prep.a,
            prep.vad_speech_sec,
            &final_text,
            looped,
        ) {
        rescue_far_field_segment(
            prep,
            &mut final_text,
            &mut looped,
            &mut precomputed_ctc,
            gigaam_model,
            ctc_model.as_deref_mut(),
            opts,
        )
    } else {
        None
    };

    if let Some(outcome) = rescued_ctc {
        ctc = outcome;
        *ctc_used_any |= ctc.used;
        drop(precomputed_ctc);
    } else if !final_text.is_empty() && !looped {
        // Зацикленный вывод жадного декодера на шуме — не речь.
        if use_gigaam && opts.ctc_enabled {
            let ctc_result = match precomputed_ctc {
                Some(res) => Some(res),
                None => ctc_model.map(|model| {
                    let _perf_ctc = perf::stage("asr_ctc");
                    run_ctc_mel(
                        model,
                        prep.mel.as_deref().unwrap_or(&[]),
                        prep.chunk_buf.as_ref(),
                        prep.gigaam_is_v4,
                        &opts.hotwords,
                    )
                }),
            };
            ctc = apply_ctc_result(
                ctc_result,
                &mut final_text,
                prep.a,
                seg_index,
                &opts.hotwords,
            );
            *ctc_used_any |= ctc.used;
        }
    } else {
        drop(precomputed_ctc);
    }

    if !final_text.is_empty() && !looped {
        if is_gigaam_quiet_latin_hallucination(
            prep.gigaam_is_v4,
            &opts.language,
            prep.rms_raw,
            ctc.used,
            ctc.conf_min,
            &final_text,
        ) {
            log::debug!(
                target: "asr",
                i = seg_index,
                reason = "quiet_latin_hallucination";
                "ev=asr.empty"
            );
            final_text.clear();
            ctc.words.clear();
        }
        if !final_text.is_empty() {
            let replaced = apply_dictionary(dictionary, ctc.used, &mut final_text);
            if replaced > 0 {
                *dictionary_utts += 1;
                *dictionary_words += replaced;
            }
        }
    }
    // Калибровка диаризации: эмбеддинги шума без текста создают ложные кластеры дикторов.
    let words_count = final_text.split_whitespace().count();
    if !final_text.trim().is_empty() && !looped {
        utts.push(Utterance {
            start: (prep.a * 100.0).round() / 100.0,
            end: (prep.b * 100.0).round() / 100.0,
            speaker: prep.label.to_string(),
            channel: Some(prep.ch as i32),
            text: final_text,
            diarized: false,
            silhouette: 0.0,
            words: ctc.words,
            ctc_used: ctc.used,
        });
        log::debug!(
            target: "asr",
            i = seg_index,
            ch = prep.ch as i64,
            dur_ms = infer_ms,
            tokens = tokens,
            blank_ratio = blank_ratio,
            chars = utts.last().map(|u| u.text.chars().count()).unwrap_or(0),
            words = words_count,
            text_preview = utts
                .last()
                .map(|u| crate::logging::text_preview(&u.text))
                .unwrap_or_default(),
            loop = looped;
            "ev=asr.seg.done"
        );
        if let Some(utterance) = utts.last() {
            if cfg!(debug_assertions) && crate::logging::dump_enabled() {
                crate::logging::append_artifact_jsonl(
                    "asr/segments.jsonl",
                    &serde_json::json!({
                        "i": seg_index,
                        "ch": prep.ch as i32,
                        "start_sec": utterance.start,
                        "end_sec": utterance.end,
                        "rms": prep.rms,
                        "blank_penalty": prep.blank_penalty,
                        "mel_frames": prep.mel_frames,
                        "tokens": tokens,
                        "blank_ratio": blank_ratio,
                        "chars": utterance.text.chars().count(),
                        "words": utterance.text.split_whitespace().count(),
                        "text": crate::logging::text_preview(&utterance.text),
                        "ctc_used": utterance.ctc_used,
                        "ctc_applied": ctc.applied,
                        "ctc_skipped": ctc.skipped,
                        "ctc_changed_words": ctc.changed,
                        "infer_ms": infer_ms,
                    }),
                );
            }
            log::trace!(
                target: "asr",
                i = seg_index,
                text = crate::logging::text_preview(&utterance.text);
                "ev=asr.text"
            );
        }
    } else {
        log::debug!(
            target: "asr",
            i = seg_index,
            ch = prep.ch as i64,
            dur_ms = infer_ms,
            tokens = tokens,
            blank_ratio = blank_ratio,
            chars = final_text.chars().count(),
            words = words_count,
            text_preview = crate::logging::text_preview(&final_text),
            loop = looped;
            "ev=asr.seg.skip"
        );
    }
}
pub(super) fn apply_dictionary(
    dictionary: &Dictionary,
    ctc_used: bool,
    text: &mut String,
) -> usize {
    if ctc_used {
        0
    } else {
        dictionary.apply(text)
    }
}
