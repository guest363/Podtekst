use std::time::Instant;

use super::super::super::diag::{asr_loop_metrics, metrics_look_like_loop};
use super::super::perf;
use super::ctc::run_ctc_mel;
use super::finish::{finish_segment, ChannelSink, SegmentModels};
use super::run::{rnnt_infer_error, whisper_infer_error, ASR_PARALLEL_BATCH};
use super::segment::{next_whisper_segment, prepare_segment};
use super::AsrModels;

pub(super) struct ChannelInputs<'a> {
    pub(super) ch: usize,
    pub(super) label: &'a str,
    pub(super) spans: &'a [(f64, f64)],
    pub(super) samples: &'a [f32],
    pub(super) vad_probs: Option<&'a [f32]>,
}

pub(super) fn transcribe_channel_parallel(
    sink: &mut ChannelSink<'_>,
    models: &mut AsrModels<'_>,
    channel: &ChannelInputs<'_>,
) -> Result<(), String> {
    let opts = sink.opts;
    for raw_batch in channel.spans.chunks(ASR_PARALLEL_BATCH) {
        let mut batch = Vec::with_capacity(raw_batch.len());
        let g = models.gigaam.as_ref().ok_or("нет GigaAM-модели")?;
        for &(s, e) in raw_batch {
            if let Some(prep) = prepare_segment(
                *sink.seg_index,
                channel.ch,
                channel.label,
                (s, e),
                channel.samples,
                channel.vad_probs,
                Some(g),
            )? {
                batch.push(prep);
            }
            *sink.seg_index += 1;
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
                sink,
                seg,
                text,
                infer_ms,
                Some(stats),
                Some(ctc_res),
                SegmentModels {
                    gigaam: models.gigaam.as_mut(),
                    ctc: models.ctc.as_mut(),
                },
            );
        }
    }
    Ok(())
}

pub(super) fn transcribe_channel_gigaam(
    sink: &mut ChannelSink<'_>,
    models: &mut AsrModels<'_>,
    channel: &ChannelInputs<'_>,
) -> Result<(), String> {
    for &(s, e) in channel.spans.iter() {
        let g = models.gigaam.as_ref().ok_or("нет GigaAM-модели")?;
        let Some(prep) = prepare_segment(
            *sink.seg_index,
            channel.ch,
            channel.label,
            (s, e),
            channel.samples,
            channel.vad_probs,
            Some(g),
        )?
        else {
            *sink.seg_index += 1;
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
                .transcribe_mel_penalized(prep.mel.as_deref().unwrap_or(&[]), prep.blank_penalty)
                .map_err(|error| rnnt_infer_error(*sink.seg_index, prep.mel_frames, &error))?
        };
        let infer_ms = infer_started.elapsed().as_millis() as u64;
        let decode_stats = models.gigaam.as_ref().map(|model| model.last_stats());
        finish_segment(
            sink,
            &prep,
            text,
            infer_ms,
            decode_stats,
            None,
            SegmentModels {
                gigaam: models.gigaam.as_mut(),
                ctc: models.ctc.as_mut(),
            },
        );
        *sink.seg_index += 1;
    }
    Ok(())
}

pub(super) fn transcribe_channel_whisper(
    sink: &mut ChannelSink<'_>,
    models: &mut AsrModels<'_>,
    channel: &ChannelInputs<'_>,
    whisper_prompt: Option<&str>,
) -> Result<(), String> {
    let opts = sink.opts;
    let spans = channel.spans;
    let mut cursor = 0usize;
    if let Some(mut cur) = next_whisper_segment(
        spans,
        &mut cursor,
        sink.seg_index,
        channel.ch,
        channel.label,
        channel.samples,
        channel.vad_probs,
    )? {
        let whisper = models.whisper.as_mut().ok_or("нет Whisper-модели")?;
        let mut cur_enc = whisper
            .encode_segment(cur.chunk_buf.as_ref())
            .map_err(|error| whisper_infer_error(cur.seg_index, cur.mel_frames, &error))?;
        loop {
            let next = next_whisper_segment(
                spans,
                &mut cursor,
                sink.seg_index,
                channel.ch,
                channel.label,
                channel.samples,
                channel.vad_probs,
            )?;
            perf::add_ms("asr_whisper_enc", cur_enc.enc_ms);
            let (next_enc_res, first_res) = if let Some(next) = &next {
                whisper.encode_and_decode(
                    next.chunk_buf.as_ref(),
                    &cur_enc,
                    &opts.language,
                    whisper_prompt,
                )
            } else {
                (
                    Err(String::new()),
                    whisper.decode_encoded(&cur_enc, &opts.language, whisper_prompt),
                )
            };
            let first = first_res
                .map_err(|error| whisper_infer_error(cur.seg_index, cur.mel_frames, &error))?;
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
                    .map_err(|error| whisper_infer_error(cur.seg_index, cur.mel_frames, &error))?;
                let retry_stats = whisper.last_stats();
                perf::add_ms("asr_whisper_dec", retry_stats.dec_ms);
                perf::add_whisper_steps(retry_stats.steps);
                dec_ms += retry_stats.dec_ms;
                retried
            } else {
                first
            };
            let text = clean_whisper_text(&text);
            let infer_ms = (cur_enc.enc_ms + dec_ms).round() as u64;
            finish_segment(
                sink,
                &cur,
                text,
                infer_ms,
                None,
                None,
                SegmentModels {
                    gigaam: None,
                    ctc: None,
                },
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
    Ok(())
}

const WHISPER_EXACT_HALLUCINATIONS: &[&str] = &[
    "продолжение следует",
    "субтитры создавал dimatorzok",
    "субтитры сделал dimatorzok",
    "субтитры подготовил",
    "редактор субтитров",
    "спасибо за просмотр",
    "подписывайтесь на канал",
    "ставьте лайки",
    "thanks for watching",
    "thank you for watching",
    "please subscribe",
    "subtitles by",
    "amara.org",
];

fn normalize_whisper_phrase(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
        .replace('ё', "е")
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_string()
}

fn split_sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0usize;
    for (idx, ch) in text.char_indices() {
        if matches!(ch, '.' | '!' | '?' | '…') {
            let end = idx + ch.len_utf8();
            let part = text[start..end].trim();
            if !part.is_empty() {
                out.push(part);
            }
            start = end;
        }
    }
    let tail = text[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

pub(super) fn clean_whisper_text(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let sentences = split_sentences(trimmed);
    let mut collapsed = Vec::with_capacity(sentences.len());
    let mut i = 0usize;
    while i < sentences.len() {
        let key = normalize_whisper_phrase(sentences[i]);
        let mut j = i + 1;
        while !key.is_empty()
            && j < sentences.len()
            && normalize_whisper_phrase(sentences[j]) == key
        {
            j += 1;
        }
        let run = j - i;
        let words = key.split_whitespace().count();
        // Схлопываем явные повторы предложений Whisper, не трогая короткое двойное «Да. Да.».
        if run >= 3 && (words >= 2 || run >= 4) {
            collapsed.push(sentences[i]);
        } else {
            collapsed.extend_from_slice(&sentences[i..j]);
        }
        i = j;
    }
    let joined = collapsed.join(" ");
    let whole = normalize_whisper_phrase(&joined);
    if WHISPER_EXACT_HALLUCINATIONS.contains(&whole.as_str()) {
        return String::new();
    }
    joined
}
