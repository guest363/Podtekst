use mr_ml::hotwords::confidence_threshold;
use mr_ml::onnx::ctc::{GigaCTC, TimedCtcHypothesis};
use mr_ml::onnx::rnnt::GigaAM;

use super::super::super::diag::{asr_loop_metrics, metrics_look_like_loop};
use super::super::super::perf;
use super::super::super::TranscribeOptions;
use super::ctc::{ctc_outcome_from_hypothesis, CtcOutcome};
use super::segment::SegmentPrep;
// Калибровка на дальней гулкой речи: RNNT v4 уходит в blank при >=1.5 с речи по VAD и RMS>=0.002.
const FAR_FIELD_RESCUE_MIN_RMS: f32 = 0.002;
const FAR_FIELD_RESCUE_MIN_VAD_SEC: f64 = 1.5;
const FAR_FIELD_SPARSE_MIN_SEG_SEC: f64 = 4.0;
const FAR_FIELD_SPARSE_MIN_VAD_SEC: f64 = 2.0;
const FAR_FIELD_SPARSE_WPS: f64 = 0.95;
const FAR_FIELD_CTC_TARGET_WPS: f64 = 1.0;
const FAR_FIELD_CTC_PENALTY_WPS: f64 = 1.1;
const FAR_FIELD_CTC_BLANK_PENALTY: f32 = 2.0;
const FAR_FIELD_CTC_MIN_MEAN_CONF: f64 = 0.22;
const FAR_FIELD_REPLACE_MIN_GAIN_WORDS: usize = 4;
const FAR_FIELD_REPLACE_MIN_RATIO: f64 = 1.6;
fn is_substantive_word(token: &str) -> bool {
    token.chars().filter(|c| c.is_alphabetic()).count() >= 2
}

pub(super) fn substantive_word_count(text: &str) -> usize {
    text.split_whitespace()
        .filter(|tok| is_substantive_word(tok))
        .count()
}

pub(super) fn needs_far_field_rescue(
    gigaam_is_v4: bool,
    rms_raw: f32,
    seg_dur: f64,
    vad_speech_sec: f64,
    rnnt_text: &str,
    looped: bool,
) -> bool {
    if !gigaam_is_v4
        || rms_raw < FAR_FIELD_RESCUE_MIN_RMS
        || vad_speech_sec < FAR_FIELD_RESCUE_MIN_VAD_SEC
    {
        return false;
    }
    let rnnt_words = rnnt_text.split_whitespace().count();
    rnnt_words == 0
        || looped
        || (seg_dur >= FAR_FIELD_SPARSE_MIN_SEG_SEC
            && vad_speech_sec >= FAR_FIELD_SPARSE_MIN_VAD_SEC
            && (rnnt_words as f64) < seg_dur * FAR_FIELD_SPARSE_WPS)
}

fn valid_ctc_candidate_words(
    candidate: &TimedCtcHypothesis,
    gigaam_is_v4: bool,
    language: &str,
    rms_raw: f32,
) -> Option<(usize, f64)> {
    let (hyp, _) = candidate;
    let text = hyp.text.trim();
    if text.is_empty() || metrics_look_like_loop(asr_loop_metrics(text)) {
        return None;
    }
    let conf_min = hyp
        .words
        .iter()
        .map(|w| w.confidence as f32)
        .fold(f32::INFINITY, f32::min);
    let conf_min = if conf_min.is_finite() { conf_min } else { 0.0 };
    if is_gigaam_quiet_latin_hallucination(gigaam_is_v4, language, rms_raw, true, conf_min, text) {
        return None;
    }
    let substantive = hyp
        .words
        .iter()
        .filter(|w| is_substantive_word(&w.text))
        .count();
    if substantive < 2 {
        return None;
    }
    let mean_conf =
        hyp.words.iter().map(|w| w.confidence).sum::<f64>() / hyp.words.len().max(1) as f64;
    if !mean_conf.is_finite() || mean_conf < FAR_FIELD_CTC_MIN_MEAN_CONF {
        return None;
    }
    Some((substantive, mean_conf))
}
#[allow(clippy::too_many_arguments)]
pub(super) fn rescue_far_field_segment(
    prep: &SegmentPrep<'_>,
    final_text: &mut String,
    looped: &mut bool,
    precomputed_ctc: &mut Option<Result<TimedCtcHypothesis, String>>,
    gigaam_model: Option<&mut GigaAM>,
    mut ctc_model: Option<&mut GigaCTC>,
    opts: &TranscribeOptions,
) -> Option<CtcOutcome> {
    let mut eq_mel: Option<Vec<Vec<f32>>> = None;
    let mut eq_ctc_attempted = false;

    if let Some(gigaam) = gigaam_model {
        let eq_samples = mr_audio::dsp::far_field_clarity_16k(prep.raw_chunk);
        let mel = gigaam.compute_mel(&eq_samples);
        if let Ok(eq_raw) = gigaam.transcribe_mel_penalized(&mel, 0.0) {
            let eq_text = eq_raw.split_whitespace().collect::<Vec<_>>().join(" ");
            let eq_looped = metrics_look_like_loop(asr_loop_metrics(&eq_text));
            let cur_words = if *looped {
                0
            } else {
                final_text.split_whitespace().count()
            };
            let eq_words = eq_text.split_whitespace().count();
            if !eq_looped && eq_words > cur_words {
                *final_text = eq_text;
                *looped = false;
                if let Some(ctc) = ctc_model.as_deref_mut() {
                    if opts.ctc_enabled {
                        let _perf_ctc = perf::stage("asr_ctc");
                        *precomputed_ctc =
                            Some(ctc.transcribe_mel_timed_penalized(&mel, &opts.hotwords, 0.0));
                        eq_ctc_attempted = true;
                    }
                }
            }
        }
        eq_mel = Some(mel);
    }

    let seg_dur = (prep.b - prep.a).max(0.0);
    let best_rnnt_words = if *looped {
        0
    } else {
        final_text.split_whitespace().count()
    };
    let rnnt_substantive = if *looped {
        0
    } else {
        substantive_word_count(final_text)
    };
    let still_sparse = best_rnnt_words == 0
        || *looped
        || (best_rnnt_words as f64) < seg_dur * FAR_FIELD_CTC_TARGET_WPS;

    if !still_sparse || !opts.ctc_enabled {
        log::debug!(
            target: "asr",
            i = prep.seg_index,
            vad_sec = prep.vad_speech_sec,
            rnnt_words = best_rnnt_words,
            ctc_fallback = false;
            "ev=asr.far_field_rescue"
        );
        return None;
    }

    let mut best: Option<(usize, f64, f64, Option<TimedCtcHypothesis>)> = None;
    let consider =
        |candidate: &TimedCtcHypothesis,
         owned: Option<TimedCtcHypothesis>,
         best: &mut Option<(usize, f64, f64, Option<TimedCtcHypothesis>)>| {
            let Some((substantive, mean_conf)) = valid_ctc_candidate_words(
                candidate,
                prep.gigaam_is_v4,
                &opts.language,
                prep.rms_raw,
            ) else {
                return;
            };
            if rnnt_substantive > 0
                && (substantive < rnnt_substantive + FAR_FIELD_REPLACE_MIN_GAIN_WORDS
                    || (substantive as f64)
                        < (rnnt_substantive as f64) * FAR_FIELD_REPLACE_MIN_RATIO)
            {
                return;
            }
            let score = (substantive as f64) * mean_conf.sqrt();
            let replace = best.as_ref().is_none_or(|(_, bc, bs, _)| {
                score > *bs || ((score - *bs).abs() <= 1e-12 && mean_conf > *bc)
            });
            if replace {
                *best = Some((substantive, mean_conf, score, owned));
            }
        };

    if let Some(Ok(existing)) = precomputed_ctc.as_ref() {
        consider(existing, None, &mut best);
    }
    if let Some(ctc) = ctc_model {
        let raw_mel = prep.mel.as_deref().unwrap_or(&[]);
        if !eq_ctc_attempted {
            if let Some(em) = eq_mel.as_deref().filter(|m| !m.is_empty()) {
                let _perf_ctc = perf::stage("asr_ctc");
                if let Ok(eq_ctc) = ctc.transcribe_mel_timed_penalized(em, &opts.hotwords, 0.0) {
                    consider(&eq_ctc, Some(eq_ctc.clone()), &mut best);
                }
            }
        }
        let best_words = best.as_ref().map_or(0, |(w, _, _, _)| *w);
        if (best_words as f64) < seg_dur * FAR_FIELD_CTC_PENALTY_WPS {
            for mel in [
                (!raw_mel.is_empty()).then_some(raw_mel),
                eq_mel.as_deref().filter(|m| !m.is_empty()),
            ]
            .into_iter()
            .flatten()
            {
                let _perf_ctc = perf::stage("asr_ctc");
                if let Ok(penalized) = ctc.transcribe_mel_timed_penalized(
                    mel,
                    &opts.hotwords,
                    FAR_FIELD_CTC_BLANK_PENALTY,
                ) {
                    consider(&penalized, Some(penalized.clone()), &mut best);
                }
            }
        }
    }

    let chosen = best.and_then(|(_, _, _, maybe_owned)| {
        maybe_owned.or_else(|| precomputed_ctc.take().and_then(Result::ok))
    });
    let ctc_words = chosen.as_ref().map_or(0, |(h, _)| h.words.len());
    log::debug!(
        target: "asr",
        i = prep.seg_index,
        vad_sec = prep.vad_speech_sec,
        rnnt_words = best_rnnt_words,
        ctc_words = ctc_words,
        ctc_fallback = chosen.is_some();
        "ev=asr.far_field_rescue"
    );

    chosen.map(|hyp_timed| {
        *looped = false;
        ctc_outcome_from_hypothesis(hyp_timed, prep.a, final_text)
    })
}
pub(super) fn is_gigaam_quiet_latin_hallucination(
    gigaam_is_v4: bool,
    language: &str,
    rms_raw: f32,
    ctc_used: bool,
    ctc_conf_min: f32,
    text: &str,
) -> bool {
    const QUIET_HALLUCINATION_RMS: f32 = 0.004;
    const QUIET_MULTI_LATIN_RMS: f32 = 0.015;
    // Порог калиброван по замеру на стереозаписях с GigaAM-v4 + CTC:
    // ложные одиночные Okay./Yeah. на шуме и обрывках эха держат conf 0.49–0.57.
    const LATIN_FILLER_CTC_CONF: f32 = 0.65;
    if !gigaam_is_v4 || language.eq_ignore_ascii_case("en") {
        return false;
    }
    let trimmed = text.trim();
    let word_count = trimmed.split_whitespace().count();
    if trimmed.is_empty() || word_count > 6 {
        return false;
    }
    let mut has_ascii_alpha = false;
    for ch in trimmed.chars() {
        if ch.is_ascii_alphabetic() {
            has_ascii_alpha = true;
        } else if ch.is_alphabetic() {
            return false;
        }
    }
    if !has_ascii_alpha {
        return false;
    }
    if word_count > 1 {
        return rms_raw < QUIET_MULTI_LATIN_RMS
            && (!ctc_used || ctc_conf_min < confidence_threshold() as f32);
    }
    let token = trimmed.trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
    // Английская голова v4 пишет вздохи и междометия латиницей с высокой conf CTC — отсеваем без порогов.
    if [
        "mm-hmm", "uh-huh", "mhm", "hmm", "oh", "ohh", "ooh", "ah", "ahh", "huh",
    ]
    .iter()
    .any(|f| token.eq_ignore_ascii_case(f))
    {
        return true;
    }
    if ["okay", "yeah"]
        .iter()
        .any(|f| token.eq_ignore_ascii_case(f))
        && ctc_used
        && ctc_conf_min < LATIN_FILLER_CTC_CONF
    {
        return true;
    }
    rms_raw < QUIET_HALLUCINATION_RMS && (!ctc_used || ctc_conf_min < confidence_threshold() as f32)
}
