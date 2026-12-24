use std::collections::{HashMap, HashSet};

use mr_ml::{
    cosine_similarity, f0_incompatible, is_single_sample_profile, match_voiceprints_matrix_with_f0,
    score_speaker_similarity, weighted_centroid, ClusterMatch, SpeakerProfile,
    SINGLE_PROTOTYPE_THRESHOLD,
};

use super::super::diarize::{dedupe_cross_channel_with_echo, merge_utterances, pick_samples};
use super::super::echo::EchoEvidence;
use super::super::{SpeakerInfo, Utterance};
pub(super) fn match_single_embedding(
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
pub(super) fn match_verified_embedding(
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
pub(super) fn reassign_utterance(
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

pub(super) fn update_verified_cards(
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

pub fn finalize_verified_utterances(
    utterances: &mut Vec<Utterance>,
    infos: &mut [SpeakerInfo],
    channels: &HashMap<usize, Vec<f32>>,
    echo: Option<&EchoEvidence>,
) {
    dedupe_cross_channel_with_echo(utterances, infos, channels, echo);
    // Переназначенные и открытые после отсева эха фрагменты одного голоса
    // на одном канале должны собраться обратно в цельные реплики.
    utterances.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.speaker.cmp(&b.speaker)));
    *utterances = merge_utterances(std::mem::take(utterances));
    for info in infos.iter_mut() {
        let members: Vec<&Utterance> = utterances
            .iter()
            .filter(|utterance| utterance.speaker == info.name)
            .collect();
        info.samples = pick_samples(&members, 3);
    }
}
