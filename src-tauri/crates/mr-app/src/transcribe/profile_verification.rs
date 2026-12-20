use std::collections::{HashMap, HashSet};

use mr_ml::onnx::embed::EmbeddingExtractor;
use mr_ml::onnx::segmentation::Segmentation;
use mr_ml::{
    cosine_similarity, f0_incompatible, is_single_sample_profile, match_voiceprints_matrix_with_f0,
    score_speaker_similarity, weighted_centroid, ClusterMatch, SpeakerProfile,
    SINGLE_PROTOTYPE_THRESHOLD,
};

use super::clean_speech::SpeechSupport;
use super::diarize::acoustic_units::normalize_unit_rms;
use super::diarize::{local_region, pick_samples, MIN_LOCAL_EMBED_SEC};
use super::echo::EchoEvidence;
use super::experiment::{self, Embedding};
use super::{SpeakerInfo, Utterance};

/// Калибровка `ERes2NetV2`: `onnx_real` проверяет различимость голосов на фрагментах от 1,5 с.
const MIN_VERIFY_SEC: f64 = 1.5;
/// Та же граница «один голос», что в `reconcile_channels`; иначе каждая спорная реплика плодит карточку.
const ANON_MERGE_SIM: f64 = 0.55;
/// Замер живой записи: короткое «угу» 0.91 с зажато соседями того же канала
/// (паузы 1.18/1.55 с на акустической стадии); пословная атрибуция сдвигает
/// границу следующей реплики до 2.08 с, поэтому допуск 2.2 с.
const ADOPT_PAUSE_SEC: f64 = 2.2;
/// Замер `ERes2NetV2` на фронтенд-канале живой записи: соседние куски одного
/// голоса с паузами 0.72–0.78 с — cos 0.6267–0.7606, реплики разных голосов — ≤ 0.378.
const CHAIN_PAUSE_SEC: f64 = 1.5;
const CHAIN_MIN_SIM: f64 = 0.5;
/// Замер живой записи: ложный переворот реплики 1.7 с — маржа 0.0289, настоящие
/// перевороты — маржа 0.30+; на коротких кусках переворачивает только уверенная смена.
const SHORT_FLIP_SEC: f64 = 3.0;
const SHORT_FLIP_MARGIN: f64 = 0.06;
/// Ниже этого сходства со своим профилем карточка точно чужая, даже если
/// альтернативного совпадения в базе голосов нет.
const MIN_CLUSTER_KEEP_SIM: f64 = 0.30;
/// Одиночный короткий сплит без совпадения с профилем (шум/перекрытие на стыке)
/// не должен рождать новую анонимную карточку, если других его реплик не нашлось.
const MAX_ANON_ORPHAN_SPLIT_SEC: f64 = 5.0;
const SHORT_NEW_CARD_MIN_WORDS: usize = 5;
const SHORT_NEW_CARD_MIN_SIM: f64 = 0.60;

fn may_open_new_profile_card(utterance: &Utterance, similarity: f64) -> bool {
    let words = utterance.text.split_whitespace().count();
    words == 0 || words >= SHORT_NEW_CARD_MIN_WORDS || similarity >= SHORT_NEW_CARD_MIN_SIM
}

struct ChannelNeighbor {
    speaker: String,
    end: f64,
    embedding: Vec<f64>,
    matched: bool,
}

fn nearest_anonymous<'a>(
    infos: &'a [SpeakerInfo],
    embedding: &[f64],
    current: &str,
) -> Option<&'a str> {
    let mut scored: Vec<(f64, &str)> = infos
        .iter()
        .filter(|info| !info.matched && info.name != current)
        .filter_map(|info| {
            info.embedding
                .as_ref()
                .map(|vector| (cosine_similarity(vector, embedding), info.name.as_str()))
        })
        .filter(|(score, _)| *score >= ANON_MERGE_SIM)
        .collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    let (score, name) = *scored.first()?;
    // Как в общем матчере: близкий второй кандидат — неоднозначность, а не выбор.
    if scored
        .get(1)
        .is_some_and(|second| score - second.0 < mr_ml::DEFAULT_MIN_MARGIN)
    {
        return None;
    }
    Some(name)
}

fn adopt_short_between_matched_neighbors(
    utterances: &mut [Utterance],
    infos: &[SpeakerInfo],
    changed: &HashSet<String>,
) -> usize {
    let matched: HashSet<&str> = infos
        .iter()
        .filter(|info| info.matched)
        .map(|info| info.name.as_str())
        .collect();
    let mut adopted = 0;
    for index in 0..utterances.len() {
        let (start, end, channel) = {
            let current = &utterances[index];
            (current.start, current.end, current.channel)
        };
        if end - start >= MIN_VERIFY_SEC {
            continue;
        }
        let own = utterances[index].speaker.clone();
        let prev = utterances[..index]
            .iter()
            .rev()
            .find(|u| u.channel == channel);
        let next = utterances[index + 1..]
            .iter()
            .find(|u| u.channel == channel);
        let Some(target) = prev
            .zip(next)
            .filter(|(prev, next)| {
                prev.speaker == next.speaker
                    && start - prev.end <= ADOPT_PAUSE_SEC
                    && next.start - end <= ADOPT_PAUSE_SEC
                    && matched.contains(prev.speaker.as_str())
            })
            .map(|(prev, _)| prev.speaker.clone())
        else {
            continue;
        };
        if own == target {
            continue;
        }
        // Устойчивая собственная matched-карточка — акустическое свидетельство кластера;
        // соседи перетягивают только карточку-микс, покинутую проверенными голосами.
        if matched.contains(own.as_str()) && !changed.contains(&own) {
            continue;
        }
        utterances[index].speaker = target;
        utterances[index].silhouette = 0.0;
        adopted += 1;
    }
    adopted
}

fn chain_inherit(prev: &ChannelNeighbor, utterance: &Utterance, embedding: &[f64]) -> bool {
    prev.matched
        && utterance.start - prev.end <= CHAIN_PAUSE_SEC
        && cosine_similarity(&prev.embedding, embedding) >= CHAIN_MIN_SIM
}

/// Наследование — свидетельство соседа; у реплики со своей подтверждённой
/// карточкой оно сильнее собственного замера и схлопывает двух людей в одного.
fn inherit_allowed(
    verify_card: bool,
    prev: Option<&ChannelNeighbor>,
    utterance: &Utterance,
    embedding: &[f64],
) -> bool {
    !verify_card && prev.is_some_and(|prev| chain_inherit(prev, utterance, embedding))
}

/// Сигнал и маска для верификации — те же, что у диаризации: иначе «сырое»
/// аудио канала систематически расходится с центроидами и имя теряется.
/// Имя профиля требует 2 с чистого аудио (`MIN_NAMED_CLEAN_SEC`), а
/// верификация режет чанк от 1.5 с — на коротком куске имя не присваиваем.
fn may_claim_name(duration: f64) -> bool {
    duration >= super::diarize::MIN_NAMED_CLEAN_SEC
}

#[derive(Clone, Copy)]
pub(super) struct VerificationInput<'a> {
    pub(super) samples: &'a HashMap<usize, &'a [f32]>,
    pub(super) vad: &'a HashMap<usize, Vec<f32>>,
    pub(super) segmentations: &'a HashMap<usize, Segmentation>,
    pub(super) echo: Option<&'a EchoEvidence>,
}

fn verification_chunk(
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

fn match_single_embedding(
    embedding: &[f64],
    f0: Option<f64>,
    profiles: &[SpeakerProfile],
) -> ClusterMatch {
    match_voiceprints_matrix_with_f0(
        &[embedding.to_vec()],
        &[f0],
        profiles,
        mr_ml::DEFAULT_MATCH_THRESHOLD,
        mr_ml::DEFAULT_MIN_MARGIN,
    )
    .remove(0)
}

// Подтверждённая локальная карточка этой записи снимает ложный отсев по глобальному cohort z-score без ослабления порогов.
fn match_verified_embedding(
    embedding: &[f64],
    f0: Option<f64>,
    profiles: &[SpeakerProfile],
    infos: &[SpeakerInfo],
    changed: &HashSet<String>,
    verified: &HashMap<String, Vec<(Vec<f64>, f64)>>,
) -> ClusterMatch {
    let mut result = match_single_embedding(embedding, f0, profiles);
    // Fallback снимает только отсев по глобальному cohort z-score (работает с 4 профилей),
    // чтобы не обходить усиленные пороги для 1–3 профилей.
    if result.matched
        || profiles.len() < 4
        || result.similarity < mr_ml::DEFAULT_MATCH_THRESHOLD
        || result.margin < mr_ml::DEFAULT_MIN_MARGIN
    {
        return result;
    }
    let Some((candidate, best, second)) = mr_ml::best_profile_match(embedding, profiles) else {
        return result;
    };
    let min_sim = if is_single_sample_profile(candidate) {
        mr_ml::DEFAULT_MATCH_THRESHOLD.max(SINGLE_PROTOTYPE_THRESHOLD)
    } else {
        mr_ml::DEFAULT_MATCH_THRESHOLD
    };
    if best < min_sim
        || f0_incompatible(f0, candidate.f0_median_hz, best)
        || (profiles.len() > 1 && best - second < mr_ml::DEFAULT_MIN_MARGIN)
    {
        return result;
    }
    let confirmed = infos
        .iter()
        .filter(|info| {
            info.matched
                && info.name == candidate.name
                && (!changed.contains(&info.name) || verified.contains_key(&info.name))
        })
        .filter_map(|info| info.embedding.as_deref())
        .any(|local| cosine_similarity(embedding, local) >= mr_ml::SAME_SPEAKER_MERGE_SIM);
    if confirmed {
        result.matched = true;
        result.name = Some(candidate.name.clone());
        result.pack_id = (!candidate.pack_id.is_empty()).then(|| candidate.pack_id.clone());
        result.pack_name = (!candidate.pack_name.is_empty()).then(|| candidate.pack_name.clone());
    }
    result
}

fn profile_scores(
    embedding: &[f64],
    assigned: &str,
    profiles: &[SpeakerProfile],
) -> Option<(f64, f64)> {
    let profile = profiles.iter().find(|profile| profile.name == assigned)?;
    let own = score_speaker_similarity(embedding, profile);
    let best = profiles
        .iter()
        .map(|profile| score_speaker_similarity(embedding, profile))
        .fold(own, f64::max);
    Some((own, best))
}

fn contradicts(
    embedding: &[f64],
    assigned: &str,
    profiles: &[SpeakerProfile],
    flip_margin: f64,
) -> bool {
    let Some((own, best)) = profile_scores(embedding, assigned, profiles) else {
        return false;
    };
    own < mr_ml::DEFAULT_MATCH_THRESHOLD || best - own >= flip_margin
}

fn should_split_matched_card(
    embedding: &[f64],
    assigned: &str,
    profiles: &[SpeakerProfile],
    result: &ClusterMatch,
    flip_margin: f64,
) -> bool {
    if result.matched {
        return true;
    }
    let Some((own, best)) = profile_scores(embedding, assigned, profiles) else {
        return false;
    };
    // При шуме кластера ниже порога 0.45, когда ни один профиль не совпал,
    // карточку рвём лишь при явной чужой альтернативе или полном провале сходства.
    own < MIN_CLUSTER_KEEP_SIM
        || (best >= mr_ml::DEFAULT_MATCH_THRESHOLD && best - own >= flip_margin)
}

fn apply_verified_result(
    info: &mut SpeakerInfo,
    named_match: bool,
    result: ClusterMatch,
    embedding: &[f64],
) {
    let matched = named_match && result.matched;
    let (matched_name, matched_pack_id, matched_pack_name, similarity) = if matched {
        (
            result.name,
            result.pack_id,
            result.pack_name,
            result.similarity,
        )
    } else {
        (None, None, None, 0.0)
    };
    info.matched = matched;
    info.matched_name = matched_name;
    info.matched_pack_id = matched_pack_id;
    info.matched_pack_name = matched_pack_name;
    info.similarity = similarity;
    info.silhouette = 0.0;
    info.candidates = result
        .candidates
        .into_iter()
        .map(|candidate| (candidate.name, candidate.similarity))
        .collect();
    info.embedding = Some(embedding.to_vec());
    info.samples.clear();
}

fn ensure_verified_speaker_info(
    infos: &mut Vec<SpeakerInfo>,
    names: &mut HashSet<String>,
    utterance: &Utterance,
    target_name: &str,
    named_match: bool,
    result: ClusterMatch,
    embedding: &[f64],
) {
    if let Some(existing) = infos.iter_mut().find(|info| info.name == target_name) {
        // Несовпавшая карточка с совпадающим именем по умолчанию не подтверждена;
        // при прямом совпадении с профилем повышаем её до matched вместо пропуска.
        if !existing.matched && named_match && result.matched {
            apply_verified_result(existing, true, result, embedding);
        }
        return;
    }
    let mut new_info = infos
        .iter()
        .find(|info| info.name == utterance.speaker)
        .cloned()
        .unwrap_or_else(|| SpeakerInfo {
            id: String::new(),
            name: target_name.to_string(),
            channel: utterance.channel,
            matched: false,
            matched_name: None,
            matched_pack_id: None,
            matched_pack_name: None,
            similarity: 0.0,
            silhouette: 0.0,
            candidates: vec![],
            embedding: None,
            samples: vec![],
            utterances_count: 0,
            total_speech_sec: 0.0,
        });
    new_info.id = format!("verified_{}", infos.len());
    new_info.name = target_name.to_string();
    new_info.channel = utterance.channel;
    apply_verified_result(&mut new_info, named_match, result, embedding);
    infos.push(new_info);
    names.insert(target_name.to_string());
}

#[allow(clippy::too_many_arguments)]
fn reassign_utterance(
    utterance: &mut Utterance,
    infos: &mut Vec<SpeakerInfo>,
    names: &mut HashSet<String>,
    changed: &mut HashSet<String>,
    target_name: String,
    named_match: bool,
    result: ClusterMatch,
    embedding: &[f64],
) -> bool {
    ensure_verified_speaker_info(
        infos,
        names,
        utterance,
        &target_name,
        named_match,
        result,
        embedding,
    );
    if utterance.speaker == target_name {
        return false;
    }
    changed.insert(std::mem::replace(&mut utterance.speaker, target_name));
    utterance.silhouette = 0.0;
    true
}

#[allow(clippy::too_many_arguments)]
fn verify_matched_card(
    utterance: &mut Utterance,
    infos: &mut Vec<SpeakerInfo>,
    names: &mut HashSet<String>,
    changed: &mut HashSet<String>,
    verified: &HashMap<String, Vec<(Vec<f64>, f64)>>,
    next_unknown: &mut usize,
    embedding: &[f64],
    f0: Option<f64>,
    duration: f64,
    profiles: &[SpeakerProfile],
) -> Option<bool> {
    let flip_margin = if duration < SHORT_FLIP_SEC {
        SHORT_FLIP_MARGIN
    } else {
        mr_ml::DEFAULT_MIN_MARGIN
    };
    if !contradicts(embedding, &utterance.speaker, profiles, flip_margin) {
        return None;
    }
    let result = match_verified_embedding(embedding, f0, profiles, infos, changed, verified);
    if !should_split_matched_card(
        embedding,
        &utterance.speaker,
        profiles,
        &result,
        flip_margin,
    ) {
        return None;
    }
    let result_matched = result.matched;
    let has_matched_card = result.matched
        && result.name.as_ref().is_some_and(|matched_name| {
            infos
                .iter()
                .any(|info| info.name == *matched_name && info.matched)
        });
    // Новое имя профиля требует 2 с и 5+ слов (или sim >= 0.60); в уже подтверждённую
    // на этом звонке карточку разрешаем переход уверенно с 1.5 с.
    let claim_name = has_matched_card
        || (may_claim_name(duration) && may_open_new_profile_card(utterance, result.similarity));
    let name = if claim_name {
        result.name.clone()
    } else {
        None
    }
    .unwrap_or_else(|| {
        if let Some(known) = nearest_anonymous(infos, embedding, &utterance.speaker) {
            return known.to_string();
        }
        while names.contains(&format!("Собеседник {}", *next_unknown)) {
            *next_unknown += 1;
        }
        let name = format!("Собеседник {}", *next_unknown);
        *next_unknown += 1;
        name
    });
    reassign_utterance(
        utterance, infos, names, changed, name, claim_name, result, embedding,
    )
    .then_some(result_matched)
}

#[allow(clippy::too_many_arguments)]
fn verify_unmatched_utterance(
    utterance: &mut Utterance,
    infos: &mut Vec<SpeakerInfo>,
    names: &mut HashSet<String>,
    changed: &mut HashSet<String>,
    verified: &HashMap<String, Vec<(Vec<f64>, f64)>>,
    chain_prev: Option<&ChannelNeighbor>,
    verify_unmatched_remote: bool,
    embedding: &[f64],
    f0: Option<f64>,
    duration: f64,
    profiles: &[SpeakerProfile],
    reassigned: &mut usize,
    chained: &mut usize,
) -> bool {
    let mut direct_matched = false;
    if verify_unmatched_remote && may_claim_name(duration) {
        let result = match_verified_embedding(embedding, f0, profiles, infos, changed, verified);
        if result.matched {
            if let Some(name) = result.name.clone() {
                let has_matched_card = infos.iter().any(|info| info.name == name && info.matched);
                if has_matched_card || may_open_new_profile_card(utterance, result.similarity) {
                    direct_matched = true;
                    if reassign_utterance(
                        utterance, infos, names, changed, name, true, result, embedding,
                    ) {
                        *reassigned += 1;
                    }
                }
            }
        }
    }
    if !direct_matched && inherit_allowed(false, chain_prev, utterance, embedding) {
        if let Some(prev) = chain_prev {
            if utterance.speaker != prev.speaker {
                changed.insert(std::mem::replace(
                    &mut utterance.speaker,
                    prev.speaker.clone(),
                ));
                utterance.silhouette = 0.0;
                *chained += 1;
            }
        }
        return true;
    }
    false
}

fn update_verified_cards(
    infos: &mut [SpeakerInfo],
    verified: &mut HashMap<String, Vec<(Vec<f64>, f64)>>,
    changed: &HashSet<String>,
    profiles: &[SpeakerProfile],
    utterances: &[Utterance],
) {
    let mut kept = 0usize;
    let mut cleared = 0usize;
    for info in infos.iter_mut() {
        if let Some(points) = verified.remove(&info.name) {
            let (vectors, weights): (Vec<_>, Vec<_>) = points.into_iter().unzip();
            let embedding = weighted_centroid(&vectors, &weights);
            if info.matched {
                if let Some(profile) = profiles.iter().find(|profile| profile.name == info.name) {
                    info.similarity =
                        (score_speaker_similarity(&embedding, profile) * 1000.0).round() / 1000.0;
                }
            }
            info.candidates = match_single_embedding(&embedding, None, profiles)
                .candidates
                .into_iter()
                .map(|candidate| (candidate.name, candidate.similarity))
                .collect();
            info.embedding = Some(embedding);
        } else if changed.contains(&info.name) {
            // Оставшаяся речь держит центроид: иначе карточка выпадает из
            // консолидации и её фрагменты остаются отдельным спикером.
            info.similarity = 0.0;
            info.candidates.clear();
            info.matched = false;
            info.matched_name = None;
            info.matched_pack_id = None;
            info.matched_pack_name = None;
            if info.embedding.is_some()
                && utterances
                    .iter()
                    .any(|utterance| utterance.speaker == info.name)
            {
                kept += 1;
            } else {
                info.embedding = None;
                cleared += 1;
            }
        }
    }
    log::debug!(
        target: "diar",
        kept = kept,
        cleared = cleared;
        "ev=diar.verify_cards"
    );
}

pub(super) fn run(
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

#[cfg(test)]
fn run_with_embedder(
    utterances: &mut Vec<Utterance>,
    infos: &mut Vec<SpeakerInfo>,
    channels: &HashMap<usize, Vec<f32>>,
    audio: VerificationInput<'_>,
    profiles: &[SpeakerProfile],
    embed: impl FnMut(&[f32]) -> Option<Vec<f64>>,
) {
    let mut empty = HashMap::new();
    run_with_precomputed(
        utterances, infos, channels, audio, profiles, &mut empty, embed,
    );
}

type PrecomputedEmbeddings = HashMap<usize, Option<(Vec<f64>, f64, Option<f64>)>>;

fn run_with_precomputed(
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

pub(super) fn finalize_verified_utterances(
    utterances: &mut Vec<Utterance>,
    infos: &mut [SpeakerInfo],
    channels: &HashMap<usize, Vec<f32>>,
    echo: Option<&EchoEvidence>,
) {
    super::diarize::dedupe_cross_channel_with_echo(utterances, infos, channels, echo);
    // Переназначенные и открытые после отсева эха фрагменты одного голоса
    // на одном канале должны собраться обратно в цельные реплики.
    utterances.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.speaker.cmp(&b.speaker)));
    *utterances = super::diarize::merge_utterances(std::mem::take(utterances));
    for info in infos.iter_mut() {
        let members: Vec<&Utterance> = utterances
            .iter()
            .filter(|utterance| utterance.speaker == info.name)
            .collect();
        info.samples = pick_samples(&members, 3);
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{
        echo_frames, profile as base_profile, speaker_info, utt as base_utt,
    };
    use super::*;

    fn profile(name: &str, score: f64) -> SpeakerProfile {
        base_profile(name, vec![score, (1.0 - score * score).sqrt()])
    }

    fn info(name: &str, matched: bool, embedding: Vec<f64>) -> SpeakerInfo {
        let mut s = speaker_info(name, Some(0), matched, Some(embedding));
        s.id = name.to_string();
        s.matched_name = None;
        s.similarity = 0.0;
        s.silhouette = 0.0;
        s
    }

    fn utterance(start: f64, end: f64, speaker: &str) -> Utterance {
        let mut u = base_utt(start, end, speaker, Some(0), "");
        u.text.clear();
        u
    }

    fn anon_at(name: &str, similarity: f64) -> SpeakerInfo {
        let angle = similarity.clamp(-1.0, 1.0).acos();
        info(name, false, vec![angle.cos(), angle.sin(), 0.0])
    }

    fn neighbor(speaker: &str, end: f64, matched: bool) -> ChannelNeighbor {
        ChannelNeighbor {
            speaker: speaker.to_string(),
            end,
            embedding: vec![1.0, 0.0],
            matched,
        }
    }

    fn run_synthetic(
        utterances: &mut Vec<Utterance>,
        infos: &mut Vec<SpeakerInfo>,
        channel: usize,
        samples: Vec<f32>,
        profiles: &[SpeakerProfile],
        embed: impl FnMut(&[f32]) -> Option<Vec<f64>>,
    ) {
        let channels = HashMap::from([(channel, samples)]);
        let views: HashMap<usize, &[f32]> =
            channels.iter().map(|(ch, b)| (*ch, b.as_slice())).collect();
        let no_vad = HashMap::new();
        run_with_embedder(
            utterances,
            infos,
            &channels,
            VerificationInput {
                samples: &views,
                vad: &no_vad,
                segmentations: &HashMap::new(),
                echo: None,
            },
            profiles,
            embed,
        );
    }

    fn load_real_fixture_embedder(
        wav_name: &str,
    ) -> Option<(EmbeddingExtractor, Vec<f32>, Vec<f64>)> {
        let models = std::env::var_os("MR_MODELS_DIR")?;
        let model =
            std::path::PathBuf::from(models).join("diar-eres2netv2-emb/eres2netv2_emb.onnx");
        let mut extractor = EmbeddingExtractor::load(&model).expect("модель ERes2NetV2");
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../mr-ml/tests/fixtures")
            .join(wav_name);
        let samples: Vec<f32> = hound::WavReader::open(path)
            .expect("открытый WAV")
            .samples::<i16>()
            .map(|s| f32::from(s.expect("PCM")) / 32768.0)
            .collect();
        let emb = extractor.embed(&samples).expect("инференс").expect("голос");
        Some((extractor, samples, emb))
    }

    #[test]
    fn contradicts_profile_cases() {
        let ab = vec![profile("A", 0.5), profile("B", 0.8)];
        let close = vec![profile("A", 0.70), profile("B", 0.71)];
        let noisy = vec![profile("A", 0.5), profile("B", 0.5289)];
        for (assigned, profiles, margin, expected) in [
            ("A", ab.as_slice(), mr_ml::DEFAULT_MIN_MARGIN, true),
            ("B", ab.as_slice(), mr_ml::DEFAULT_MIN_MARGIN, false),
            ("A", close.as_slice(), mr_ml::DEFAULT_MIN_MARGIN, false),
            ("C", close.as_slice(), mr_ml::DEFAULT_MIN_MARGIN, false),
            (
                "A",
                &[profile("A", 0.2)][..],
                mr_ml::DEFAULT_MIN_MARGIN,
                true,
            ),
            ("A", noisy.as_slice(), SHORT_FLIP_MARGIN, false),
            ("A", noisy.as_slice(), mr_ml::DEFAULT_MIN_MARGIN, true),
            ("A", ab.as_slice(), SHORT_FLIP_MARGIN, true),
        ] {
            assert_eq!(
                contradicts(&[1.0, 0.0], assigned, profiles, margin),
                expected,
                "assigned={assigned} margin={margin}"
            );
        }
    }

    #[test]
    fn changed_card_updates_embedding_and_clears_match() {
        let mut with_speech = vec![info("A", true, vec![1.0, 0.0])];
        with_speech[0].matched_name = Some("A".to_string());
        with_speech[0].matched_pack_id = Some("pack".to_string());
        with_speech[0].matched_pack_name = Some("Pack".to_string());
        with_speech[0].similarity = 0.9;
        with_speech[0].candidates = vec![("A".to_string(), 0.9)];
        let changed = HashSet::from(["A".to_string()]);

        update_verified_cards(
            &mut with_speech,
            &mut HashMap::new(),
            &changed,
            &[],
            &[utterance(0.0, 10.0, "A")],
        );
        let card = &with_speech[0];
        assert_eq!(card.embedding, Some(vec![1.0, 0.0]));
        assert!(!card.matched && card.matched_name.is_none());
        assert!(card.matched_pack_id.is_none() && card.matched_pack_name.is_none());
        assert_eq!(card.similarity, 0.0);
        assert!(card.candidates.is_empty());

        let mut without_speech = vec![info("A", true, vec![1.0, 0.0])];
        update_verified_cards(
            &mut without_speech,
            &mut HashMap::new(),
            &changed,
            &[],
            &[utterance(0.0, 10.0, "B")],
        );
        assert!(without_speech[0].embedding.is_none() && !without_speech[0].matched);
    }

    #[test]
    fn nearest_anonymous_reuses_clear_match_and_skips_ambiguous() {
        let infos = vec![
            info("Собеседник 1", false, vec![1.0, 0.0, 0.0]),
            info("A", true, vec![1.0, 0.0, 0.0]),
            info("Другой", false, vec![0.0, 1.0, 0.0]),
        ];
        assert_eq!(
            nearest_anonymous(&infos, &[1.0, 0.0, 0.0], "Исходный"),
            Some("Собеседник 1")
        );
        assert_eq!(
            nearest_anonymous(&infos, &[0.0, 0.0, 1.0], "Исходный"),
            None
        );
        assert_eq!(
            nearest_anonymous(&infos, &[1.0, 0.0, 0.0], "Собеседник 1"),
            None
        );

        let ambiguous = vec![anon_at("Собеседник 1", 0.57), anon_at("Собеседник 2", 0.56)];
        assert_eq!(
            nearest_anonymous(&ambiguous, &[1.0, 0.0, 0.0], "Исходный"),
            None
        );

        let clear = vec![anon_at("Собеседник 1", 0.9), anon_at("Собеседник 2", 0.55)];
        assert_eq!(
            nearest_anonymous(&clear, &[1.0, 0.0, 0.0], "Исходный"),
            Some("Собеседник 1")
        );
    }

    #[test]
    fn continuation_chain_rules() {
        let matched_prev = neighbor("A", 10.0, true);
        let unmatched_prev = neighbor("A", 10.0, false);
        let close_utt = utterance(11.0, 13.0, "Собеседник 1");
        let far_utt = utterance(13.0, 15.0, "Собеседник 1");
        let other_vec = [0.3, 0.91f64.sqrt()];
        assert!(cosine_similarity(&[1.0, 0.0], &other_vec) < CHAIN_MIN_SIM);

        assert!(chain_inherit(&matched_prev, &close_utt, &[0.8, 0.6]));
        assert!(!chain_inherit(&unmatched_prev, &close_utt, &[0.8, 0.6]));
        assert!(!chain_inherit(&matched_prev, &close_utt, &other_vec));
        assert!(!chain_inherit(&matched_prev, &far_utt, &[1.0, 0.0]));

        let own = utterance(11.0, 13.0, "B");
        assert!(!inherit_allowed(
            true,
            Some(&matched_prev),
            &own,
            &[1.0, 0.0]
        ));
        assert!(inherit_allowed(
            false,
            Some(&matched_prev),
            &own,
            &[1.0, 0.0]
        ));
    }

    #[test]
    fn echo_only_region_is_not_verified_on_mic_but_kept_on_system() {
        use crate::transcribe::echo::FrameClass;
        let win = mr_ml::onnx::vad::VAD_WINDOW as f64 / 16000.0;
        let evidence = echo_frames(
            vec![FrameClass::EchoOnly; (4.0 / win).ceil() as usize],
            12.0,
        );
        let samples = vec![0.2f32; 16000 * 4];
        assert!(verification_chunk(
            &samples,
            SpeechSupport::default(),
            Some(&evidence),
            0,
            0.0,
            4.0
        )
        .is_none());
        let ch1 = verification_chunk(
            &samples,
            SpeechSupport::default(),
            Some(&evidence),
            1,
            0.0,
            4.0,
        )
        .expect("речь системного канала не режется маской эха микрофона");
        assert_eq!(ch1.len(), 16000 * 4);
    }

    #[test]
    fn verification_chunk_masks_silence_by_vad() {
        let samples = vec![0.2f32; 16000 * 4];
        let win = mr_ml::onnx::vad::VAD_WINDOW;
        let mut probs = vec![0.0f32; samples.len() / win];
        let half = probs.len() / 2;
        probs[half..].fill(1.0);
        let support = SpeechSupport {
            vad_probs: Some(&probs),
            segmentation: None,
        };
        let chunk = verification_chunk(&samples, support, None, 0, 0.0, 4.0).expect("речь есть");
        assert!((chunk.len() as f64 / 16000.0 - 2.0).abs() < 0.1);
    }

    #[test]
    fn finalize_merges_reassigned_same_channel_fragments_after_dedupe() {
        let mut u1 = utterance(0.0, 2.0, "Спикер A");
        u1.channel = Some(1);
        u1.text = "альфа бета".to_string();
        let mut echo = utterance(0.2, 2.2, "Спикер B");
        echo.channel = Some(0);
        echo.text = "альфа бета".to_string();
        let mut u2 = utterance(2.5, 4.5, "Спикер A");
        u2.channel = Some(1);
        u2.text = "гамма дельта".to_string();
        let mut delayed_echo = utterance(2.7, 5.1, "Спикер A");
        delayed_echo.channel = Some(0);
        delayed_echo.text = "гамма дельта".to_string();
        let mut next = utterance(4.7, 6.0, "Спикер B");
        next.channel = Some(1);
        next.text = "эпсилон".to_string();

        let mut utterances = vec![u1, echo, u2, delayed_echo, next];
        let mut infos = vec![
            info("Спикер A", true, vec![1.0, 0.0]),
            info("Спикер B", true, vec![0.0, 1.0]),
        ];
        infos[0].channel = Some(1);
        let channels = HashMap::from([
            (0usize, vec![0.05f32; 16000 * 7]),
            (1usize, vec![0.3f32; 16000 * 7]),
        ]);

        finalize_verified_utterances(&mut utterances, &mut infos, &channels, None);
        assert_eq!(utterances.len(), 2, "{utterances:?}");
        assert_eq!(
            (utterances[0].speaker.as_str(), utterances[0].channel),
            ("Спикер A", Some(1))
        );
        assert_eq!(utterances[0].text, "альфа бета гамма дельта");
        assert_eq!((utterances[0].start, utterances[0].end), (0.0, 4.5));
        assert!(utterances[0].end <= utterances[1].start);
        assert_eq!((infos[0].samples.len(), infos[0].samples[0].end), (1, 4.5));
    }

    #[test]
    fn short_utterance_is_adopted_by_agreeing_neighbors() {
        let mut utterances = vec![
            utterance(0.0, 2.0, "A"),
            utterance(2.5, 3.5, "B"),
            utterance(3.18, 4.09, "Микс"),
            utterance(5.64, 7.5, "A"),
        ];
        utterances[1].channel = Some(1);
        let infos = vec![info("A", true, vec![1.0, 0.0, 0.0])];
        assert_eq!(
            adopt_short_between_matched_neighbors(&mut utterances, &infos, &HashSet::new()),
            1
        );
        assert_eq!(
            (utterances[2].speaker.as_str(), utterances[2].silhouette),
            ("A", 0.0)
        );
    }

    #[test]
    fn disagreeing_and_unmatched_neighbors_do_not_adopt_short_utterance() {
        let mut different = vec![
            utterance(0.0, 2.0, "A"),
            utterance(3.0, 3.8, "Микс"),
            utterance(5.0, 7.0, "B"),
        ];
        let matched_both = vec![
            info("A", true, vec![1.0, 0.0, 0.0]),
            info("B", true, vec![0.0, 1.0, 0.0]),
        ];
        assert_eq!(
            adopt_short_between_matched_neighbors(&mut different, &matched_both, &HashSet::new()),
            0
        );
        assert_eq!(different[1].speaker, "Микс");

        let mut unmatched = vec![
            utterance(0.0, 2.0, "A"),
            utterance(3.0, 3.8, "Микс"),
            utterance(5.0, 7.0, "A"),
        ];
        let anon = vec![info("A", false, vec![1.0, 0.0, 0.0])];
        assert_eq!(
            adopt_short_between_matched_neighbors(&mut unmatched, &anon, &HashSet::new()),
            0
        );
        assert_eq!(unmatched[1].speaker, "Микс");
    }

    #[test]
    fn abandoned_mix_card_is_adopted_but_stable_matched_card_is_not() {
        let base = vec![
            utterance(0.0, 2.0, "B"),
            utterance(3.0, 3.8, "Микс"),
            utterance(5.0, 7.0, "B"),
        ];
        let infos = vec![
            info("B", true, vec![1.0, 0.0, 0.0]),
            info("Микс", true, vec![0.0, 1.0, 0.0]),
        ];
        let abandoned = HashSet::from(["Микс".to_string()]);

        let mut adopted = base.clone();
        assert_eq!(
            adopt_short_between_matched_neighbors(&mut adopted, &infos, &abandoned),
            1
        );
        assert_eq!(adopted[1].speaker, "B");

        let mut stable = base;
        assert_eq!(
            adopt_short_between_matched_neighbors(&mut stable, &infos, &HashSet::new()),
            0
        );
        assert_eq!(stable[1].speaker, "Микс");
    }

    #[test]
    fn real_voice_relabels_utterance_and_rebuilds_its_sample() {
        let Some((mut extractor, samples, own)) =
            load_real_fixture_embedder("speaker1_a_cn_16k.wav")
        else {
            return;
        };
        let fixtures =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../mr-ml/tests/fixtures");
        let other: Vec<f32> = hound::WavReader::open(fixtures.join("speaker2_a_cn_16k.wav"))
            .expect("открытый WAV")
            .samples::<i16>()
            .map(|s| f32::from(s.expect("PCM")) / 32768.0)
            .collect();
        let alien = extractor.embed(&other).expect("инференс").expect("голос B");
        let mut a = profile("A", 0.5);
        a.embedding = own;
        let mut b = profile("B", 0.5);
        b.embedding = alien;
        let profiles = vec![a, b];
        let duration = samples.len() as f64 / 16000.0;
        let mut u = base_utt(0.0, duration, "B", Some(1), "раз два");
        u.silhouette = 0.7;
        let mut echo = u.clone();
        echo.channel = Some(0);
        let mut utterances = vec![echo, u];
        let mut card = info("B", true, vec![]);
        card.channel = Some(1);
        card.matched_name = Some("B".to_string());
        card.similarity = 0.99;
        card.silhouette = 0.7;
        card.embedding = None;
        card.total_speech_sec = duration;
        let mut infos = vec![card];
        let quiet: Vec<f32> = samples.iter().map(|s| s * 0.35).collect();
        let channels = HashMap::from([(0, quiet), (1, samples)]);
        let views: HashMap<usize, &[f32]> =
            channels.iter().map(|(c, s)| (*c, s.as_slice())).collect();
        let no_vad = HashMap::new();
        run(
            &mut utterances,
            &mut infos,
            &channels,
            VerificationInput {
                samples: &views,
                vad: &no_vad,
                segmentations: &HashMap::new(),
                echo: None,
            },
            &mut Some(extractor),
            &profiles,
        );
        super::super::diarize::refresh_speaker_stats(&mut infos, &utterances);
        assert_eq!(utterances.len(), 1);
        assert_eq!(
            (
                utterances[0].speaker.as_str(),
                utterances[0].text.as_str(),
                utterances[0].end,
                utterances[0].channel
            ),
            ("A", "раз два", duration, Some(1))
        );
        assert_eq!(infos.len(), 1);
        assert!(infos[0].matched && infos[0].samples[0].channel == Some(1));
        assert!((infos[0].similarity - 1.0).abs() < 0.001);
    }

    #[test]
    fn noisy_below_threshold_matched_cluster_is_not_split_into_phantom() {
        let mild_noise = vec![profile("A", 0.43), profile("B", 0.41)];
        let unmatched = match_single_embedding(&[1.0, 0.0], None, &mild_noise);
        assert!(!unmatched.matched);
        assert!(!should_split_matched_card(
            &[1.0, 0.0],
            "A",
            &mild_noise,
            &unmatched,
            mr_ml::DEFAULT_MIN_MARGIN
        ));

        let unsupported = vec![profile("A", 0.2)];
        let empty = match_single_embedding(&[1.0, 0.0], None, &unsupported);
        assert!(should_split_matched_card(
            &[1.0, 0.0],
            "A",
            &unsupported,
            &empty,
            mr_ml::DEFAULT_MIN_MARGIN
        ));

        let ambiguous_alt = vec![
            profile("A", 0.45),
            profile("B", 0.55),
            profile("C", 0.53),
            profile("D", 0.51),
            profile("E", 0.49),
        ];
        assert!(contradicts(
            &[1.0, 0.0],
            "A",
            &ambiguous_alt,
            mr_ml::DEFAULT_MIN_MARGIN
        ));
        let tied = match_single_embedding(&[1.0, 0.0], None, &ambiguous_alt);
        assert!(!tied.matched && tied.name.is_none());
        assert!(should_split_matched_card(
            &[1.0, 0.0],
            "A",
            &ambiguous_alt,
            &tied,
            mr_ml::DEFAULT_MIN_MARGIN
        ));
    }

    #[test]
    fn real_voice_matches_unmatched_remote_cluster_utterance() {
        let Some((extractor, samples, own)) = load_real_fixture_embedder("speaker1_a_cn_16k.wav")
        else {
            return;
        };
        let mut a = profile("A", 0.5);
        a.embedding = own;
        let duration = samples.len() as f64 / 16000.0;
        let mut utterances = vec![base_utt(0.0, duration, "Собеседник 1", Some(1), "раз два")];
        let mut card = info("Собеседник 1", false, vec![0.0; mr_ml::EMBEDDING_DIM]);
        card.channel = Some(1);
        let mut infos = vec![card];
        let channels = HashMap::from([(1, samples)]);
        let views: HashMap<usize, &[f32]> =
            channels.iter().map(|(c, s)| (*c, s.as_slice())).collect();
        let no_vad = HashMap::new();
        run(
            &mut utterances,
            &mut infos,
            &channels,
            VerificationInput {
                samples: &views,
                vad: &no_vad,
                segmentations: &HashMap::new(),
                echo: None,
            },
            &mut Some(extractor),
            &[a],
        );
        super::super::diarize::refresh_speaker_stats(&mut infos, &utterances);
        assert_eq!(utterances[0].speaker, "A");
        assert_eq!(infos.len(), 1);
        assert!(infos[0].matched);
    }

    #[test]
    fn partial_split_of_unmatched_remote_cluster_keeps_remaining_embedding_and_candidates() {
        let profiles = vec![profile("A", 1.0)];
        let mut utterances = vec![
            base_utt(0.0, 2.5, "Собеседник 1", Some(1), "раз два"),
            base_utt(5.0, 7.5, "Собеседник 1", Some(1), "три четыре"),
        ];
        let mut card = info("Собеседник 1", false, vec![0.8, 0.6]);
        card.channel = Some(1);
        let mut infos = vec![card];
        let mut samples = vec![0.2f32; 16000 * 8];
        samples[16000 * 5..].fill(-0.2);
        let remaining_vec = vec![0.42, (1.0f64 - 0.42 * 0.42).sqrt()];
        let embed_vec = remaining_vec.clone();
        run_synthetic(
            &mut utterances,
            &mut infos,
            1,
            samples,
            &profiles,
            move |chunk| {
                if chunk[0] > 0.0 {
                    Some(vec![1.0, 0.0])
                } else {
                    Some(embed_vec.clone())
                }
            },
        );
        super::super::diarize::refresh_speaker_stats(&mut infos, &utterances);

        assert_eq!(
            (
                utterances.len(),
                utterances[0].speaker.as_str(),
                utterances[1].speaker.as_str()
            ),
            (2, "A", "Собеседник 1")
        );
        let remaining = infos
            .iter()
            .find(|i| i.name == "Собеседник 1")
            .expect("карточка");
        assert!(!remaining.matched);
        let rem_emb = remaining.embedding.as_ref().expect("эмбеддинг");
        assert!(cosine_similarity(rem_emb, &remaining_vec) > 0.9999);
        assert_eq!(remaining.candidates.len(), 1);
        assert_eq!(remaining.candidates[0].0, "A");
    }

    #[test]
    fn colliding_unmatched_label_cannot_claim_short_flip_and_upgrades_on_full_match() {
        let profiles = vec![profile("A", 1.0), profile("B", 0.0)];
        let mut utterances = vec![
            base_utt(0.0, 1.7, "A", Some(1), "короткая"),
            base_utt(5.0, 7.5, "A", Some(1), "длинная"),
        ];
        let mut card_a = info("A", true, vec![1.0, 0.0]);
        card_a.channel = Some(1);
        let mut card_b = info("B", false, vec![1.0, 0.0]);
        card_b.channel = Some(1);
        let mut infos = vec![card_a, card_b];
        run_synthetic(
            &mut utterances,
            &mut infos,
            1,
            vec![0.2f32; 16000 * 8],
            &profiles,
            |_| Some(vec![0.0, 1.0]),
        );

        assert_eq!(utterances[0].speaker, "Собеседник 1");
        assert_eq!(utterances[1].speaker, "B");
        assert!(infos.iter().find(|i| i.name == "B").expect("B").matched);
    }

    #[test]
    fn unmatched_remote_long_utterance_prefers_direct_profile_over_chain_inherit() {
        let profiles = vec![profile("A", 1.0), profile("B", 0.55)];
        let mut utterances = vec![
            base_utt(0.0, 2.5, "A", Some(1), "первая"),
            base_utt(3.0, 5.5, "Собеседник 1", Some(1), "вторая"),
            base_utt(6.7, 8.4, "Собеседник 2", Some(1), "третья"),
        ];
        let mut card_a = info("A", true, vec![1.0, 0.0]);
        card_a.channel = Some(1);
        let b_emb = vec![0.55, (1.0f64 - 0.55 * 0.55).sqrt()];
        let mut card_u1 = info("Собеседник 1", false, b_emb.clone());
        card_u1.channel = Some(1);
        let mut card_u2 = info("Собеседник 2", false, b_emb);
        card_u2.channel = Some(1);
        let mut infos = vec![card_a, card_u1, card_u2];
        let mut samples = vec![0.2f32; 16000 * 9];
        samples[16000 * 3..].fill(-0.2);
        let b_vec = profiles[1].embedding.clone();
        run_synthetic(
            &mut utterances,
            &mut infos,
            1,
            samples,
            &profiles,
            |chunk| {
                if chunk[0] > 0.0 {
                    Some(vec![1.0, 0.0])
                } else {
                    Some(b_vec.clone())
                }
            },
        );

        assert_eq!(
            (
                utterances[0].speaker.as_str(),
                utterances[1].speaker.as_str(),
                utterances[2].speaker.as_str()
            ),
            ("A", "B", "B")
        );
    }

    fn axis_vec(first: f64, dim: usize) -> Vec<f64> {
        let mut v = vec![0.0; 8];
        v[0] = first;
        if dim != 0 {
            v[dim] = (1.0 - first * first).sqrt();
        }
        v
    }

    fn axis_profile(name: &str, first: f64, dim: usize) -> SpeakerProfile {
        base_profile(name, axis_vec(first, dim))
    }

    fn cohort_rejected_profiles() -> Vec<SpeakerProfile> {
        let mut a = axis_profile("A", 0.58, 1);
        a.pack_id = "pack-1".to_string();
        a.pack_name = "Пакет 1".to_string();
        vec![
            a,
            axis_profile("B", 0.56, 2),
            axis_profile("C", 0.53, 3),
            axis_profile("D", 0.52, 4),
            axis_profile("E", 0.51, 5),
        ]
    }

    fn match_verified(
        embedding: &[f64],
        profiles: &[SpeakerProfile],
        infos: &[SpeakerInfo],
    ) -> ClusterMatch {
        match_verified_embedding(
            embedding,
            None,
            profiles,
            infos,
            &HashSet::new(),
            &HashMap::new(),
        )
    }

    #[test]
    fn cohort_rejected_candidate_is_confirmed_by_local_matched_card() {
        let profiles = cohort_rejected_profiles();
        let query = axis_vec(1.0, 0);
        assert!(!match_single_embedding(&query, None, &profiles).matched);

        let infos = vec![info("A", true, axis_vec(0.71, 1))];
        let fallback = match_verified(&query, &profiles, &infos);
        assert!(fallback.matched);
        assert_eq!(fallback.name.as_deref(), Some("A"));
        assert_eq!(fallback.pack_id.as_deref(), Some("pack-1"));
        assert_eq!(fallback.pack_name.as_deref(), Some("Пакет 1"));
    }

    #[test]
    fn cohort_rejected_fallback_requires_confirmed_local_card_and_cosine() {
        let profiles = cohort_rejected_profiles();
        let query = axis_vec(1.0, 0);
        let mut no_emb = info("A", true, query.clone());
        no_emb.embedding = None;
        for infos in [
            vec![info("A", true, axis_vec(0.50, 1))],
            vec![info("B", true, query.clone())],
            vec![info("A", false, query.clone())],
            vec![no_emb],
            vec![],
        ] {
            assert!(!match_verified(&query, &profiles, &infos).matched);
        }
    }

    #[test]
    fn local_card_fallback_never_bypasses_similarity_or_margin() {
        let query = axis_vec(1.0, 0);
        let infos = vec![info("A", true, query.clone())];
        for profiles in [
            vec![axis_profile("A", 0.44, 1)],
            vec![axis_profile("A", 0.4496, 1)],
            vec![axis_profile("A", 0.55, 1), axis_profile("B", 0.54, 2)],
            vec![
                axis_profile("A", 0.55, 1),
                axis_profile("B", 0.5354, 2),
                axis_profile("C", 0.53, 3),
                axis_profile("D", 0.52, 4),
                axis_profile("E", 0.51, 5),
            ],
        ] {
            assert!(!match_verified(&query, &profiles, &infos).matched);
        }
    }

    #[test]
    fn abandoned_matched_card_cannot_confirm_cohort_rejected_fallback() {
        let profiles = cohort_rejected_profiles();
        let query = axis_vec(1.0, 0);
        let a_local = axis_vec(0.71, 1);
        let changed = HashSet::from(["A".to_string()]);
        let infos = vec![info("A", true, a_local.clone())];
        assert!(
            !match_verified_embedding(&query, None, &profiles, &infos, &changed, &HashMap::new())
                .matched
        );
        let active_verified = HashMap::from([("A".to_string(), vec![(a_local.clone(), 3.0)])]);
        assert!(
            match_verified_embedding(&query, None, &profiles, &infos, &changed, &active_verified)
                .matched
        );

        let mut utterances = vec![
            base_utt(0.0, 3.0, "A", Some(1), ""),
            base_utt(5.0, 9.0, "Собеседник 1", Some(1), ""),
        ];
        let mut run_infos = vec![
            {
                let mut c = info("A", true, a_local);
                c.channel = Some(1);
                c
            },
            {
                let mut c = info("B", true, axis_vec(0.0, 2));
                c.channel = Some(1);
                c
            },
            {
                let mut c = info("Собеседник 1", false, axis_vec(0.5, 6));
                c.channel = Some(1);
                c
            },
        ];
        let mut samples = vec![0.2f32; 16000 * 10];
        samples[16000 * 4..].fill(-0.2);
        run_synthetic(
            &mut utterances,
            &mut run_infos,
            1,
            samples,
            &profiles,
            move |chunk| {
                if chunk[0] > 0.0 {
                    Some(axis_vec(0.0, 2))
                } else {
                    Some(query.clone())
                }
            },
        );

        assert_eq!(
            (
                utterances[0].speaker.as_str(),
                utterances[1].speaker.as_str()
            ),
            ("B", "Собеседник 1")
        );
        assert!(!run_infos.iter().any(|i| i.name == "A" && i.matched));
    }

    #[test]
    fn both_verification_branches_use_local_card_fallback() {
        let profiles = cohort_rejected_profiles();
        let query = axis_vec(1.0, 0);
        let a_local = axis_vec(0.71, 1);
        let mut utterances = vec![
            base_utt(0.0, 3.0, "A", Some(1), ""),
            base_utt(5.0, 9.0, "B", Some(1), ""),
            base_utt(11.0, 15.0, "Собеседник 1", Some(1), ""),
        ];
        let mut infos = vec![
            {
                let mut c = info("A", true, a_local.clone());
                c.channel = Some(1);
                c
            },
            {
                let mut c = info("B", true, axis_vec(0.0, 2));
                c.channel = Some(1);
                c
            },
            {
                let mut c = info("Собеседник 1", false, axis_vec(0.5, 6));
                c.channel = Some(1);
                c
            },
        ];
        let mut samples = vec![0.2f32; 16000 * 16];
        samples[16000 * 4..].fill(-0.2);
        run_synthetic(
            &mut utterances,
            &mut infos,
            1,
            samples,
            &profiles,
            move |chunk| {
                if chunk[0] > 0.0 {
                    Some(a_local.clone())
                } else {
                    Some(query.clone())
                }
            },
        );

        assert_eq!(utterances.len(), 3);
        assert!(utterances.iter().all(|u| u.speaker == "A"));
        assert!(infos
            .iter()
            .find(|i| i.name == "A")
            .is_some_and(|i| i.matched));
        assert!(infos
            .iter()
            .find(|i| i.name == "B")
            .is_some_and(|i| !i.matched && i.embedding.is_none()));
        assert!(infos
            .iter()
            .find(|i| i.name == "Собеседник 1")
            .is_some_and(|i| !i.matched && i.embedding.is_none()));
    }

    #[test]
    fn single_short_unmatched_split_reverts_to_matched_card() {
        let profiles = vec![axis_profile("A", 1.0, 0)];
        let a_vec = axis_vec(1.0, 0);
        let outlier = axis_vec(0.0, 1);
        let mut u1 = utterance(9.0, 11.5, "A");
        u1.silhouette = 0.25;
        let mut utterances = vec![utterance(0.0, 4.0, "A"), u1, utterance(17.0, 21.0, "A")];
        let mut infos = vec![info("A", true, a_vec.clone())];
        let mut samples = vec![0.2f32; 16000 * 22];
        samples[16000 * 9..16000 * 12].fill(-0.2);
        run_synthetic(
            &mut utterances,
            &mut infos,
            0,
            samples,
            &profiles,
            move |chunk| {
                if chunk[0] < 0.0 {
                    Some(outlier.clone())
                } else {
                    Some(a_vec.clone())
                }
            },
        );

        assert_eq!(infos.len(), 1);
        assert!(infos[0].matched && infos[0].name == "A");
        assert!(utterances.iter().all(|u| u.speaker == "A"));
        assert_eq!(utterances[1].silhouette, 0.25);
    }

    #[test]
    fn repeated_unmatched_splits_keep_new_anonymous_card() {
        let profiles = vec![axis_profile("A", 1.0, 0)];
        let a_vec = axis_vec(1.0, 0);
        let guest = axis_vec(0.0, 1);
        let mut utterances = vec![
            utterance(0.0, 4.0, "A"),
            utterance(9.0, 11.5, "A"),
            utterance(17.0, 19.5, "A"),
        ];
        let mut infos = vec![info("A", true, a_vec.clone())];
        let mut samples = vec![0.2f32; 16000 * 20];
        samples[16000 * 9..16000 * 20].fill(-0.2);
        run_synthetic(
            &mut utterances,
            &mut infos,
            0,
            samples,
            &profiles,
            move |chunk| {
                if chunk[0] < 0.0 {
                    Some(guest.clone())
                } else {
                    Some(a_vec.clone())
                }
            },
        );

        assert_eq!(infos.len(), 2);
        assert_eq!(
            utterances
                .iter()
                .map(|u| u.speaker.as_str())
                .collect::<Vec<_>>(),
            vec!["A", "Собеседник 1", "Собеседник 1"]
        );
    }

    #[test]
    fn short_phrase_mid_sim_does_not_open_new_profile_card() {
        let a_vec = vec![1.0, 0.0, 0.0, 0.0];
        let b_mid = vec![0.0, 0.52, (1.0f64 - 0.52 * 0.52).sqrt(), 0.0];
        let b_high = vec![0.0, 0.65, (1.0f64 - 0.65 * 0.65).sqrt(), 0.0];
        let q_b = vec![0.0, 1.0, 0.0, 0.0];

        let run_case = |b_emb: Vec<f64>, text: &str, existing_b: bool| -> String {
            let profiles = vec![base_profile("A", a_vec.clone()), base_profile("B", b_emb)];
            let mut utterances = vec![
                base_utt(
                    0.0,
                    6.0,
                    "A",
                    Some(0),
                    "длинная первая реплика основного спикера",
                ),
                base_utt(8.0, 14.0, "A", Some(0), text),
            ];
            let mut infos = vec![info("A", true, a_vec.clone())];
            if existing_b {
                infos.push(info("B", true, q_b.clone()));
            }
            let mut samples = vec![0.2f32; 16000 * 15];
            samples[16000 * 8..].fill(-0.2);
            let a_copy = a_vec.clone();
            let q_copy = q_b.clone();
            run_synthetic(
                &mut utterances,
                &mut infos,
                0,
                samples,
                &profiles,
                move |chunk| {
                    if chunk[0] < 0.0 {
                        Some(q_copy.clone())
                    } else {
                        Some(a_copy.clone())
                    }
                },
            );
            utterances[1].speaker.clone()
        };

        assert_eq!(
            run_case(b_mid.clone(), "раз два три", false),
            "Собеседник 1"
        );
        assert_eq!(
            run_case(b_mid.clone(), "раз два три четыре пять шесть", false),
            "B"
        );
        assert_eq!(run_case(b_high, "раз два три", false), "B");
        assert_eq!(run_case(b_mid, "раз два три", true), "B");
    }
}
