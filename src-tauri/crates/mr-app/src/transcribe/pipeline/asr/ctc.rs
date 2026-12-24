use mr_ml::hotwords::confidence_threshold;
use mr_ml::onnx::ctc::{align_to_reference_timed, GigaCTC, TimedCtcHypothesis};

use super::super::super::diag::percentile;
use super::super::super::WordConf;
pub(super) fn ctc_outcome_from_hypothesis(
    hyp_timed: TimedCtcHypothesis,
    seg_start: f64,
    final_text: &mut String,
) -> CtcOutcome {
    let (hyp, times) = hyp_timed;
    let threshold = confidence_threshold();
    let mut conf_min = f32::INFINITY;
    let words: Vec<WordConf> = hyp
        .words
        .into_iter()
        .zip(times.into_iter().chain(std::iter::repeat(None)))
        .map(|(word, time)| {
            conf_min = conf_min.min(word.confidence as f32);
            let (start_sec, end_sec) = match time {
                Some((s, e)) if e > s => (seg_start + s, seg_start + e),
                _ => (0.0, 0.0),
            };
            WordConf {
                w: word.text,
                conf: (word.confidence * 1000.0).round() / 1000.0,
                needs_review: word.confidence < threshold,
                start_sec,
                end_sec,
            }
        })
        .collect();
    *final_text = words
        .iter()
        .map(|w| w.w.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    let n = words.len();
    CtcOutcome {
        applied: 1,
        skipped: 0,
        changed: n,
        hyp_chars: final_text.chars().count(),
        conf_min: if conf_min.is_finite() { conf_min } else { 0.0 },
        words,
        used: true,
    }
}
#[derive(Default)]
pub(super) struct CtcOutcome {
    pub(super) applied: usize,
    pub(super) skipped: usize,
    pub(super) changed: usize,
    hyp_chars: usize,
    pub(super) conf_min: f32,
    pub(super) words: Vec<WordConf>,
    pub(super) used: bool,
}
pub(super) fn run_ctc_mel(
    ctc: &mut GigaCTC,
    rnnt_mel: &[Vec<f32>],
    chunk: &[f32],
    gigaam_is_v4: bool,
    hotwords: &[String],
) -> Result<TimedCtcHypothesis, String> {
    let ctc_mel_buf;
    let ctc_mel = if gigaam_is_v4 == ctc.is_v4() {
        rnnt_mel
    } else {
        // P9: если локально осталась CTC v3 (preemphasis 0.97) при RNNT v4.
        ctc_mel_buf = ctc.compute_mel(chunk);
        &ctc_mel_buf
    };
    ctc.transcribe_mel_timed(ctc_mel, hotwords)
}

pub(super) fn apply_ctc_result(
    ctc_result: Option<Result<TimedCtcHypothesis, String>>,
    final_text: &mut String,
    seg_start: f64,
    seg_index: usize,
    hotwords: &[String],
) -> CtcOutcome {
    let mut out = CtcOutcome::default();
    let mut needs_review = 0usize;
    let mut conf_p50 = 0.0f32;
    if let Some(res) = ctc_result {
        match res {
            Ok((hyp, times)) => {
                out.hyp_chars = hyp.text.chars().count();
                if hyp.words.is_empty() {
                    out.skipped += 1;
                    log::debug!(
                        target: "asr",
                        i = seg_index,
                        reason = "empty_hypothesis";
                        "ev=asr.ctc.skip"
                    );
                } else {
                    let original: Vec<&str> = final_text.split_whitespace().collect();
                    let aligned = align_to_reference_timed(
                        final_text,
                        &hyp,
                        &times,
                        hotwords,
                        confidence_threshold(),
                    );
                    out.changed = aligned
                        .iter()
                        .zip(original.iter())
                        .filter(|(word, orig)| word.text != **orig)
                        .count()
                        + aligned.len().saturating_sub(original.len());
                    needs_review = aligned.iter().filter(|word| word.needs_review).count();
                    let mut confs: Vec<f32> = aligned.iter().map(|w| w.confidence as f32).collect();
                    confs.sort_by(f32::total_cmp);
                    conf_p50 = percentile(&confs, 0.5);
                    out.conf_min = percentile(&confs, 0.0);
                    *final_text = aligned
                        .iter()
                        .map(|w| w.text.clone())
                        .collect::<Vec<_>>()
                        .join(" ");
                    out.words = aligned
                        .into_iter()
                        .map(|w| WordConf {
                            w: w.text,
                            conf: (w.confidence * 1000.0).round() / 1000.0,
                            needs_review: w.needs_review,
                            start_sec: if w.end_sec > w.start_sec {
                                seg_start + w.start_sec
                            } else {
                                0.0
                            },
                            end_sec: if w.end_sec > w.start_sec {
                                seg_start + w.end_sec
                            } else {
                                0.0
                            },
                        })
                        .collect();
                    out.applied = 1;
                    out.used = true;
                }
            }
            Err(error) => {
                out.skipped += 1;
                log::warn!(
                    target: "asr",
                    i = seg_index,
                    reason = "infer_error",
                    error = error;
                    "ev=asr.ctc.skip"
                );
            }
        }
    }
    log::debug!(
        target: "asr",
        i = seg_index,
        hotwords_n = hotwords.len(),
        applied = out.applied,
        skipped = out.skipped,
        hyp_chars = out.hyp_chars,
        changed_words = out.changed,
        needs_review = needs_review,
        conf_p50 = conf_p50,
        conf_min = out.conf_min;
        "ev=asr.ctc"
    );
    out
}
