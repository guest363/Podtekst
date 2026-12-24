use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use mr_ml::cluster::CENTROID_MERGE_SIM;
use mr_ml::{cosine_similarity, weighted_centroid, HIGH_CONFIDENCE_THRESHOLD};

use crate::transcribe::{SpeakerInfo, Utterance};

use super::super::super::core::POST_ASSIGN_MERGE_SIM;
use super::super::super::pick_samples;

use super::{CardStats, Target};

pub(super) fn card_stats(infos: &[SpeakerInfo], utterances: &[Utterance]) -> Vec<CardStats> {
    let index: HashMap<&str, Vec<usize>> = {
        let mut index: HashMap<&str, Vec<usize>> = HashMap::new();
        for (card, info) in infos.iter().enumerate() {
            index.entry(info.name.as_str()).or_default().push(card);
        }
        index
    };
    let mut channels: Vec<HashMap<Option<i32>, f64>> = vec![HashMap::new(); infos.len()];
    for utterance in utterances {
        let Some(cards) = index.get(utterance.speaker.as_str()) else {
            continue;
        };
        for &card in cards {
            *channels[card].entry(utterance.channel).or_insert(0.0) +=
                (utterance.end - utterance.start).max(0.0);
        }
    }
    channels
        .into_iter()
        .map(|channels| {
            let mut speech = 0.0;
            let mut dominant = None;
            for (&channel, &seconds) in &channels {
                speech += seconds;
                let better = match dominant {
                    None => true,
                    Some((best_seconds, best_channel)) => match seconds.total_cmp(&best_seconds) {
                        Ordering::Greater => true,
                        Ordering::Equal => channel_key(channel) < channel_key(best_channel),
                        Ordering::Less => false,
                    },
                };
                if better {
                    dominant = Some((seconds, channel));
                }
            }
            CardStats {
                speech,
                dominant: dominant.and_then(|(_, channel)| channel),
            }
        })
        .collect()
}

fn channel_key(channel: Option<i32>) -> (bool, i32) {
    (channel.is_none(), channel.unwrap_or(i32::MAX))
}

pub(super) fn group_cards(
    infos: &[SpeakerInfo],
    stats: &[CardStats],
    order: &[usize],
) -> Vec<Vec<usize>> {
    let mut groups: Vec<Vec<usize>> = Vec::new();
    for &index in order {
        let Some(embedding) = infos[index].embedding.as_deref() else {
            continue;
        };
        let channel = stats[index].dominant;
        if let Some(group) = groups.iter_mut().find(|group| {
            stats[group[0]].dominant == channel
                && group.iter().all(|&member| {
                    infos[member].embedding.as_deref().is_some_and(|other| {
                        cosine_similarity(embedding, other) >= POST_ASSIGN_MERGE_SIM
                    })
                })
        }) {
            group.push(index);
        } else {
            groups.push(vec![index]);
        }
    }
    // Вторым проходом, чтобы слабый хвост (0.70) не блокировал полную связь (0.89) уверенной карточки.
    for i in 1..groups.len() {
        if groups[i].len() != 1 {
            continue;
        }
        let index = groups[i][0];
        let weak_tail =
            !infos[index].matched || infos[index].similarity < HIGH_CONFIDENCE_THRESHOLD;
        if !weak_tail {
            continue;
        }
        let Some(embedding) = infos[index].embedding.as_deref() else {
            continue;
        };
        let channel = stats[index].dominant;
        if let Some(target) = (0..i).find(|&j| {
            !groups[j].is_empty()
                && stats[groups[j][0]].dominant == channel
                && infos[groups[j][0]]
                    .embedding
                    .as_deref()
                    .is_some_and(|anchor| {
                        cosine_similarity(embedding, anchor) >= CENTROID_MERGE_SIM
                    })
                && stats[index].speech
                    <= 0.10 * groups[j].iter().map(|&m| stats[m].speech).sum::<f64>()
        }) {
            groups[target].push(index);
            groups[i].clear();
        }
    }
    groups.retain(|group| group.len() >= 2);
    groups
}

pub(super) fn resolve_target(
    infos: &[SpeakerInfo],
    stats: &[CardStats],
    group: &[usize],
    is_stereo: bool,
) -> Option<Target> {
    let mut confidence: HashMap<&str, f64> = HashMap::new();
    for &index in group {
        let info = &infos[index];
        if !info.matched {
            continue;
        }
        let name = info.matched_name.as_deref().unwrap_or(info.name.as_str());
        confidence
            .entry(name)
            .and_modify(|score| *score = score.max(info.similarity))
            .or_insert(info.similarity);
    }
    let anonymous_speech: f64 = group
        .iter()
        .filter(|&&index| !infos[index].matched)
        .map(|&index| stats[index].speech)
        .sum();
    let total_speech: f64 = group.iter().map(|&index| stats[index].speech).sum();
    let substantial_anonymous = anonymous_speech >= 2.0 && anonymous_speech >= 0.25 * total_speech;
    if confidence.is_empty() {
        return Some(anonymous_target(infos, stats, group, is_stereo));
    }
    if confidence.len() == 1 {
        if let Some((&name, &similarity)) = confidence.iter().next() {
            if similarity >= HIGH_CONFIDENCE_THRESHOLD || !substantial_anonymous {
                return Some(named_target(infos, stats, group, name, similarity));
            }
        }
        return Some(anonymous_target(infos, stats, group, is_stereo));
    }
    let confident = confidence
        .values()
        .filter(|&&score| score >= HIGH_CONFIDENCE_THRESHOLD)
        .count();
    if confident > 1 {
        return None;
    }
    if confident == 0 {
        return Some(anonymous_target(infos, stats, group, is_stereo));
    }
    let (&name, &similarity) = confidence
        .iter()
        .find(|(_, &score)| score >= HIGH_CONFIDENCE_THRESHOLD)?;
    Some(named_target(infos, stats, group, name, similarity))
}

fn named_target(
    infos: &[SpeakerInfo],
    stats: &[CardStats],
    group: &[usize],
    name: &str,
    similarity: f64,
) -> Target {
    let index = group
        .iter()
        .copied()
        .filter(|&index| {
            infos[index]
                .matched_name
                .as_deref()
                .unwrap_or(infos[index].name.as_str())
                == name
        })
        .max_by(|&a, &b| stats[a].speech.total_cmp(&stats[b].speech))
        .unwrap_or(group[0]);
    Target {
        index,
        name: name.to_string(),
        matched: true,
        similarity,
    }
}

fn anonymous_target(
    infos: &[SpeakerInfo],
    stats: &[CardStats],
    group: &[usize],
    is_stereo: bool,
) -> Target {
    if let Some(index) = group.iter().copied().find(|&index| !infos[index].matched) {
        return Target {
            index,
            name: infos[index].name.clone(),
            matched: false,
            similarity: 0.0,
        };
    }
    let prefix = if is_stereo && stats[group[0]].dominant == Some(0) {
        "Участник"
    } else {
        "Собеседник"
    };
    let mut used: HashSet<&str> = infos.iter().map(|info| info.name.as_str()).collect();
    used.extend(
        infos
            .iter()
            .flat_map(|info| info.candidates.iter().map(|(name, _)| name.as_str())),
    );
    used.extend(infos.iter().filter_map(|info| info.matched_name.as_deref()));
    let index = group
        .iter()
        .copied()
        .max_by(|&a, &b| stats[a].speech.total_cmp(&stats[b].speech))
        .unwrap_or(group[0]);
    let mut n = 1usize;
    loop {
        let name = format!("{prefix} {n}");
        if !used.contains(name.as_str()) {
            return Target {
                index,
                name,
                matched: false,
                similarity: 0.0,
            };
        }
        n += 1;
    }
}

pub(super) fn apply_group(
    infos: &mut [SpeakerInfo],
    utterances: &mut [Utterance],
    stats: &[CardStats],
    group: &[usize],
    target: &Target,
) -> usize {
    let target_old = infos[target.index].name.clone();
    let mut absorbed_names: HashSet<String> = group
        .iter()
        .copied()
        .filter(|&index| index != target.index)
        .map(|index| infos[index].name.clone())
        .collect();
    if target_old != target.name {
        absorbed_names.insert(target_old);
    }
    let mut moved = 0usize;
    for utterance in utterances.iter_mut() {
        if utterance.speaker != target.name && absorbed_names.contains(utterance.speaker.as_str()) {
            utterance.speaker.clone_from(&target.name);
            utterance.silhouette = 0.0;
            moved += 1;
        }
    }
    let target_utterances: Vec<&Utterance> = utterances
        .iter()
        .filter(|utterance| utterance.speaker == target.name)
        .collect();
    let samples = pick_samples(&target_utterances, 3);
    let mut vectors = Vec::new();
    let mut weights = Vec::new();
    let mut candidates: HashMap<String, (String, f64)> = HashMap::new();
    let mut silhouette = 0.0;
    let mut speech = 0.0;
    for &index in group {
        let info = &infos[index];
        if let Some(embedding) = &info.embedding {
            vectors.push(embedding.clone());
            weights.push(stats[index].speech.max(0.1));
        }
        silhouette += info.silhouette * stats[index].speech;
        speech += stats[index].speech;
        for (name, score) in &info.candidates {
            candidates
                .entry(name.to_lowercase())
                .and_modify(|entry| entry.1 = entry.1.max(*score))
                .or_insert_with(|| (name.clone(), *score));
        }
    }
    let mut merged = infos[target.index].clone();
    merged.name.clone_from(&target.name);
    merged.matched = target.matched;
    merged.similarity = target.similarity;
    if target.matched {
        merged.matched_name = Some(target.name.clone());
    } else {
        merged.matched_name = None;
        merged.matched_pack_id = None;
        merged.matched_pack_name = None;
    }
    merged.channel = stats[target.index].dominant.or(merged.channel);
    merged.embedding = if vectors.is_empty() {
        None
    } else {
        Some(weighted_centroid(&vectors, &weights))
    };
    let mut candidates: Vec<(String, f64)> = candidates.into_values().collect();
    candidates.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    merged.candidates = candidates;
    merged.silhouette = if speech > 0.0 {
        silhouette / speech
    } else {
        0.0
    };
    merged.samples = samples;
    infos[target.index] = merged;
    moved
}
