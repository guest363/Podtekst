use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use mr_audio::decode::{decode_to_channels_16k_auto, is_video_path};
use mr_ml::hotwords::{confidence_threshold, sanitize_effective_hotwords};

use super::artifacts::{write_run_manifest, write_transcript_doc};
use super::asr_engine::{pick_asr_engine, AsrEngine};
use super::channel_mix;
use super::diag::{audio_stats, stage_begin, stage_end, AudioStats};
use super::document::{unique_speech_sec, Meta, Stats, TranscriptDoc};
use super::events;
use super::memory;
use super::models::{self, ModelsGuard};
use super::perf;
use super::report;
use super::{TranscribeOptions, TranscribeReport};

mod asr;
mod geometry;
mod level;
mod speakers;
mod vad;

// 20 с: FLEURS WER 5.31 -> 4.97%, VoxConverse DER 0.290 -> 0.237,
// synth-встречи WER 5.86 -> 5.37%.
const MAX_SEGMENT_SEC: f32 = 20.0;
const SEGMENT_GAP_SEC: f32 = 0.25;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct OverlapFlags {
    decode: bool,
    diar: bool,
}

fn parse_pipe_overlap(spec: &str) -> Option<OverlapFlags> {
    let trimmed = spec.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed == "0"
        || trimmed.eq_ignore_ascii_case("off")
        || trimmed.eq_ignore_ascii_case("false")
        || trimmed.eq_ignore_ascii_case("none")
    {
        return Some(OverlapFlags {
            decode: false,
            diar: false,
        });
    }
    if trimmed == "1"
        || trimmed.eq_ignore_ascii_case("all")
        || trimmed.eq_ignore_ascii_case("true")
        || trimmed.eq_ignore_ascii_case("on")
    {
        return Some(OverlapFlags {
            decode: true,
            diar: true,
        });
    }
    let mut flags = OverlapFlags::default();
    for token in trimmed.split(',') {
        match token.trim().to_ascii_lowercase().as_str() {
            "decode" => flags.decode = true,
            "diar" => flags.diar = true,
            _ => return None,
        }
    }
    Some(flags)
}

fn default_pipe_overlap(logical_cpus: usize) -> OverlapFlags {
    let enable = logical_cpus >= 4;
    OverlapFlags {
        decode: enable,
        diar: enable,
    }
}

fn pipe_overlap_flags() -> OverlapFlags {
    if std::env::var("MR_DIAR_BENCH").as_deref() == Ok("1") {
        if let Ok(spec) = std::env::var("MR_PIPE_OVERLAP") {
            if let Some(flags) = parse_pipe_overlap(&spec) {
                return flags;
            }
        }
    }
    let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
    default_pipe_overlap(cpus)
}

pub(super) fn quiet_blank_penalty(duration_sec: f64, rms: f32) -> f32 {
    if duration_sec <= 4.0 && (0.0015..0.015).contains(&rms) {
        2.0
    } else {
        0.0
    }
}

pub fn transcribe_file(
    audio_path: &Path,
    opts: &TranscribeOptions,
    on_event: &dyn Fn(u8, &str),
) -> Result<TranscribeReport, String> {
    let _run_id = crate::logging::begin_run();
    let started = Instant::now();
    log::info!(
        target: "run",
        file = crate::logging::file_token(audio_path),
        engine = opts.engine.clone(),
        language = opts.language.clone(),
        min_spk = opts.min_speakers,
        max_spk = opts.max_speakers,
        hotwords_n = opts.hotwords.len(),
        ctc = opts.ctc_enabled,
        commit = option_env!("PODTEKST_GIT_COMMIT").unwrap_or("unknown"),
        dirty = option_env!("PODTEKST_GIT_DIRTY").unwrap_or("unknown");
        "ev=run.start"
    );
    let result = super::experiment::initialize().and_then(|experiment| {
        experiment.record();
        transcribe_file_inner(audio_path, opts, on_event)
    });
    match &result {
        Ok(report) => {
            let json_bytes = std::fs::metadata(&report.json_path)
                .map(|meta| meta.len())
                .unwrap_or(0);
            log::info!(
                target: "run",
                utts = report.utterances,
                words = report.words,
                speakers_n = report.speakers.len(),
                speech_sec = report.speech_sec,
                elapsed_ms = started.elapsed().as_millis() as u64,
                json_bytes = json_bytes;
                "ev=run.done"
            );
        }
        Err(error) => {
            let stage = crate::logging::current_stage();
            log::error!(
                target: "run",
                error = error.clone(),
                elapsed_ms = started.elapsed().as_millis() as u64;
                "ev=run.error"
            );
            crate::logging::append_error(&serde_json::json!({
                "stage": stage,
                "error": error,
                "elapsed_ms": started.elapsed().as_millis() as u64,
            }));
        }
    }
    crate::logging::flush();
    crate::logging::end_run();
    result
}

fn transcribe_file_inner(
    audio_path: &Path,
    opts: &TranscribeOptions,
    on_event: &dyn Fn(u8, &str),
) -> Result<TranscribeReport, String> {
    // Калибровка не должна попадать в total_ms: её цена — свойство машины, не файла.
    let perf_started = perf::begin();
    // Предел по памяти, а не по часам: весь файл лежит в памяти f32 16 кГц,
    // поэтому отказ выдаём до декодирования, пока память ещё не занята.
    let info = memory::check(audio_path)?;
    if !info.is_some_and(|(dur, ch)| dur > 0.0 && ch > 0) && !mr_audio::has_audio_track(audio_path)
    {
        return Err("Файл не содержит аудиодорожки".to_string());
    }
    let initial_engine = pick_asr_engine(
        &opts.engine,
        &opts.language,
        AsrEngine::Gigaam.installed(),
        AsrEngine::Whisper.installed(),
    )?;
    let overlap = pipe_overlap_flags();
    // Видео: сначала извлекаем аудиодорожку (symphonia не берёт MKV/WebM/MOV/AVI).
    // Импортные видео не несут семантики «микрофон/система» — сводим их в моно.
    // Свои записи экрана хранят стерео-сплит и расшифровываются как аудио-записи.
    let video = is_video_path(audio_path);
    if video {
        on_event(1, "Извлекаю звук из видео…");
    }
    let PrepareResult {
        decoded,
        owned_frontend,
        vad_output,
        mut models,
        engine,
        mut engine_name,
    } = prepare_audio_models_and_vad(audio_path, opts, video, initial_engine, overlap, on_event)?;
    let DecodedAudio {
        duration_sec,
        channel_stats,
        source_channels,
        is_stereo,
        chan_list,
        speaker_method,
        channel_samples,
    } = decoded;
    let diarization_samples = borrow_frontend(&chan_list, &channel_samples, &owned_frontend);
    let channel_vad = vad_output.channel_vad;
    let channel_grouped = vad_output.channel_grouped;
    let echo = vad_output.echo;
    let use_gigaam = engine.uses_gigaam();
    let ((channel_utts, ctc_used_any), precomputed_segs) = if overlap.diar {
        let set = &mut *models;
        let diar_loaded = &mut set.diar_loaded;
        let embed = &mut set.embed;
        let segmentation = &mut set.segmentation;
        let perf_ctx = perf::context();
        let chan_list_ref = &chan_list;
        let channel_grouped_ref = &channel_grouped;
        let diarization_ref = &diarization_samples;
        let channel_vad_ref = &channel_vad;
        let (asr_res, precomputed) = std::thread::scope(|scope| {
            let seg_handle = scope.spawn(move || {
                let _perf_guard = perf::enter(perf_ctx);
                if !*diar_loaded {
                    let _p = perf::stage("diar_models");
                    models::ensure_diar_fields(diar_loaded, embed, segmentation);
                }
                let mut precomputed = HashMap::new();
                if embed.is_some() {
                    for (ch, _) in chan_list_ref {
                        if !channel_grouped_ref[ch].is_empty() {
                            let seg = speakers::run_channel_segmentation(
                                *ch,
                                &diarization_ref[ch],
                                channel_vad_ref.get(ch).map(Vec::as_slice),
                                segmentation.as_mut(),
                                None,
                            );
                            precomputed.insert(*ch, seg);
                        }
                    }
                    let total_vad_sec: f64 = channel_grouped_ref
                        .values()
                        .flatten()
                        .map(|(s, e)| (e - s).max(0.0))
                        .sum();
                    if total_vad_sec >= 10.0 {
                        if let Some(ext) = embed.as_mut() {
                            ext.prewarm_workers();
                        }
                    }
                }
                precomputed
            });
            let asr_res = asr::run(
                &channel_grouped,
                &channel_samples,
                &chan_list,
                opts,
                use_gigaam,
                asr::AsrModels {
                    gigaam: &mut set.gigaam,
                    ctc: &mut set.ctc,
                    whisper: &mut set.whisper,
                },
                on_event,
            );
            let precomputed = seg_handle.join().unwrap_or_default();
            (asr_res, precomputed)
        });
        (asr_res?, Some(precomputed))
    } else {
        let set = &mut *models;
        let asr_res = asr::run(
            &channel_grouped,
            &channel_samples,
            &chan_list,
            opts,
            use_gigaam,
            asr::AsrModels {
                gigaam: &mut set.gigaam,
                ctc: &mut set.ctc,
                whisper: &mut set.whisper,
            },
            on_event,
        )?;
        (asr_res, None)
    };
    let (mut speakers_info, mut merged, speakers) = speakers::run(speakers::Input {
        channel_samples: &channel_samples,
        frontend_samples: &diarization_samples,
        chan_list: &chan_list,
        channel_vad: &channel_vad,
        channel_utts,
        echo,
        models: &mut models,
        opts,
        is_stereo,
        on_event,
        precomputed_segs,
    });
    for utterance in &mut merged {
        utterance.channel = original_channel(utterance.channel, &source_channels);
    }
    for speaker in &mut speakers_info {
        speaker.channel = original_channel(speaker.channel, &source_channels);
        for sample in &mut speaker.samples {
            sample.channel = original_channel(sample.channel, &source_channels);
        }
    }
    let words = merged
        .iter()
        .map(|u| u.text.split_whitespace().count())
        .sum::<usize>();
    let speech_sec = unique_speech_sec(&merged);

    let stem = audio_path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "meeting".to_string());
    let out_dir = audio_path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from("."));
    let method = if is_stereo {
        "Микрофон и система (модели: VAD, GigaAM, векторы голосов)".to_string()
    } else {
        speaker_method.to_string() + " + разделение голосов"
    };
    if ctc_used_any {
        engine_name.push_str(" + CTC-уточнение");
    }
    let hotwords_applied = sanitize_effective_hotwords(&opts.hotwords);
    let speakers_info_json: Vec<serde_json::Value> =
        speakers_info.iter().map(report::speaker_to_json).collect();
    let diarized = merged.iter().any(|utterance| utterance.diarized);
    let meta = Meta {
        audio: audio_path
            .file_name()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_default(),
        is_video: video,
        duration: report::human_duration(duration_sec),
        engine: engine_name.clone(),
        speaker_method: method.clone(),
        speakers: speakers.clone(),
        speakers_info: speakers_info_json,
        hotwords_applied: hotwords_applied.clone(),
        confidence: ctc_used_any
            .then(|| serde_json::json!({"engine": "ctc", "threshold": confidence_threshold()})),
    };
    let doc = TranscriptDoc {
        schema: super::document::SCHEMA_VERSION,
        meta,
        stats: Stats {
            segments: merged.len(),
            words,
            speech_sec: (speech_sec * 10.0).round() / 10.0,
            diarized,
        },
        utterances: merged,
    };
    let meta_value =
        serde_json::to_value(&doc.meta).map_err(|e| format!("Метаданные расшифровки: {e}"))?;
    let md_path = out_dir.join(format!("{stem}.md"));
    let txt_path = out_dir.join(format!("{stem}.txt"));
    let json_path = out_dir.join(format!("{stem}.transcript.json"));
    // JSON — источник истины: пишем его первым, иначе при сбое на нём
    // остаются новые .md/.txt поверх старого JSON и трио расходится.
    write_transcript_doc(&json_path, &doc)?;
    if cfg!(debug_assertions) {
        let input_stats = AudioStats::combine(channel_stats.iter().copied());
        write_run_manifest(
            audio_path,
            opts,
            duration_sec,
            channel_stats.len(),
            input_stats,
            &engine_name,
        );
    }
    crate::fsutil::write_atomic(
        &md_path,
        report::build_markdown(&meta_value, &doc.utterances).as_bytes(),
    )
    .map_err(|e| e.to_string())?;
    crate::fsutil::write_atomic(&txt_path, report::build_text(&doc.utterances).as_bytes())
        .map_err(|e| e.to_string())?;
    report::record_stats(duration_sec);
    perf::set_results(
        doc.utterances.len(),
        words,
        speakers.len(),
        speech_sec,
        engine.id(),
        ctc_used_any,
    );
    if let Some(run) = perf_started {
        run.finish(&json_path);
    }
    Ok(TranscribeReport {
        md_path,
        txt_path,
        json_path,
        utterances: doc.utterances.len(),
        speakers,
        words,
        speech_sec,
        engine: engine_name.to_string(),
        speaker_method: method,
        duration_sec,
    })
}

fn original_channel(channel: Option<i32>, sources: &[Option<i32>]) -> Option<i32> {
    channel
        .and_then(|ch| usize::try_from(ch).ok())
        .and_then(|ch| sources.get(ch).copied().flatten())
}

struct DecodedAudio {
    duration_sec: f64,
    channel_stats: Vec<AudioStats>,
    source_channels: Vec<Option<i32>>,
    is_stereo: bool,
    chan_list: Vec<(usize, String)>,
    speaker_method: &'static str,
    channel_samples: HashMap<usize, Vec<f32>>,
}

struct PrepareResult {
    decoded: DecodedAudio,
    owned_frontend: HashMap<usize, Vec<f32>>,
    vad_output: vad::VadOutput,
    models: ModelsGuard,
    engine: AsrEngine,
    engine_name: String,
}

fn decode_and_prepare(
    audio_path: &Path,
    opts: &TranscribeOptions,
    video: bool,
    on_event: &dyn Fn(u8, &str),
) -> Result<DecodedAudio, String> {
    let decode_stage = Instant::now();
    let perf_decode = perf::stage("decode");
    stage_begin("decode");
    log::debug!(
        target: "audio",
        path = crate::logging::file_token(audio_path),
        bytes = std::fs::metadata(audio_path).map(|m| m.len()).unwrap_or(0);
        "ev=audio.read"
    );
    let decode_started = Instant::now();
    let channels = decode_to_channels_16k_auto(audio_path).map_err(|e| e.to_string())?;
    if channels.is_empty() || channels.iter().all(|c| c.is_empty()) {
        return Err("Файл не содержит аудиодорожки".to_string());
    }
    let duration_sec = channels.iter().map(|c| c.len()).max().unwrap_or(0) as f64 / 16000.0;
    let input_channels = channels.len();
    perf::set_audio(duration_sec, input_channels);
    let channel_stats: Vec<AudioStats> = if cfg!(debug_assertions) {
        channels.iter().map(|c| audio_stats(c)).collect()
    } else {
        Vec::new()
    };
    for (index, stats) in channel_stats.iter().enumerate() {
        log::debug!(
            target: "audio",
            ch = index as i64,
            samples = channels[index].len(),
            rms = stats.rms,
            peak = stats.peak,
            clip_pct = stats.clip_pct,
            silence_pct = stats.silence_pct,
            nan = stats.nan,
            inf = stats.inf;
            "ev=audio.channel"
        );
    }
    if cfg!(debug_assertions) {
        let aggregate = AudioStats::combine(channel_stats.iter().copied());
        log::info!(
            target: "run",
            bytes = std::fs::metadata(audio_path).map(|m| m.len()).unwrap_or(0),
            dur_sec = duration_sec,
            channels = channels.len(),
            rate = 16000,
            rms = aggregate.rms,
            peak = aggregate.peak,
            clip_pct = aggregate.clip_pct,
            silence_pct = aggregate.silence_pct,
            nan = aggregate.nan,
            inf = aggregate.inf,
            ch_samples = channels.iter().map(|c| c.len()).sum::<usize>();
            "ev=run.input"
        );
    }
    log::info!(
        target: "audio",
        file = crate::logging::file_token(audio_path),
        format = audio_path
            .extension()
            .map(|e| e.to_string_lossy().to_ascii_lowercase())
            .unwrap_or_default(),
        is_video = video,
        channels = channels.len(),
        dur_sec = duration_sec,
        elapsed_ms = decode_started.elapsed().as_millis() as u64;
        "ev=audio.decode"
    );
    stage_end("decode", decode_stage);
    drop(perf_decode);
    let downmixed_video = video && !crate::media_registry::load_registry().is_owned(audio_path);
    // Файлы с >2 каналами (5.1 и т.п.) не несут сплита «микрофон/система»:
    // без сведения в моно центральный канал с диалогом отбрасывался.
    let downmix_to_mono = downmixed_video || channels.len() > 2;
    let mut source_channels: Vec<Option<i32>> =
        (0..channels.len()).map(|ch| Some(ch as i32)).collect();
    let mut channels = if downmix_to_mono {
        source_channels = vec![None];
        let n = channels.iter().map(|c| c.len()).max().unwrap_or(0);
        let mut mono = vec![0.0f32; n];
        let scale = 1.0 / channels.len() as f32;
        for ch in &channels {
            for (i, &x) in ch.iter().enumerate() {
                if x.is_finite() {
                    mono[i] += x * scale;
                }
            }
        }
        vec![mono]
    } else {
        channels
    };
    let (mixed_channels, mix_stats) = channel_mix::mixed_stereo_with_stats(&channels);
    if channels.len() == 2 {
        log::info!(
            target: "audio",
            channels = 2,
            chosen = mix_stats.chosen.map(|c| c as i64).unwrap_or(-1),
            corr = mix_stats.corr,
            containment = mix_stats.containment,
            jaccard = mix_stats.jaccard,
            sample_corr = mix_stats.sample_corr,
            lag = mix_stats.lag,
            th_active0 = mix_stats.th0,
            th_active1 = mix_stats.th1;
            "ev=audio.mix"
        );
    }
    if let Some(pick) = mixed_channels {
        on_event(
            6,
            "Каналы дублируют одну и ту же речь — обрабатываю один канал",
        );
        source_channels = vec![source_channels[pick]];
        let chosen = channels.remove(pick);
        channels = vec![chosen];
    }
    perf::set_processed_channels(channels.len());
    let is_stereo = channels.len() >= 2;
    let (chan_list, speaker_method) = if is_stereo {
        (
            vec![
                (0usize, opts.speaker_left.clone()),
                (1, opts.speaker_right.clone()),
            ],
            "раздельные каналы записи (микрофон / система)",
        )
    } else if mixed_channels.is_some() {
        (
            vec![(0usize, opts.speaker_left.clone())],
            "общий микс (каналы дублируют речь, оставлен один канал)",
        )
    } else {
        (vec![(0usize, opts.speaker_right.clone())], "общая запись")
    };
    // Каналы раскладываем по индексам без лишних копий.
    let channel_samples: HashMap<usize, Vec<f32>> = channels
        .into_iter()
        .enumerate()
        .filter(|(i, _)| chan_list.iter().any(|(ch, _)| ch == i))
        .collect();
    Ok(DecodedAudio {
        duration_sec,
        channel_stats,
        source_channels,
        is_stereo,
        chan_list,
        speaker_method,
        channel_samples,
    })
}

fn take_models_with_fallback(
    initial_engine: AsrEngine,
    opts: &TranscribeOptions,
) -> Result<(ModelsGuard, AsrEngine), String> {
    match ModelsGuard::take(Some(initial_engine), opts.ctc_enabled) {
        Ok(models) => Ok((models, initial_engine)),
        Err(error) if opts.engine.eq_ignore_ascii_case("auto") => {
            // Битые веса основного движка не должны ронять auto, если второй установлен.
            let fallback = initial_engine.other();
            if !fallback.installed() {
                return Err(error);
            }
            log::warn!(
                target: "model",
                from = initial_engine.id(),
                to = fallback.id(),
                error = error;
                "ev=model.fallback"
            );
            Ok((
                ModelsGuard::take(Some(fallback), opts.ctc_enabled)?,
                fallback,
            ))
        }
        Err(error) => Err(error),
    }
}

fn finish_models_load(
    engine: AsrEngine,
    models: &ModelsGuard,
    opts: &TranscribeOptions,
    on_event: &dyn Fn(u8, &str),
) -> String {
    let engine_name = engine.display_name().to_string();
    events::emit_stage(6, &format!("Модели готовы: {engine_name}"));
    log::info!(
        target: "asr",
        engine = engine.id(),
        model = engine.model_id(),
        lang = opts.language.clone(),
        ctc = opts.ctc_enabled,
        hotwords_n = opts.hotwords.len();
        "ev=asr.engine"
    );
    if engine.uses_gigaam() && !opts.hotwords.is_empty() {
        let dictionary = mr_ml::dictionary::Dictionary::new(&opts.hotwords);
        let has_pairs = dictionary.alias_count() > 0;
        if !opts.ctc_enabled {
            log::warn!(
                target: "asr",
                reason = "ctc_disabled";
                "ev=asr.ctc.skip"
            );
            on_event(6, ctc_unavailable_message(has_pairs, false));
        } else if models.ctc.is_none() {
            log::warn!(
                target: "asr",
                reason = "model_missing";
                "ev=asr.ctc.skip"
            );
            on_event(6, ctc_unavailable_message(has_pairs, true));
        }
    }
    engine_name
}

fn collect_owned_frontend(
    diarization_samples: HashMap<usize, Cow<'_, [f32]>>,
) -> HashMap<usize, Vec<f32>> {
    diarization_samples
        .into_iter()
        .filter_map(|(ch, buf)| match buf {
            Cow::Owned(vec) => Some((ch, vec)),
            Cow::Borrowed(_) => None,
        })
        .collect()
}

fn borrow_frontend<'a>(
    chan_list: &[(usize, String)],
    channel_samples: &'a HashMap<usize, Vec<f32>>,
    owned_frontend: &'a HashMap<usize, Vec<f32>>,
) -> HashMap<usize, Cow<'a, [f32]>> {
    chan_list
        .iter()
        .map(|(ch, _)| {
            let slice = owned_frontend
                .get(ch)
                .map(Vec::as_slice)
                .unwrap_or_else(|| channel_samples[ch].as_slice());
            (*ch, Cow::Borrowed(slice))
        })
        .collect()
}

fn prepare_audio_models_and_vad(
    audio_path: &Path,
    opts: &TranscribeOptions,
    video: bool,
    initial_engine: AsrEngine,
    overlap: OverlapFlags,
    on_event: &dyn Fn(u8, &str),
) -> Result<PrepareResult, String> {
    if overlap.decode && !models::is_cached(Some(initial_engine), opts.ctc_enabled) {
        events::emit_stage(2, "Загружаю модели…");
        let perf_ctx = perf::context();
        let (decoded, owned_frontend, vad_output, vad, mut models, engine) =
            std::thread::scope(|scope| -> Result<_, String> {
                let models_handle = scope.spawn(move || {
                    let _perf_guard = perf::enter(perf_ctx);
                    let _perf_models = perf::stage("models");
                    take_models_with_fallback(initial_engine, opts)
                });
                let decoded = decode_and_prepare(audio_path, opts, video, on_event)?;
                let diarization_samples = level::diarization_channels(&decoded.channel_samples);
                let mut vad = {
                    let _perf_vad_model = perf::stage("vad_model");
                    models::load_vad()?
                };
                let vad_output = vad::run(
                    &diarization_samples,
                    &decoded.channel_samples,
                    &decoded.chan_list,
                    decoded.is_stereo,
                    &mut vad,
                    on_event,
                )?;
                let owned_frontend = collect_owned_frontend(diarization_samples);
                let (models, engine) = models_handle
                    .join()
                    .map_err(|_| "Загрузка моделей: поток упал".to_string())??;
                Ok((decoded, owned_frontend, vad_output, vad, models, engine))
            })?;
        models.vad = Some(vad);
        let engine_name = finish_models_load(engine, &models, opts, on_event);
        return Ok(PrepareResult {
            decoded,
            owned_frontend,
            vad_output,
            models,
            engine,
            engine_name,
        });
    }
    let decoded = decode_and_prepare(audio_path, opts, video, on_event)?;
    let models_stage = Instant::now();
    let perf_models = perf::stage("models");
    stage_begin("models");
    events::emit_stage(2, "Загружаю модели…");
    let (mut models, engine) = take_models_with_fallback(initial_engine, opts)?;
    let engine_name = finish_models_load(engine, &models, opts, on_event);
    stage_end("models", models_stage);
    drop(perf_models);
    let diarization_samples = level::diarization_channels(&decoded.channel_samples);
    let vad = {
        let _perf = perf::stage("vad_model");
        models.ensure_vad()?
    };
    let vad_output = vad::run(
        &diarization_samples,
        &decoded.channel_samples,
        &decoded.chan_list,
        decoded.is_stereo,
        vad,
        on_event,
    )?;
    let owned_frontend = collect_owned_frontend(diarization_samples);
    Ok(PrepareResult {
        decoded,
        owned_frontend,
        vad_output,
        models,
        engine,
        engine_name,
    })
}

fn ctc_unavailable_message(has_pairs: bool, model_missing: bool) -> &'static str {
    match (has_pairs, model_missing) {
        (true, false) => "Замены из словаря работают; термины «на слух» не применены: CTC-уточнение выключено",
        (false, false) => "Термины «на слух» не применены: CTC-уточнение выключено",
        (true, true) => "Замены из словаря работают; термины «на слух» не применены: CTC-модель не скачана. Скачайте её во вкладке «Компоненты»",
        (false, true) => "Термины «на слух» не применены: CTC-модель не скачана. Скачайте её во вкладке «Компоненты»",
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ctc_unavailable_message, default_pipe_overlap, original_channel, parse_pipe_overlap,
        quiet_blank_penalty, OverlapFlags,
    };

    #[test]
    fn parse_pipe_overlap_recognizes_modes_and_rejects_unknown() {
        assert_eq!(parse_pipe_overlap(""), None);
        assert_eq!(parse_pipe_overlap("   "), None);
        assert_eq!(parse_pipe_overlap("bad"), None);
        assert_eq!(parse_pipe_overlap("decode,bad"), None);
        assert_eq!(parse_pipe_overlap("decode,"), None);

        for raw in ["0", "off", "FALSE", " none "] {
            assert_eq!(
                parse_pipe_overlap(raw),
                Some(OverlapFlags {
                    decode: false,
                    diar: false
                }),
                "{raw}"
            );
        }
        for raw in ["1", "all", "TRUE", " on "] {
            assert_eq!(
                parse_pipe_overlap(raw),
                Some(OverlapFlags {
                    decode: true,
                    diar: true
                }),
                "{raw}"
            );
        }
        assert_eq!(
            parse_pipe_overlap(" decode "),
            Some(OverlapFlags {
                decode: true,
                diar: false
            })
        );
        assert_eq!(
            parse_pipe_overlap("DIAR"),
            Some(OverlapFlags {
                decode: false,
                diar: true
            })
        );
        assert_eq!(
            parse_pipe_overlap("decode, diar"),
            Some(OverlapFlags {
                decode: true,
                diar: true
            })
        );
    }

    #[test]
    fn default_pipe_overlap_matches_platform_and_cpu_threshold() {
        let expected_4 = true;
        assert_eq!(
            default_pipe_overlap(1),
            OverlapFlags {
                decode: false,
                diar: false
            }
        );
        assert_eq!(
            default_pipe_overlap(3),
            OverlapFlags {
                decode: false,
                diar: false
            }
        );
        assert_eq!(
            default_pipe_overlap(4),
            OverlapFlags {
                decode: expected_4,
                diar: expected_4
            }
        );
        assert_eq!(
            default_pipe_overlap(8),
            OverlapFlags {
                decode: expected_4,
                diar: expected_4
            }
        );
    }

    #[test]
    fn ctc_warning_reflects_working_replacements() {
        assert!(ctc_unavailable_message(true, false).contains("Замены"));
        assert!(ctc_unavailable_message(true, true).contains("Замены"));
        assert!(!ctc_unavailable_message(false, false).contains("Замены"));
        assert!(!ctc_unavailable_message(false, true).contains("Замены"));
    }

    #[test]
    fn selected_right_channel_keeps_original_index() {
        assert_eq!(original_channel(Some(0), &[Some(1)]), Some(1));
        assert_eq!(original_channel(Some(1), &[Some(0), Some(1)]), Some(1));
        assert_eq!(original_channel(Some(0), &[None]), None);
        assert_eq!(original_channel(None, &[Some(0)]), None);
    }

    #[test]
    fn blank_penalty_only_for_short_quiet_speech() {
        assert_eq!(quiet_blank_penalty(2.6, 0.011), 2.0);
        assert_eq!(quiet_blank_penalty(10.0, 0.011), 0.0);
        assert_eq!(quiet_blank_penalty(2.6, 0.0003), 0.0);
        assert_eq!(quiet_blank_penalty(2.6, 0.2), 0.0);
    }

    #[test]
    fn blank_penalty_uses_raw_rms_not_normalized_peak() {
        fn rms(samples: &[f32]) -> f32 {
            (samples.iter().map(|x| x * x).sum::<f32>() / samples.len() as f32).sqrt()
        }
        // Тихая речь (−40 dBFS): после нормировки до пика 0.9 RMS стал бы 0.63,
        // и штраф пропал бы ровно в том сценарии, ради которого он вводился.
        let raw = vec![0.01f32; 16_000 * 3];
        let normalized: Vec<f32> = raw.iter().map(|x| x * 90.0).collect();
        assert_eq!(quiet_blank_penalty(3.0, rms(&raw)), 2.0);
        assert_eq!(quiet_blank_penalty(3.0, rms(&normalized)), 0.0);
    }
}
