use std::borrow::Cow;
use std::collections::HashMap;
use std::time::Instant;

use mr_ml::dictionary::Dictionary;
use mr_ml::hotwords::confidence_threshold;
use mr_ml::onnx::ctc::{align_to_reference_timed, GigaCTC, TimedCtcHypothesis};
use mr_ml::onnx::rnnt::{DecodeStats, GigaAM};
use mr_ml::onnx::whisper::Whisper;

use super::super::diag::{
    asr_loop_metrics, mel_stats, metrics_look_like_loop, percentile, stage_begin, stage_end,
};
use super::super::diarize;
use super::super::perf;
use super::super::{TranscribeOptions, Utterance, WordConf};
use super::quiet_blank_penalty;

pub(super) struct AsrModels<'a> {
    pub(super) gigaam: &'a mut Option<GigaAM>,
    pub(super) ctc: &'a mut Option<GigaCTC>,
    pub(super) whisper: &'a mut Option<Whisper>,
}

fn parse_bool_flag(spec: &str) -> Option<bool> {
    let trimmed = spec.trim();
    if trimmed == "1" || trimmed.eq_ignore_ascii_case("true") || trimmed.eq_ignore_ascii_case("on")
    {
        Some(true)
    } else if trimmed == "0"
        || trimmed.eq_ignore_ascii_case("false")
        || trimmed.eq_ignore_ascii_case("off")
    {
        Some(false)
    } else {
        None
    }
}

fn default_asr_parallel(logical_cpus: usize) -> bool {
    logical_cpus >= 6
}

fn asr_parallel_enabled() -> bool {
    if std::env::var("MR_DIAR_BENCH").as_deref() == Ok("1") {
        if let Ok(spec) = std::env::var("MR_ASR_PARALLEL") {
            if let Some(flag) = parse_bool_flag(&spec) {
                return flag;
            }
        }
    }
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
    default_asr_parallel(cpus)
}

const ASR_PARALLEL_BATCH: usize = 32;

struct SegmentPrep<'a> {
    seg_index: usize,
    ch: usize,
    label: &'a str,
    a: f64,
    b: f64,
    chunk_buf: Cow<'a, [f32]>,
    rms_raw: f32,
    rms: f32,
    mel: Option<Vec<Vec<f32>>>,
    mel_frames: usize,
    gigaam_is_v4: bool,
    blank_penalty: f32,
}

fn prepare_segment<'a>(
    seg_index: usize,
    ch: usize,
    label: &'a str,
    (s, e): (f64, f64),
    samples: &'a [f32],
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
        chunk_buf,
        rms_raw,
        rms,
        mel,
        mel_frames,
        gigaam_is_v4,
        blank_penalty,
    }))
}

#[allow(clippy::too_many_arguments)]
fn finish_segment(
    prep: &SegmentPrep<'_>,
    text: String,
    infer_ms: u64,
    decode_stats: Option<DecodeStats>,
    precomputed_ctc: Option<Result<TimedCtcHypothesis, String>>,
    ctc_model: Option<&mut GigaCTC>,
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
    // Зацикленный вывод жадного декодера на шуме — не речь.
    if !final_text.is_empty() && !looped {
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
    } else {
        drop(precomputed_ctc);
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

pub(super) fn run(
    channel_grouped: &HashMap<usize, Vec<(f64, f64)>>,
    channel_samples: &HashMap<usize, Vec<f32>>,
    chan_list: &[(usize, String)],
    opts: &TranscribeOptions,
    use_gigaam: bool,
    models: AsrModels<'_>,
    on_event: &dyn Fn(u8, &str),
) -> Result<(HashMap<usize, Vec<Utterance>>, bool), String> {
    let asr_parallel = asr_parallel_enabled();
    let total_segs: usize = channel_grouped.values().map(|v| v.len()).sum();
    let mut done_segs = 0usize;
    let mut seg_index = 0usize;
    let mut ctc_used_any = false;
    let mut channel_utts: HashMap<usize, Vec<Utterance>> = HashMap::new();
    let ctc_available = use_gigaam && opts.ctc_enabled && models.ctc.is_some();
    let dictionary = Dictionary::new(&opts.hotwords);
    let whisper_prompt = (!use_gigaam)
        .then(|| whisper_hotword_prompt(&opts.hotwords))
        .flatten();
    let mut dictionary_utts = 0usize;
    let mut dictionary_words = 0usize;
    if !ctc_available && total_segs > 0 {
        log::info!(
            target: "asr",
            gigaam = use_gigaam,
            ctc_enabled = opts.ctc_enabled,
            ctc_loaded = models.ctc.is_some();
            "ev=asr.word_timestamps_unavailable"
        );
    }
    let asr_stage = Instant::now();
    let _perf = perf::stage("asr");
    stage_begin("asr");
    let parallel_ctc = asr_parallel
        && use_gigaam
        && opts.ctc_enabled
        && models.ctc.is_some()
        && models.gigaam.is_some();
    for (ch, label) in chan_list.iter() {
        let samples = &channel_samples[ch];
        let mut utts = vec![];
        if parallel_ctc {
            for raw_batch in channel_grouped[ch].chunks(ASR_PARALLEL_BATCH) {
                let mut batch = Vec::with_capacity(raw_batch.len());
                let g = models.gigaam.as_ref().ok_or("нет GigaAM-модели")?;
                for &(s, e) in raw_batch {
                    if let Some(prep) =
                        prepare_segment(seg_index, *ch, label, (s, e), samples, Some(g))?
                    {
                        batch.push(prep);
                    }
                    seg_index += 1;
                }
                if batch.is_empty() {
                    continue;
                }
                let perf_ctx = perf::context();
                let (rnnt_results, ctc_results) = std::thread::scope(|scope| {
                    let ctc_ref = models.ctc.as_mut().expect("ctc_is_some");
                    let gigaam_ref = models.gigaam.as_mut().expect("gigaam_is_some");
                    let batch_ref = &batch;
                    // Непрерывный батч без барьера на каждом сегменте не даёт быстрому
                    // CTC простаивать в ожидании RNNT и наоборот.
                    let ctc_handle = scope.spawn(move || {
                        let _perf_guard = perf::enter(perf_ctx);
                        let _perf_ctc = perf::stage("asr_ctc");
                        let mut out = Vec::with_capacity(batch_ref.len());
                        for seg in batch_ref {
                            out.push(run_ctc_mel(
                                ctc_ref,
                                seg.mel.as_deref().unwrap_or(&[]),
                                seg.chunk_buf.as_ref(),
                                seg.gigaam_is_v4,
                                &opts.hotwords,
                            ));
                        }
                        out
                    });
                    let rnnt_results = {
                        let _perf_rnnt = perf::stage("asr_rnnt");
                        let mut out = Vec::with_capacity(batch_ref.len());
                        for seg in batch_ref {
                            let infer_started = Instant::now();
                            let res = gigaam_ref
                                .transcribe_mel_penalized(
                                    seg.mel.as_deref().unwrap_or(&[]),
                                    seg.blank_penalty,
                                )
                                .map(|text| {
                                    (
                                        text,
                                        gigaam_ref.last_stats(),
                                        infer_started.elapsed().as_millis() as u64,
                                    )
                                });
                            let failed = res.is_err();
                            out.push(res);
                            if failed {
                                break;
                            }
                        }
                        out
                    };
                    let ctc_results = ctc_handle
                        .join()
                        .map_err(|_| "CTC: поток распознавания упал".to_string());
                    (rnnt_results, ctc_results)
                });
                let ctc_results = ctc_results?;
                for (seg, (rnnt_res, ctc_res)) in
                    batch.iter().zip(rnnt_results.into_iter().zip(ctc_results))
                {
                    let (text, stats, infer_ms) = rnnt_res
                        .map_err(|error| rnnt_infer_error(seg.seg_index, seg.mel_frames, &error))?;
                    finish_segment(
                        seg,
                        text,
                        infer_ms,
                        Some(stats),
                        Some(ctc_res),
                        None,
                        true,
                        opts,
                        &dictionary,
                        total_segs,
                        &mut done_segs,
                        &mut ctc_used_any,
                        &mut dictionary_utts,
                        &mut dictionary_words,
                        &mut utts,
                        on_event,
                    );
                }
            }
        } else if use_gigaam {
            for &(s, e) in channel_grouped[ch].iter() {
                let g = models.gigaam.as_ref().ok_or("нет GigaAM-модели")?;
                let Some(prep) = prepare_segment(seg_index, *ch, label, (s, e), samples, Some(g))?
                else {
                    seg_index += 1;
                    continue;
                };
                let infer_started = Instant::now();
                let text = {
                    // Тихая речь: жадный RNNT предпочитает blank и теряет слова.
                    // Штраф включаем только для коротких фрагментов с речевой
                    // громкостью: на длинном шуме и почти-тишине он заставляет
                    // декодер выдумывать повторяющийся текст.
                    let _perf_rnnt = perf::stage("asr_rnnt");
                    models
                        .gigaam
                        .as_mut()
                        .ok_or("нет GigaAM-модели")?
                        .transcribe_mel_penalized(
                            prep.mel.as_deref().unwrap_or(&[]),
                            prep.blank_penalty,
                        )
                        .map_err(|error| rnnt_infer_error(seg_index, prep.mel_frames, &error))?
                };
                let infer_ms = infer_started.elapsed().as_millis() as u64;
                let decode_stats = models.gigaam.as_ref().map(|model| model.last_stats());
                finish_segment(
                    &prep,
                    text,
                    infer_ms,
                    decode_stats,
                    None,
                    models.ctc.as_mut(),
                    true,
                    opts,
                    &dictionary,
                    total_segs,
                    &mut done_segs,
                    &mut ctc_used_any,
                    &mut dictionary_utts,
                    &mut dictionary_words,
                    &mut utts,
                    on_event,
                );
                seg_index += 1;
            }
        } else {
            let mut ready = Vec::with_capacity(channel_grouped[ch].len());
            for &(s, e) in channel_grouped[ch].iter() {
                if let Some(prep) = prepare_segment(seg_index, *ch, label, (s, e), samples, None)? {
                    ready.push(prep);
                }
                seg_index += 1;
            }
            if !ready.is_empty() {
                let whisper = models.whisper.as_mut().ok_or("нет Whisper-модели")?;
                let mut cur_enc = whisper
                    .encode_segment(ready[0].chunk_buf.as_ref())
                    .map_err(|error| {
                        whisper_infer_error(ready[0].seg_index, ready[0].mel_frames, &error)
                    })?;
                for idx in 0..ready.len() {
                    let cur = &ready[idx];
                    perf::add_ms("asr_whisper_enc", cur_enc.enc_ms);
                    let (next_enc_res, first_res) = if idx + 1 < ready.len() {
                        whisper.encode_and_decode(
                            ready[idx + 1].chunk_buf.as_ref(),
                            &cur_enc,
                            &opts.language,
                            whisper_prompt.as_deref(),
                        )
                    } else {
                        (
                            Err(String::new()),
                            whisper.decode_encoded(
                                &cur_enc,
                                &opts.language,
                                whisper_prompt.as_deref(),
                            ),
                        )
                    };
                    let first = first_res.map_err(|error| {
                        whisper_infer_error(cur.seg_index, cur.mel_frames, &error)
                    })?;
                    let stats = whisper.last_stats();
                    perf::add_ms("asr_whisper_dec", stats.dec_ms);
                    perf::add_whisper_steps(stats.steps);
                    let mut dec_ms = stats.dec_ms;

                    let norm = first.split_whitespace().collect::<Vec<_>>().join(" ");
                    let text = if whisper_prompt.is_some()
                        && metrics_look_like_loop(asr_loop_metrics(&norm))
                    {
                        log::warn!(
                            target: "asr",
                            i = cur.seg_index;
                            "ev=asr.whisper_prompt_loop_retry"
                        );
                        // Состояния энкодера уже в памяти — повтор без подсказки обходит перекодирование.
                        let retried = whisper
                            .decode_encoded(&cur_enc, &opts.language, None)
                            .map_err(|error| {
                                whisper_infer_error(cur.seg_index, cur.mel_frames, &error)
                            })?;
                        let retry_stats = whisper.last_stats();
                        perf::add_ms("asr_whisper_dec", retry_stats.dec_ms);
                        perf::add_whisper_steps(retry_stats.steps);
                        dec_ms += retry_stats.dec_ms;
                        retried
                    } else {
                        first
                    };
                    let infer_ms = (cur_enc.enc_ms + dec_ms).round() as u64;
                    finish_segment(
                        cur,
                        text,
                        infer_ms,
                        None,
                        None,
                        None,
                        false,
                        opts,
                        &dictionary,
                        total_segs,
                        &mut done_segs,
                        &mut ctc_used_any,
                        &mut dictionary_utts,
                        &mut dictionary_words,
                        &mut utts,
                        on_event,
                    );
                    if idx + 1 < ready.len() {
                        let next = &ready[idx + 1];
                        cur_enc = next_enc_res.map_err(|error| {
                            whisper_infer_error(next.seg_index, next.mel_frames, &error)
                        })?;
                    }
                }
            }
        }
        diarize::move_boundary_words(&mut utts);
        channel_utts.insert(*ch, utts);
    }
    stage_end("asr", asr_stage);
    if dictionary.alias_count() > 0 {
        log::debug!(
            target: "asr",
            aliases = dictionary.alias_count(),
            terms = dictionary.term_count(),
            utts = dictionary_utts,
            words = dictionary_words;
            "ev=asr.dict"
        );
    }

    Ok((channel_utts, ctc_used_any))
}

#[derive(Default)]
struct CtcOutcome {
    applied: usize,
    skipped: usize,
    changed: usize,
    hyp_chars: usize,
    conf_min: f32,
    words: Vec<WordConf>,
    used: bool,
}

fn rnnt_infer_error(seg_index: usize, mel_frames: usize, error: &str) -> String {
    log::error!(
        target: "asr",
        i = seg_index,
        model = "gigaam-v4-rnnt-int8",
        mel_frames = mel_frames,
        error = error;
        "ev=asr.infer_error"
    );
    format!("GigaAM: {error}")
}

fn run_ctc_mel(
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

fn apply_ctc_result(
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

fn normalize_asr_chunk(raw_chunk: &[f32]) -> (Cow<'_, [f32]>, f32) {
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

fn whisper_infer_error(seg_index: usize, mel_frames: usize, error: &str) -> String {
    log::error!(
        target: "asr",
        i = seg_index,
        model = "whisper-large-v3-turbo-q",
        mel_frames = mel_frames,
        error = error;
        "ev=asr.infer_error"
    );
    format!("Whisper: {error}")
}

fn whisper_hotword_prompt(hotwords: &[String]) -> Option<String> {
    let mut terms = Vec::new();
    for entry in mr_ml::hotwords::parse_hotwords(hotwords) {
        if !terms.contains(&entry.to_display) {
            terms.push(entry.to_display);
        }
    }
    if terms.is_empty() {
        return None;
    }
    let joined = terms.join(", ");
    // ЗАЧЕМ: незакрытая фраза без точки провоцирует greedy Whisper достраивать зацикленный хвост.
    Some(if joined.ends_with(['.', '!', '?']) {
        joined
    } else {
        format!("{joined}.")
    })
}

fn apply_dictionary(dictionary: &Dictionary, ctc_used: bool, text: &mut String) -> usize {
    if ctc_used {
        0
    } else {
        dictionary.apply(text)
    }
}

fn is_gigaam_quiet_latin_hallucination(
    gigaam_is_v4: bool,
    language: &str,
    rms_raw: f32,
    ctc_used: bool,
    ctc_conf_min: f32,
    text: &str,
) -> bool {
    const QUIET_HALLUCINATION_RMS: f32 = 0.004;
    // Порог калиброван по замеру на стереозаписях с GigaAM-v4 + CTC:
    // ложные одиночные Okay./Yeah. на шуме и обрывках эха держат conf 0.49–0.57.
    const LATIN_FILLER_CTC_CONF: f32 = 0.65;
    if !gigaam_is_v4 || language.eq_ignore_ascii_case("en") {
        return false;
    }
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.split_whitespace().count() != 1 {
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
    let token = trimmed.trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
    if ["mm-hmm", "uh-huh", "mhm", "hmm"]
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dictionary_is_skipped_after_ctc_and_applied_otherwise() {
        let dictionary = Dictionary::new(&["мерши => merge".to_string()]);
        let mut text = "мерши".to_string();
        assert_eq!(apply_dictionary(&dictionary, true, &mut text), 0);
        assert_eq!(text, "мерши");
        assert_eq!(apply_dictionary(&dictionary, false, &mut text), 1);
        assert_eq!(text, "merge");
    }

    #[test]
    fn normalize_lifts_quiet_speech_past_transient_click() {
        let mut samples = vec![0.0f32; 32_000];
        for (i, sample) in samples.iter_mut().enumerate() {
            *sample = 0.015 * (std::f32::consts::TAU * 440.0 * i as f32 / 16_000.0).sin();
        }
        samples[100] = 0.5;
        let (chunk, _) = normalize_asr_chunk(&samples);
        let speech_rms = (chunk[16_000..].iter().map(|x| x * x).sum::<f32>() / 16_000.0f32).sqrt();
        assert!(speech_rms >= 0.08, "speech_rms={speech_rms}");
        assert!(chunk.iter().all(|x| x.is_finite() && x.abs() <= 1.0));
    }

    #[test]
    fn whisper_hotword_prompt_keeps_canonical_terms_once() {
        let prompt = whisper_hotword_prompt(&[
            "гк => ГПК РФ".to_string(),
            "СК РФ".to_string(),
            "ск => СК РФ".to_string(),
        ]);
        assert_eq!(prompt.as_deref(), Some("ГПК РФ, СК РФ."));
        assert_eq!(whisper_hotword_prompt(&[]), None);
    }

    #[test]
    fn gigaam_v4_quiet_latin_hallucination_guard_preserves_real_speech() {
        assert!(is_gigaam_quiet_latin_hallucination(
            true, "auto", 0.001, false, 0.0, "Okay."
        ));
        assert!(is_gigaam_quiet_latin_hallucination(
            true, "auto", 0.002, true, 0.40, "Okay."
        ));
        assert!(is_gigaam_quiet_latin_hallucination(
            true, "auto", 0.0075, true, 0.565, "Okay."
        ));
        assert!(is_gigaam_quiet_latin_hallucination(
            true, "auto", 0.030, true, 0.493, "Yeah."
        ));
        assert!(is_gigaam_quiet_latin_hallucination(
            true, "ru", 0.019, true, 0.681, "Mm-hmm."
        ));
        assert!(!is_gigaam_quiet_latin_hallucination(
            true, "en", 0.019, true, 0.681, "Mm-hmm."
        ));
        assert!(!is_gigaam_quiet_latin_hallucination(
            true, "auto", 0.002, true, 0.75, "Okay."
        ));
        assert!(!is_gigaam_quiet_latin_hallucination(
            true, "auto", 0.01, false, 0.0, "Okay."
        ));
        assert!(!is_gigaam_quiet_latin_hallucination(
            true, "auto", 0.030, true, 0.918, "No."
        ));
        assert!(!is_gigaam_quiet_latin_hallucination(
            true, "auto", 0.001, false, 0.0, "Да."
        ));
        assert!(!is_gigaam_quiet_latin_hallucination(
            false, "auto", 0.001, false, 0.0, "Okay."
        ));
        assert!(!is_gigaam_quiet_latin_hallucination(
            true,
            "auto",
            0.001,
            false,
            0.0,
            "Okay тест"
        ));
    }

    #[test]
    fn normalize_keeps_quiet_noise_floor_unamplified() {
        let noise = vec![5e-5f32; 16_000];
        let (chunk, rms) = normalize_asr_chunk(&noise);
        assert!(matches!(chunk, Cow::Borrowed(_)));
        assert!((rms - 5e-5).abs() < 1e-6);
    }

    #[test]
    fn bool_flag_parses_valid_tokens_and_rejects_unknown() {
        for raw in ["1", "true", "TRUE", " on ", "On"] {
            assert_eq!(parse_bool_flag(raw), Some(true), "{raw}");
        }
        for raw in ["0", "false", "FALSE", " off ", "Off"] {
            assert_eq!(parse_bool_flag(raw), Some(false), "{raw}");
        }
        for raw in ["", "  ", "yes", "no", "2", "maybe"] {
            assert_eq!(parse_bool_flag(raw), None, "{raw}");
        }
    }

    #[test]
    fn default_asr_parallel_matches_platform_and_cpu_threshold() {
        let expected_6 = true;
        assert!(!default_asr_parallel(1));
        assert!(!default_asr_parallel(4));
        assert!(!default_asr_parallel(5));
        assert_eq!(default_asr_parallel(6), expected_6);
        assert_eq!(default_asr_parallel(16), expected_6);
    }
}
