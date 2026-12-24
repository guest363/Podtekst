use std::collections::{HashMap, HashSet};

use mr_ml::onnx::embed::EmbeddingExtractor;
use mr_ml::onnx::segmentation::Segmentation;
use mr_ml::{ClusterMatch, SpeakerProfile};

use super::segments::fallback_info;
use super::AcoustUnit;

use crate::transcribe::clean_speech::SpeechSupport;
use crate::transcribe::echo::EchoEvidence;
use crate::transcribe::experiment::{self, Config};
use crate::transcribe::speaker_assignment::SpeakerSpan;
use crate::transcribe::{SpeakerInfo, Utterance};

mod clustering;
mod merge;
mod naming;
mod units;
mod utterances;
mod write;

#[cfg(test)]
pub(super) use merge::merge_duplicate_clusters_post_assign;
pub(super) use merge::POST_ASSIGN_MERGE_SIM;

/// Шов для характеристических тестов: под тестами ONNX-экстрактор заменяется
/// детерминированным фейком без загрузки моделей.
pub(crate) trait VoiceEmbedder {
    fn embed(&mut self, samples_16k: &[f32]) -> Result<Option<Vec<f64>>, String>;
    fn embed_batch(&mut self, chunks: &[&[f32]]) -> Result<Vec<Option<Vec<f64>>>, String>;
}

impl VoiceEmbedder for EmbeddingExtractor {
    fn embed(&mut self, samples_16k: &[f32]) -> Result<Option<Vec<f64>>, String> {
        EmbeddingExtractor::embed(self, samples_16k)
    }

    fn embed_batch(&mut self, chunks: &[&[f32]]) -> Result<Vec<Option<Vec<f64>>>, String> {
        EmbeddingExtractor::embed_batch(self, chunks)
    }
}

struct EarlyExit;

struct DiarState<'a> {
    samples: &'a [f32],
    utterances: &'a mut Vec<Utterance>,
    channel_idx: Option<i32>,
    default_name: &'a str,
    prefix: &'a str,
    extractor: Option<&'a mut dyn VoiceEmbedder>,
    segmentation: Option<&'a Segmentation>,
    support: SpeechSupport<'a>,
    echo: Option<&'a EchoEvidence>,
    profiles: &'a [SpeakerProfile],
    min_speakers: usize,
    max_speakers: usize,
    on_event: &'a dyn Fn(u8, &str),
    experiment: Config,
    ch: i32,
    n: usize,
    units: Vec<AcoustUnit>,
    anchors: Vec<usize>,
    embs: Vec<Option<Vec<f64>>>,
    durs: Vec<f64>,
    quals: Vec<f64>,
    core_units: Vec<usize>,
    core_vecs: Vec<Vec<f64>>,
    core_weights: Vec<f64>,
    k: Option<usize>,
    min_auto: usize,
    auto_max: usize,
    pairs: Vec<(usize, usize)>,
    core_labels: Vec<usize>,
    after_ahc: usize,
    separated_labels: HashSet<(usize, usize)>,
    unit_label: HashMap<usize, usize>,
    label_of: HashMap<usize, usize>,
    promoted: HashSet<usize>,
    promoted_utts: HashMap<usize, usize>,
    protected: HashMap<usize, usize>,
    voice_runs: Vec<SpeakerSpan>,
    silhouettes: Vec<f64>,
    after_coverage: usize,
    after_smooth: usize,
    after_assignment: usize,
    raw_clusters: Vec<usize>,
    matches: Vec<ClusterMatch>,
    cluster_name: HashMap<usize, String>,
    cluster_pack_id: HashMap<usize, String>,
    cluster_pack_name: HashMap<usize, String>,
    infos: Vec<SpeakerInfo>,
}

fn default_names_fallback(ctx: &mut DiarState<'_>) -> (Vec<SpeakerInfo>, Vec<Utterance>) {
    (
        vec![fallback_info(
            ctx.default_name,
            ctx.channel_idx,
            ctx.utterances,
        )],
        Vec::new(),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn diarize_channel<'a>(
    samples: &'a [f32],
    utterances: &'a mut Vec<Utterance>,
    channel_idx: Option<i32>,
    default_name: &'a str,
    prefix: &'a str,
    extractor: Option<&'a mut dyn VoiceEmbedder>,
    segmentation: Option<&'a Segmentation>,
    vad_probs: Option<&'a [f32]>,
    echo: Option<&'a EchoEvidence>,
    profiles: &'a [SpeakerProfile],
    min_speakers: usize,
    max_speakers: usize,
    on_event: &'a dyn Fn(u8, &str),
) -> (Vec<SpeakerInfo>, Vec<Utterance>) {
    let experiment = *experiment::current();
    // EchoEvidence описывает пролезание системы в микрофон (ch=0); к другим каналам неприменим.
    let echo = echo.filter(|_| channel_idx == Some(0));
    let support = SpeechSupport {
        vad_probs,
        segmentation,
    };
    let n = utterances.len();
    if n == 0 {
        return (vec![], Vec::new());
    }
    let ch = channel_idx.unwrap_or(-1);
    log::debug!(
        target: "diar",
        ch = ch,
        utts = n,
        embed = extractor.is_some(),
        segmentation = segmentation.is_some(),
        min_spk = min_speakers,
        max_spk = max_speakers;
        "ev=diar.start"
    );
    let mut ctx = DiarState {
        samples,
        utterances,
        channel_idx,
        default_name,
        prefix,
        extractor,
        segmentation,
        support,
        echo,
        profiles,
        min_speakers,
        max_speakers,
        on_event,
        experiment,
        ch,
        n,
        units: Vec::new(),
        anchors: Vec::new(),
        embs: vec![None; n],
        durs: vec![0.0; n],
        quals: vec![1.0f64; n],
        core_units: Vec::new(),
        core_vecs: Vec::new(),
        core_weights: Vec::new(),
        k: None,
        min_auto: 0,
        auto_max: 0,
        pairs: Vec::new(),
        core_labels: Vec::new(),
        after_ahc: 0,
        separated_labels: HashSet::new(),
        unit_label: HashMap::new(),
        label_of: HashMap::new(),
        promoted: HashSet::new(),
        promoted_utts: HashMap::new(),
        protected: HashMap::new(),
        voice_runs: Vec::new(),
        silhouettes: Vec::new(),
        after_coverage: 0,
        after_smooth: 0,
        after_assignment: 0,
        raw_clusters: Vec::new(),
        matches: Vec::new(),
        cluster_name: HashMap::new(),
        cluster_pack_id: HashMap::new(),
        cluster_pack_name: HashMap::new(),
        infos: Vec::new(),
    };
    if units::build_units(&mut ctx).is_err() {
        return default_names_fallback(&mut ctx);
    }
    units::select_core_units(&mut ctx);
    units::resolve_speaker_bounds(&mut ctx);
    clustering::cluster_with_retry(&mut ctx);
    clustering::assign_unit_labels(&mut ctx);
    if utterances::collect_utterance_data(&mut ctx).is_err() {
        return default_names_fallback(&mut ctx);
    }
    naming::match_profiles(&mut ctx);
    naming::build_speaker_cards(&mut ctx);
    write::write_back(&mut ctx)
}

/// При сильном эхе PyAnnote на необработанном ch=0 видит чужой голос из динамиков
/// как второй локальный класс; ограничиваем число кластеров уже найденным AHC.
pub(super) fn assignment_max_speakers(
    label_of: &HashMap<usize, usize>,
    max_speakers: usize,
    echo: Option<&EchoEvidence>,
) -> usize {
    if !echo.is_some_and(EchoEvidence::is_strong) {
        return max_speakers;
    }
    let existing_k = label_of
        .values()
        .copied()
        .collect::<HashSet<_>>()
        .len()
        .max(1);
    if max_speakers > 0 {
        max_speakers.min(existing_k)
    } else {
        existing_k
    }
}
