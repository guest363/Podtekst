use std::collections::HashMap;
use std::time::Instant;

use mr_ml::dictionary::Dictionary;

use super::super::super::diag::{stage_begin, stage_end};
use super::super::super::diarize;
use super::super::super::perf;
use super::super::super::{TranscribeOptions, Utterance};
use super::finish::ChannelSink;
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

pub(super) const ASR_PARALLEL_BATCH: usize = 32;

#[allow(clippy::too_many_arguments)]
pub fn run(
    channel_grouped: &HashMap<usize, Vec<(f64, f64)>>,
    channel_samples: &HashMap<usize, Vec<f32>>,
    channel_vad: &HashMap<usize, Vec<f32>>,
    chan_list: &[(usize, String)],
    opts: &TranscribeOptions,
    use_gigaam: bool,
    mut models: AsrModels<'_>,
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
        .then(|| {
            whisper_prompt_for(
                &opts.hotwords,
                &opts.language,
                whisper_ruen_prompt_enabled(),
            )
        })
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
        let mut sink = ChannelSink {
            utts: vec![],
            opts,
            dictionary: &dictionary,
            use_gigaam,
            total_segs,
            seg_index: &mut seg_index,
            done_segs: &mut done_segs,
            ctc_used_any: &mut ctc_used_any,
            dictionary_utts: &mut dictionary_utts,
            dictionary_words: &mut dictionary_words,
            on_event,
        };
        let channel = super::engines::ChannelInputs {
            ch: *ch,
            label,
            spans: &channel_grouped[ch],
            samples: &channel_samples[ch],
            vad_probs: channel_vad.get(ch).map(Vec::as_slice),
        };
        if parallel_ctc {
            super::engines::transcribe_channel_parallel(&mut sink, &mut models, &channel)?;
        } else if use_gigaam {
            super::engines::transcribe_channel_gigaam(&mut sink, &mut models, &channel)?;
        } else {
            super::engines::transcribe_channel_whisper(
                &mut sink,
                &mut models,
                &channel,
                whisper_prompt.as_deref(),
            )?;
        }
        diarize::move_boundary_words(&mut sink.utts);
        channel_utts.insert(*ch, sink.utts);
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
pub(super) fn rnnt_infer_error(seg_index: usize, mel_frames: usize, error: &str) -> String {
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

pub(super) fn whisper_infer_error(seg_index: usize, mel_frames: usize, error: &str) -> String {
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
const WHISPER_RUEN_PROMPT: &str =
    "Русская речь с английскими терминами (API, GitHub, CI/CD, Docker, Pull Request, backend, frontend).";

fn whisper_ruen_prompt_enabled() -> bool {
    if std::env::var("MR_HOTWORD_BENCH").as_deref() == Ok("1") {
        if let Ok(spec) = std::env::var("MR_WHISPER_RUEN_PROMPT") {
            if let Some(flag) = parse_bool_flag(&spec) {
                return flag;
            }
        }
    }
    true
}

pub(super) fn whisper_prompt_for(
    hotwords: &[String],
    language: &str,
    ruen_enabled: bool,
) -> Option<String> {
    let hot = whisper_hotword_prompt(hotwords);
    let lang = language.trim().to_ascii_lowercase();
    let use_ruen = ruen_enabled && (lang.is_empty() || lang == "ru" || lang == "auto");
    match (use_ruen, hot) {
        (true, Some(terms)) => Some(format!("{WHISPER_RUEN_PROMPT} {terms}")),
        (true, None) => Some(WHISPER_RUEN_PROMPT.to_string()),
        (false, terms) => terms,
    }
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
