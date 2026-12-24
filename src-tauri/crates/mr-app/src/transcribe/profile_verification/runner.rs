use std::collections::{HashMap, HashSet};

use mr_ml::onnx::embed::EmbeddingExtractor;
use mr_ml::SpeakerProfile;

use super::super::clean_speech::SpeechSupport;
use super::super::diarize::acoustic_units::normalize_unit_rms;
use super::super::diarize::{local_region, MIN_LOCAL_EMBED_SEC};
use super::super::echo::EchoEvidence;
use super::super::experiment::{self, Embedding};
use super::super::{SpeakerInfo, Utterance};
use super::cards::{finalize_verified_utterances, update_verified_cards};
use super::labeling::{
    adopt_short_between_matched_neighbors, verify_matched_card, verify_unmatched_utterance,
    ChannelNeighbor, CHAIN_PAUSE_SEC,
};
use super::{VerificationInput, MIN_VERIFY_SEC};
/// Одиночный короткий сплит без совпадения с профилем (шум/перекрытие на стыке)
/// не должен рождать новую анонимную карточку, если других его реплик не нашлось.
const MAX_ANON_ORPHAN_SPLIT_SEC: f64 = 5.0;

pub(super) fn verification_chunk(
    samples: &[f32],
    support: SpeechSupport<'_>,
    echo: Option<&EchoEvidence>,
    channel: usize,
    start: f64,
    end: f64,
) -> Option<Vec<f32>> {
    const SR: f64 = 16000.0;
    // EchoEvidence описывает эхо в микрофонном канале (ch=0); системный канал —
    // источник речи собеседников, и фильтрация по ch0 вырезала бы их голоса.
    let ch_echo = (channel == 0).then_some(echo).flatten();
    let (start, end) = match ch_echo {
        // Кадры «только эхо» — голос источника, а не владельца карточки:
        // без локальной речи верифицировать нечем, имя остаётся как есть.
        Some(evidence) => local_region(evidence, start, end, MIN_LOCAL_EMBED_SEC)?,
        None => (start, end),
    };
    let lo = ((start.max(0.0) * SR) as usize).min(samples.len());
    let hi = ((end.max(0.0) * SR) as usize).min(samples.len());
    if hi.saturating_sub(lo) < (MIN_VERIFY_SEC * SR) as usize {
        return None;
    }
    let mut chunk = samples[lo..hi].to_vec();
    let clean = support.retain_in_place(&mut chunk, lo);
    chunk.truncate(clean);
    if experiment::current().embedding == Embedding::UnitNorm {
        normalize_unit_rms(&mut chunk);
    }
    Some(chunk)
}

pub fn run(
    utterances: &mut Vec<Utterance>,
    infos: &mut Vec<SpeakerInfo>,
    channels: &HashMap<usize, Vec<f32>>,
    audio: VerificationInput<'_>,
    extractor: &mut Option<EmbeddingExtractor>,
    profiles: &[SpeakerProfile],
) {
    let Some(extractor) = extractor else {
        return;
    };
    let has_matched_on = |ch: usize| {
        infos
            .iter()
            .any(|info| info.matched && info.channel.map(|c| c as usize) == Some(ch))
    };
    let mut queued_idx: Vec<usize> = Vec::new();
    let mut queued_chunks: Vec<Vec<f32>> = Vec::new();
    let mut queued_durs: Vec<f64> = Vec::new();
    for (idx, utterance) in utterances.iter().enumerate() {
        let Some(channel) = utterance
            .channel
            .and_then(|channel| usize::try_from(channel).ok())
        else {
            continue;
        };
        let may_need = (channel != 0 && !profiles.is_empty())
            || has_matched_on(channel)
            || infos
                .iter()
                .any(|info| info.name == utterance.speaker && info.matched);
        if !may_need {
            continue;
        }
        let Some(samples) = audio.samples.get(&channel) else {
            continue;
        };
        let support = SpeechSupport {
            vad_probs: audio.vad.get(&channel).map(Vec::as_slice),
            segmentation: audio.segmentations.get(&channel),
        };
        let Some(chunk) = verification_chunk(
            samples,
            support,
            audio.echo,
            channel,
            utterance.start,
            utterance.end,
        ) else {
            continue;
        };
        let duration = chunk.len() as f64 / 16000.0;
        if duration < MIN_VERIFY_SEC {
            continue;
        }
        queued_idx.push(idx);
        queued_chunks.push(chunk);
        queued_durs.push(duration);
    }
    let queued_f0: Vec<Option<f64>> = queued_chunks
        .iter()
        .map(|chunk| mr_metrics::estimate_f0_median_hz(chunk))
        .collect();
    let mut precomputed: PrecomputedEmbeddings = HashMap::with_capacity(queued_idx.len());
    const VERIFY_BATCH: usize = 64;
    for base in (0..queued_chunks.len()).step_by(VERIFY_BATCH) {
        let end = (base + VERIFY_BATCH).min(queued_chunks.len());
        let refs: Vec<&[f32]> = queued_chunks[base..end].iter().map(Vec::as_slice).collect();
        let embs = match extractor.embed_batch_exact(&refs) {
            Ok(embs) => embs,
            Err(_) => refs
                .iter()
                .map(|chunk| extractor.embed(chunk).ok().flatten())
                .collect(),
        };
        for (((&idx, &dur), &f0), emb) in queued_idx[base..end]
            .iter()
            .zip(&queued_durs[base..end])
            .zip(&queued_f0[base..end])
            .zip(embs)
        {
            precomputed.insert(idx, emb.map(|v| (v, dur, f0)));
        }
    }
    drop(queued_chunks);
    drop(queued_f0);
    drop(queued_idx);
    drop(queued_durs);
    run_with_precomputed(
        utterances,
        infos,
        channels,
        audio,
        profiles,
        &mut precomputed,
        |chunk| extractor.embed(chunk).ok().flatten(),
    );
}

fn embed_utterance(
    audio: VerificationInput<'_>,
    channel: usize,
    utterance: &Utterance,
    embed: &mut impl FnMut(&[f32]) -> Option<Vec<f64>>,
    failures: &mut usize,
) -> Option<(Vec<f64>, f64, Option<f64>)> {
    let samples = audio.samples.get(&channel)?;
    let support = SpeechSupport {
        vad_probs: audio.vad.get(&channel).map(Vec::as_slice),
        segmentation: audio.segmentations.get(&channel),
    };
    let chunk = verification_chunk(
        samples,
        support,
        audio.echo,
        channel,
        utterance.start,
        utterance.end,
    )?;
    let duration = chunk.len() as f64 / 16000.0;
    if duration < MIN_VERIFY_SEC {
        return None;
    }
    let Some(embedding) = embed(&chunk) else {
        *failures += 1;
        return None;
    };
    let f0 = mr_metrics::estimate_f0_median_hz(&chunk);
    Some((embedding, duration, f0))
}

struct VerificationSplitTracker {
    initial_names: HashSet<String>,
    anon_splits: Vec<(usize, String, f64, f64)>,
    split_counts: HashMap<String, usize>,
}

impl VerificationSplitTracker {
    fn new(initial_names: HashSet<String>) -> Self {
        Self {
            initial_names,
            anon_splits: Vec::new(),
            split_counts: HashMap::new(),
        }
    }

    fn record(
        &mut self,
        idx: usize,
        prev_speaker: String,
        prev_silhouette: f64,
        target: &str,
        matched_profile: bool,
        duration: f64,
    ) {
        *self.split_counts.entry(prev_speaker.clone()).or_default() += 1;
        if !matched_profile && !self.initial_names.contains(target) {
            self.anon_splits
                .push((idx, prev_speaker, prev_silhouette, duration));
        }
    }

    /// Откатывает одиночные короткие (< 5 с) сплиты в новые анонимные карточки,
    /// не подтверждённые ни профилем, ни вторым фрагментом того же голоса.
    fn revert_singleton_orphans(
        mut self,
        utterances: &mut [Utterance],
        infos: &mut Vec<SpeakerInfo>,
        changed: &mut HashSet<String>,
        reassigned: &mut usize,
    ) {
        if self.anon_splits.is_empty() {
            return;
        }
        let mut counts: HashMap<String, usize> = HashMap::new();
        for utterance in utterances.iter() {
            *counts.entry(utterance.speaker.clone()).or_default() += 1;
        }
        let mut reverted_cards: HashSet<String> = HashSet::new();
        for (idx, prev_speaker, prev_silhouette, duration) in self.anon_splits {
            if duration >= MAX_ANON_ORPHAN_SPLIT_SEC {
                continue;
            }
            let card = &utterances[idx].speaker;
            if self.initial_names.contains(card)
                || counts.get(card).copied() != Some(1)
                || infos.iter().any(|info| info.name == *card && info.matched)
            {
                continue;
            }
            reverted_cards.insert(std::mem::replace(
                &mut utterances[idx].speaker,
                prev_speaker.clone(),
            ));
            utterances[idx].silhouette = prev_silhouette;
            *reassigned = reassigned.saturating_sub(1);
            if let Some(left) = self.split_counts.get_mut(&prev_speaker) {
                *left = left.saturating_sub(1);
                if *left == 0 {
                    changed.remove(&prev_speaker);
                }
            }
        }
        if !reverted_cards.is_empty() {
            infos.retain(|info| !reverted_cards.contains(&info.name));
        }
    }
}

type PrecomputedEmbeddings = HashMap<usize, Option<(Vec<f64>, f64, Option<f64>)>>;

pub(super) fn run_with_precomputed(
    utterances: &mut Vec<Utterance>,
    infos: &mut Vec<SpeakerInfo>,
    channels: &HashMap<usize, Vec<f32>>,
    audio: VerificationInput<'_>,
    profiles: &[SpeakerProfile],
    precomputed: &mut PrecomputedEmbeddings,
    mut embed: impl FnMut(&[f32]) -> Option<Vec<f64>>,
) {
    let mut names: HashSet<String> = infos.iter().map(|info| info.name.clone()).collect();
    let mut tracker = VerificationSplitTracker::new(names.clone());
    let mut verified: HashMap<String, Vec<(Vec<f64>, f64)>> = HashMap::new();
    let mut changed = HashSet::new();
    let mut next_unknown = 1;
    let mut reassigned = 0;
    let mut chained = 0;
    let mut failures = 0;
    let mut last_on_channel: HashMap<usize, ChannelNeighbor> = HashMap::new();
    for (idx, utterance) in utterances.iter_mut().enumerate() {
        let Some(channel) = utterance
            .channel
            .and_then(|channel| usize::try_from(channel).ok())
        else {
            continue;
        };
        let chain_prev = last_on_channel
            .get(&channel)
            .filter(|prev| prev.matched && utterance.start - prev.end <= CHAIN_PAUSE_SEC);
        let verify_card = infos
            .iter()
            .any(|info| info.name == utterance.speaker && info.matched);
        let verify_unmatched_remote = !verify_card && channel != 0 && !profiles.is_empty();
        if chain_prev.is_none() && !verify_card && !verify_unmatched_remote {
            continue;
        }
        let embedded = match precomputed.remove(&idx) {
            Some(Some(pair)) => Some(pair),
            Some(None) => {
                failures += 1;
                None
            }
            None => embed_utterance(audio, channel, utterance, &mut embed, &mut failures),
        };
        let Some((embedding, duration, f0)) = embedded else {
            continue;
        };
        let inherited = if verify_card {
            let prev_speaker = utterance.speaker.clone();
            let prev_silhouette = utterance.silhouette;
            if let Some(matched_profile) = verify_matched_card(
                utterance,
                infos,
                &mut names,
                &mut changed,
                &verified,
                &mut next_unknown,
                &embedding,
                f0,
                duration,
                profiles,
            ) {
                reassigned += 1;
                tracker.record(
                    idx,
                    prev_speaker,
                    prev_silhouette,
                    &utterance.speaker,
                    matched_profile,
                    duration,
                );
            }
            false
        } else {
            verify_unmatched_utterance(
                utterance,
                infos,
                &mut names,
                &mut changed,
                &verified,
                chain_prev,
                verify_unmatched_remote,
                &embedding,
                f0,
                duration,
                profiles,
                &mut reassigned,
                &mut chained,
            )
        };
        let matched = infos
            .iter()
            .any(|info| info.name == utterance.speaker && info.matched);
        if inherited || matched || verify_unmatched_remote {
            verified
                .entry(utterance.speaker.clone())
                .or_default()
                .push((embedding.clone(), duration));
        }
        last_on_channel.insert(
            channel,
            ChannelNeighbor {
                speaker: utterance.speaker.clone(),
                end: utterance.end,
                embedding,
                matched,
            },
        );
    }
    tracker.revert_singleton_orphans(utterances, infos, &mut changed, &mut reassigned);
    let adopted = adopt_short_between_matched_neighbors(utterances, infos, &changed);
    update_verified_cards(
        infos,
        &mut verified,
        &changed,
        profiles,
        utterances.as_slice(),
    );
    finalize_verified_utterances(utterances, infos, channels, audio.echo);
    log::debug!(
        target: "diar",
        reassigned = reassigned,
        chained = chained,
        adopted = adopted,
        failures = failures;
        "ev=diar.verify_profiles"
    );
}
