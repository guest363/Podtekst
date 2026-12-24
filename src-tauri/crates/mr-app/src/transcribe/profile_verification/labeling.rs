use std::collections::{HashMap, HashSet};

use mr_ml::{cosine_similarity, score_speaker_similarity, ClusterMatch, SpeakerProfile};

use super::super::diarize::MIN_NAMED_CLEAN_SEC;
use super::super::{SpeakerInfo, Utterance};
use super::cards::{match_verified_embedding, reassign_utterance};
use super::MIN_VERIFY_SEC;

/// Та же граница «один голос», что в `reconcile_channels`; иначе каждая спорная реплика плодит карточку.
const ANON_MERGE_SIM: f64 = 0.55;
/// Замер живой записи: короткое «угу» 0.91 с зажато соседями того же канала
/// (паузы 1.18/1.55 с на акустической стадии); пословная атрибуция сдвигает
/// границу следующей реплики до 2.08 с, поэтому допуск 2.2 с.
const ADOPT_PAUSE_SEC: f64 = 2.2;
/// Замер `ERes2NetV2` на фронтенд-канале живой записи: соседние куски одного
/// голоса с паузами 0.72–0.78 с — cos 0.6267–0.7606, реплики разных голосов — ≤ 0.378.
pub(super) const CHAIN_PAUSE_SEC: f64 = 1.5;
const CHAIN_MIN_SIM: f64 = 0.5;
/// Замер живой записи: ложный переворот реплики 1.7 с — маржа 0.0289, настоящие
/// перевороты — маржа 0.30+; на коротких кусках переворачивает только уверенная смена.
const SHORT_FLIP_SEC: f64 = 3.0;
pub(super) const SHORT_FLIP_MARGIN: f64 = 0.06;
/// Ниже этого сходства со своим профилем карточка точно чужая, даже если
/// альтернативного совпадения в базе голосов нет.
const MIN_CLUSTER_KEEP_SIM: f64 = 0.30;

const SHORT_NEW_CARD_MIN_WORDS: usize = 5;
const SHORT_NEW_CARD_MIN_SIM: f64 = 0.60;

fn may_open_new_profile_card(utterance: &Utterance, similarity: f64) -> bool {
    let words = utterance.text.split_whitespace().count();
    words == 0 || words >= SHORT_NEW_CARD_MIN_WORDS || similarity >= SHORT_NEW_CARD_MIN_SIM
}

pub(super) struct ChannelNeighbor {
    pub(super) speaker: String,
    pub(super) end: f64,
    pub(super) embedding: Vec<f64>,
    pub(super) matched: bool,
}

pub(super) fn nearest_anonymous<'a>(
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

pub(super) fn adopt_short_between_matched_neighbors(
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

pub(super) fn chain_inherit(
    prev: &ChannelNeighbor,
    utterance: &Utterance,
    embedding: &[f64],
) -> bool {
    prev.matched
        && utterance.start - prev.end <= CHAIN_PAUSE_SEC
        && cosine_similarity(&prev.embedding, embedding) >= CHAIN_MIN_SIM
}

/// Наследование — свидетельство соседа; у реплики со своей подтверждённой
/// карточкой оно сильнее собственного замера и схлопывает двух людей в одного.
pub(super) fn inherit_allowed(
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
    duration >= MIN_NAMED_CLEAN_SEC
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

pub(super) fn contradicts(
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

pub(super) fn should_split_matched_card(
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

#[allow(clippy::too_many_arguments)]
pub(super) fn verify_matched_card(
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
pub(super) fn verify_unmatched_utterance(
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
