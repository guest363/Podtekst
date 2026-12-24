use std::collections::HashMap;
use std::time::Instant;

use mr_ml::dictionary::Dictionary;

use super::super::super::diag::{asr_loop_metrics, metrics_look_like_loop, stage_begin, stage_end};
use super::super::super::diarize;
use super::super::super::perf;
use super::super::super::{TranscribeOptions, Utterance};
use super::ctc::run_ctc_mel;
use super::finish::finish_segment;
use super::segment::{next_whisper_segment, prepare_segment};
use super::AsrModels;
pub(super) fn parse_bool_flag(spec: &str) -> Option<bool> {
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

#[allow(clippy::too_many_arguments)]
pub fn run(
    channel_grouped: &HashMap<usize, Vec<(f64, f64)>>,
    channel_samples: &HashMap<usize, Vec<f32>>,
    channel_vad: &HashMap<usize, Vec<f32>>,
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
        let vad_probs = channel_vad.get(ch).map(Vec::as_slice);
        let mut utts = vec![];
        if parallel_ctc {
            for raw_batch in channel_grouped[ch].chunks(ASR_PARALLEL_BATCH) {
                let mut batch = Vec::with_capacity(raw_batch.len());
                let g = models.gigaam.as_ref().ok_or("нет GigaAM-модели")?;
                for &(s, e) in raw_batch {
                    if let Some(prep) =
                        prepare_segment(seg_index, *ch, label, (s, e), samples, vad_probs, Some(g))?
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
                        models.gigaam.as_mut(),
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
                }
            }
        } else if use_gigaam {
            for &(s, e) in channel_grouped[ch].iter() {
                let g = models.gigaam.as_ref().ok_or("нет GigaAM-модели")?;
                let Some(prep) =
                    prepare_segment(seg_index, *ch, label, (s, e), samples, vad_probs, Some(g))?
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
                    models.gigaam.as_mut(),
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
            let spans = &channel_grouped[ch];
            let mut cursor = 0usize;
            if let Some(mut cur) = next_whisper_segment(
                spans,
                &mut cursor,
                &mut seg_index,
                *ch,
                label,
                samples,
                vad_probs,
            )? {
                let whisper = models.whisper.as_mut().ok_or("нет Whisper-модели")?;
                let mut cur_enc = whisper
                    .encode_segment(cur.chunk_buf.as_ref())
                    .map_err(|error| whisper_infer_error(cur.seg_index, cur.mel_frames, &error))?;
                loop {
                    let next = next_whisper_segment(
                        spans,
                        &mut cursor,
                        &mut seg_index,
                        *ch,
                        label,
                        samples,
                        vad_probs,
                    )?;
                    perf::add_ms("asr_whisper_enc", cur_enc.enc_ms);
                    let (next_enc_res, first_res) = if let Some(next) = &next {
                        whisper.encode_and_decode(
                            next.chunk_buf.as_ref(),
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
                        &cur,
                        text,
                        infer_ms,
                        None,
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
                    match next {
                        Some(next) => {
                            cur_enc = next_enc_res.map_err(|error| {
                                whisper_infer_error(next.seg_index, next.mel_frames, &error)
                            })?;
                            cur = next;
                        }
                        None => break,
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
pub(super) fn whisper_hotword_prompt(hotwords: &[String]) -> Option<String> {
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
