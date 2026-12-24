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

pub(super) struct ChannelSink<'a> {
    pub(super) utts: Vec<Utterance>,
    pub(super) opts: &'a TranscribeOptions,
    pub(super) dictionary: &'a Dictionary,
    pub(super) use_gigaam: bool,
    pub(super) total_segs: usize,
    pub(super) seg_index: &'a mut usize,
    pub(super) done_segs: &'a mut usize,
    pub(super) ctc_used_any: &'a mut bool,
    pub(super) dictionary_utts: &'a mut usize,
    pub(super) dictionary_words: &'a mut usize,
    pub(super) on_event: &'a dyn Fn(u8, &str),
}

pub(super) struct SegmentModels<'a> {
    pub(super) gigaam: Option<&'a mut GigaAM>,
    pub(super) ctc: Option<&'a mut GigaCTC>,
}

struct SegmentText {
    final_text: String,
    looped: bool,
}

pub(super) fn finish_segment(
    sink: &mut ChannelSink<'_>,
    prep: &SegmentPrep<'_>,
    text: String,
    infer_ms: u64,
    decode_stats: Option<DecodeStats>,
    precomputed_ctc: Option<Result<TimedCtcHypothesis, String>>,
    models: SegmentModels<'_>,
) {
    let (text, looped) = normalize_and_log_loop(prep, text);
    let mut seg = SegmentText {
        final_text: text,
        looped,
    };
    let (tokens, blank_ratio) = report_progress(sink, decode_stats);
    let mut ctc = rescue_or_second_pass_ctc(sink, prep, precomputed_ctc, models, &mut seg);
    filter_and_apply_dictionary(sink, prep, &mut seg, &mut ctc);
    record_segment_utterance(sink, prep, seg, ctc, infer_ms, tokens, blank_ratio);
}

pub(super) fn normalize_and_log_loop(prep: &SegmentPrep<'_>, text: String) -> (String, bool) {
    let seg_index = prep.seg_index;
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let metrics = asr_loop_metrics(&text);
    let looped = metrics_look_like_loop(metrics);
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
    (text, looped)
}

pub(super) fn report_progress(
    sink: &mut ChannelSink<'_>,
    decode_stats: Option<DecodeStats>,
) -> (usize, f64) {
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
    *sink.done_segs += 1;
    let done = *sink.done_segs;
    let pct = (15.0 + 65.0 * done as f64 / sink.total_segs.max(1) as f64) as u8;
    // Второй проход CTC идёт внутри того же счётчика сегментов,
    // поэтому прогресс его уже учитывает без отдельных стадий.
    (sink.on_event)(
        pct.min(80),
        &format!("Реплик распознано: {done} из {}", sink.total_segs),
    );
    (tokens, blank_ratio)
}

fn rescue_or_second_pass_ctc(
    sink: &mut ChannelSink<'_>,
    prep: &SegmentPrep<'_>,
    mut precomputed_ctc: Option<Result<TimedCtcHypothesis, String>>,
    mut models: SegmentModels<'_>,
    seg: &mut SegmentText,
) -> CtcOutcome {
    let mut ctc = CtcOutcome::default();
    let rescued_ctc = if sink.use_gigaam
        && needs_far_field_rescue(
            prep.gigaam_is_v4,
            prep.rms_raw,
            prep.b - prep.a,
            prep.vad_speech_sec,
            &seg.final_text,
            seg.looped,
        ) {
        rescue_far_field_segment(
            prep,
            &mut seg.final_text,
            &mut seg.looped,
            &mut precomputed_ctc,
            models.gigaam,
            models.ctc.as_deref_mut(),
            sink.opts,
        )
    } else {
        None
    };

    if let Some(outcome) = rescued_ctc {
        ctc = outcome;
        *sink.ctc_used_any |= ctc.used;
        drop(precomputed_ctc);
    } else if !seg.final_text.is_empty() && !seg.looped {
        // Зацикленный вывод жадного декодера на шуме — не речь.
        if sink.use_gigaam && sink.opts.ctc_enabled {
            let ctc_result = match precomputed_ctc {
                Some(res) => Some(res),
                None => models.ctc.map(|model| {
                    let _perf_ctc = perf::stage("asr_ctc");
                    run_ctc_mel(
                        model,
                        prep.mel.as_deref().unwrap_or(&[]),
                        prep.chunk_buf.as_ref(),
                        prep.gigaam_is_v4,
                        &sink.opts.hotwords,
                    )
                }),
            };
            ctc = apply_ctc_result(
                ctc_result,
                &mut seg.final_text,
                prep.a,
                prep.seg_index,
                &sink.opts.hotwords,
            );
            *sink.ctc_used_any |= ctc.used;
        }
    } else {
        drop(precomputed_ctc);
    }
    ctc
}

fn filter_and_apply_dictionary(
    sink: &mut ChannelSink<'_>,
    prep: &SegmentPrep<'_>,
    seg: &mut SegmentText,
    ctc: &mut CtcOutcome,
) {
    if !seg.final_text.is_empty() && !seg.looped {
        if is_gigaam_quiet_latin_hallucination(
            prep.gigaam_is_v4,
            &sink.opts.language,
            prep.rms_raw,
            ctc.used,
            ctc.conf_min,
            &seg.final_text,
        ) {
            log::debug!(
                target: "asr",
                i = prep.seg_index,
                reason = "quiet_latin_hallucination";
                "ev=asr.empty"
            );
            seg.final_text.clear();
            ctc.words.clear();
        }
        if !seg.final_text.is_empty() {
            let replaced = apply_dictionary(sink.dictionary, ctc.used, &mut seg.final_text);
            if replaced > 0 {
                *sink.dictionary_utts += 1;
                *sink.dictionary_words += replaced;
            }
        }
    }
}

fn record_segment_utterance(
    sink: &mut ChannelSink<'_>,
    prep: &SegmentPrep<'_>,
    seg: SegmentText,
    ctc: CtcOutcome,
    infer_ms: u64,
    tokens: usize,
    blank_ratio: f64,
) {
    let SegmentText { final_text, looped } = seg;
    // Калибровка диаризации: эмбеддинги шума без текста создают ложные кластеры дикторов.
    let words_count = final_text.split_whitespace().count();
    if !final_text.trim().is_empty() && !looped {
        sink.utts.push(Utterance {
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
            i = prep.seg_index,
            ch = prep.ch as i64,
            dur_ms = infer_ms,
            tokens = tokens,
            blank_ratio = blank_ratio,
            chars = sink.utts.last().map(|u| u.text.chars().count()).unwrap_or(0),
            words = words_count,
            text_preview = sink
                .utts
                .last()
                .map(|u| crate::logging::text_preview(&u.text))
                .unwrap_or_default(),
            loop = looped;
            "ev=asr.seg.done"
        );
        if let Some(utterance) = sink.utts.last() {
            if cfg!(debug_assertions) && crate::logging::dump_enabled() {
                crate::logging::append_artifact_jsonl(
                    "asr/segments.jsonl",
                    &serde_json::json!({
                        "i": prep.seg_index,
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
                i = prep.seg_index,
                text = crate::logging::text_preview(&utterance.text);
                "ev=asr.text"
            );
        }
    } else {
        log::debug!(
            target: "asr",
            i = prep.seg_index,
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
