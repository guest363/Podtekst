use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use mr_ml::cluster::CENTROID_MERGE_SIM;
use mr_ml::{cosine_similarity, weighted_centroid, HIGH_CONFIDENCE_THRESHOLD};

use crate::transcribe::{SpeakerInfo, Utterance};

use super::super::core::POST_ASSIGN_MERGE_SIM;
use super::super::pick_samples;

const MIN_CARD_SPEECH_SEC: f64 = 1.5;

struct CardStats {
    speech: f64,
    dominant: Option<i32>,
}

struct Target {
    index: usize,
    name: String,
    matched: bool,
    similarity: f64,
}

/// Полная связь идёт по `POST_ASSIGN_MERGE_SIM` (порог реплик), а не `CENTROID_MERGE_SIM`:
/// на репликах центроиды разных голосов одного канала доходят до 0.70–0.76.
/// Анонимную группу без профиля не склеиваем, чтобы не сливать два равных незнакомых голоса.
pub(crate) fn merge_verified_cards(
    infos: &mut Vec<SpeakerInfo>,
    utterances: &mut [Utterance],
    is_stereo: bool,
) -> bool {
    if infos.len() < 2 {
        return false;
    }
    let before = infos.len();
    let stats = card_stats(infos, utterances);
    let mut participating: HashSet<&str> = HashSet::new();
    let mut eligible_count = 0usize;
    for (index, info) in infos.iter().enumerate() {
        if info.embedding.is_some() && stats[index].speech >= MIN_CARD_SPEECH_SEC {
            eligible_count += 1;
            participating.insert(info.name.as_str());
        }
    }
    if participating.len() != eligible_count {
        log::debug!(
            target: "diar",
            reason = "skipped_duplicate_names",
            cards = infos.len(),
            duplicates = eligible_count - participating.len();
            "ev=diar.merge_cards"
        );
        return false;
    }
    let skipped_no_embedding = infos.iter().filter(|info| info.embedding.is_none()).count();
    let skipped_short = (0..infos.len())
        .filter(|&index| {
            infos[index].embedding.is_some() && stats[index].speech < MIN_CARD_SPEECH_SEC
        })
        .count();
    let mut order: Vec<usize> = (0..infos.len())
        .filter(|&index| {
            infos[index].embedding.is_some() && stats[index].speech >= MIN_CARD_SPEECH_SEC
        })
        .collect();
    order.sort_by(|&a, &b| {
        stats[b]
            .speech
            .total_cmp(&stats[a].speech)
            .then_with(|| infos[a].name.cmp(&infos[b].name))
    });
    let mut absorbed = Vec::new();
    let mut merged_groups = 0usize;
    let mut skipped_anonymous_groups = 0usize;
    let mut moved = 0usize;
    for group in group_cards(infos, &stats, &order) {
        let has_matched = group.iter().any(|&index| infos[index].matched);
        if !has_matched {
            skipped_anonymous_groups += 1;
            continue;
        }
        let Some(target) = resolve_target(infos, &stats, &group, is_stereo) else {
            log::debug!(
                target: "diar",
                reason = "many_high_confidence",
                cards = group.len();
                "ev=diar.merge_cards"
            );
            continue;
        };
        if target.matched {
            let collision = infos.iter().enumerate().any(|(index, info)| {
                !group.contains(&index)
                    && (info.name == target.name
                        || info.matched_name.as_deref() == Some(target.name.as_str()))
            });
            if collision {
                log::debug!(
                    target: "diar",
                    reason = "named_target_collision",
                    cards = group.len();
                    "ev=diar.merge_cards"
                );
                continue;
            }
        }
        moved += apply_group(infos, utterances, &stats, &group, &target);
        merged_groups += 1;
        absorbed.extend(group.iter().copied().filter(|&index| index != target.index));
    }
    absorbed.sort_unstable();
    absorbed.dedup();
    for index in absorbed.into_iter().rev() {
        infos.remove(index);
    }
    log::debug!(
        target: "diar",
        cards_before = before,
        cards_after = infos.len(),
        groups_merged = merged_groups,
        skipped_anonymous_groups = skipped_anonymous_groups,
        skipped_no_embedding = skipped_no_embedding,
        skipped_short = skipped_short,
        utterances_moved = moved;
        "ev=diar.merge_cards"
    );
    merged_groups > 0
}

fn card_stats(infos: &[SpeakerInfo], utterances: &[Utterance]) -> Vec<CardStats> {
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

fn group_cards(infos: &[SpeakerInfo], stats: &[CardStats], order: &[usize]) -> Vec<Vec<usize>> {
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

fn resolve_target(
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

fn apply_group(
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transcribe::test_support::{speaker_info, utt};

    fn card(
        id: &str,
        name: &str,
        embedding: Vec<f64>,
        matched: bool,
        similarity: f64,
        silhouette: f64,
    ) -> SpeakerInfo {
        let mut info = speaker_info(name, Some(1), matched, Some(embedding));
        info.id = id.to_string();
        info.similarity = similarity;
        info.silhouette = silhouette;
        info.candidates = if matched {
            vec![(name.to_string(), similarity)]
        } else {
            Vec::new()
        };
        info.utterances_count = 0;
        info.total_speech_sec = 0.0;
        info
    }

    fn utterance(start: f64, end: f64, speaker: &str, channel: i32) -> Utterance {
        utt(start, end, speaker, Some(channel), "тестовая реплика")
    }

    fn sim_vector(index: usize, count: usize, similarity: f64) -> Vec<f64> {
        let mut vector = vec![0.0; count + 1];
        vector[index] = (1.0 - similarity).sqrt();
        vector[count] = similarity.sqrt();
        vector
    }

    fn utts_for(infos: &[SpeakerInfo], channel: i32) -> Vec<Utterance> {
        infos
            .iter()
            .enumerate()
            .map(|(index, info)| {
                let start = index as f64 * 10.0;
                utterance(start, start + 10.0, &info.name, channel)
            })
            .collect()
    }

    #[test]
    fn weak_conflicting_profile_names_collapse_to_one_anonymous_card() {
        let mut infos = vec![
            card("a", "A", sim_vector(0, 5, 0.9), true, 0.495, 0.5),
            card("b", "B", sim_vector(1, 5, 0.9), true, 0.512, 0.5),
            card("c", "C", sim_vector(2, 5, 0.9), true, 0.552, 0.5),
            card("d", "D", sim_vector(3, 5, 0.9), true, 0.558, 0.5),
            card("e", "Собеседник 1", sim_vector(4, 5, 0.9), false, 0.0, 0.5),
        ];
        let mut utterances = utts_for(&infos, 1);

        merge_verified_cards(&mut infos, &mut utterances, false);

        assert_eq!(infos.len(), 1);
        let info = &infos[0];
        assert!(!info.matched);
        assert!(info.matched_name.is_none());
        assert_eq!(info.similarity, 0.0);
        assert_eq!(info.name, "Собеседник 1");
        assert!(utterances.iter().all(|u| u.speaker == "Собеседник 1"));
        assert_eq!(info.samples.len(), 3);
        assert_eq!(info.candidates.len(), 4);
    }

    #[test]
    fn single_matched_name_absorbs_anonymous_fragments() {
        let mut infos = vec![
            card("a", "A", vec![1.0, 0.0], true, 0.80, 0.6),
            card(
                "b",
                "Собеседник 1",
                vec![0.9, (1.0f64 - 0.81).sqrt()],
                false,
                0.0,
                0.2,
            ),
        ];
        let mut utterances = vec![
            utterance(0.0, 10.0, "A", 1),
            utterance(10.0, 40.0, "Собеседник 1", 1),
        ];

        merge_verified_cards(&mut infos, &mut utterances, false);

        assert_eq!(infos.len(), 1);
        let info = &infos[0];
        assert_eq!(info.name, "A");
        assert!(info.matched);
        assert_eq!(info.similarity, 0.80);
        assert!((info.silhouette - 0.3).abs() < 1e-9);
        assert!(utterances.iter().all(|u| u.speaker == "A"));
    }

    #[test]
    fn one_confident_name_absorbs_weak_conflicts() {
        let mut infos = vec![
            card("a", "A", sim_vector(0, 3, 0.9), true, 0.82, 0.5),
            card("b", "B", sim_vector(1, 3, 0.9), true, 0.51, 0.5),
            card("c", "C", sim_vector(2, 3, 0.9), true, 0.55, 0.5),
        ];
        let mut utterances = utts_for(&infos, 1);

        merge_verified_cards(&mut infos, &mut utterances, false);

        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0].name, "A");
        assert!(infos[0].matched);
        assert!(utterances.iter().all(|u| u.speaker == "A"));
    }

    #[test]
    fn two_confident_names_block_the_merge() {
        let mut infos = vec![
            card("a", "A", vec![1.0, 0.0], true, 0.82, 0.5),
            card("b", "B", vec![0.9, (1.0f64 - 0.81).sqrt()], true, 0.80, 0.5),
        ];
        let mut utterances = utts_for(&infos, 1);

        merge_verified_cards(&mut infos, &mut utterances, false);

        assert_eq!(infos.len(), 2);
        assert_eq!((infos[0].name.as_str(), infos[1].name.as_str()), ("A", "B"));
        assert_eq!(
            (
                utterances[0].speaker.as_str(),
                utterances[1].speaker.as_str()
            ),
            ("A", "B")
        );
    }

    #[test]
    fn close_distinct_voices_with_weak_names_stay_separate() {
        let mut infos = vec![
            card("a", "A", vec![1.0, 0.0], true, 0.63, 0.5),
            card(
                "b",
                "B",
                vec![0.73, (1.0f64 - 0.73 * 0.73).sqrt()],
                true,
                0.55,
                0.5,
            ),
            card(
                "c",
                "Собеседник 1",
                vec![0.95, (1.0f64 - 0.95 * 0.95).sqrt()],
                false,
                0.0,
                0.5,
            ),
        ];
        let mut utterances = vec![
            utterance(0.0, 100.0, "A", 1),
            utterance(100.0, 171.0, "B", 1),
            utterance(171.0, 179.0, "Собеседник 1", 1),
        ];

        assert!(merge_verified_cards(&mut infos, &mut utterances, false));

        assert_eq!(infos.len(), 2);
        assert_eq!(infos[0].name, "A");
        assert_eq!(infos[1].name, "B");
        assert_eq!(
            utterances
                .iter()
                .map(|u| u.speaker.as_str())
                .collect::<Vec<_>>(),
            vec!["A", "B", "A"]
        );
    }

    #[test]
    fn different_dominant_channels_and_short_cards_are_never_merged() {
        let mut first = card("a", "Участник 1", vec![1.0, 0.0], false, 0.0, 0.5);
        first.channel = Some(0);
        let second = card(
            "b",
            "Собеседник 1",
            vec![0.9, (1.0f64 - 0.81).sqrt()],
            false,
            0.0,
            0.5,
        );
        let mut ch_infos = vec![first, second];
        let mut ch_utts = vec![
            utterance(0.0, 10.0, "Участник 1", 0),
            utterance(10.0, 20.0, "Собеседник 1", 1),
        ];
        merge_verified_cards(&mut ch_infos, &mut ch_utts, true);
        assert_eq!(ch_infos.len(), 2);

        let mut short_infos = vec![
            card("a", "A", vec![1.0, 0.0], true, 0.80, 0.5),
            card(
                "b",
                "Собеседник 1",
                vec![0.9, (1.0f64 - 0.81).sqrt()],
                false,
                0.0,
                0.5,
            ),
        ];
        let mut short_utts = vec![
            utterance(0.0, 10.0, "A", 1),
            utterance(10.0, 11.0, "Собеседник 1", 1),
        ];
        merge_verified_cards(&mut short_infos, &mut short_utts, false);
        assert_eq!(short_infos.len(), 2);
    }

    #[test]
    fn bridge_card_never_chains_two_distinct_voices() {
        for (a_matched, b_matched, spans) in [
            (true, false, [(0.0, 10.0), (10.0, 20.0), (20.0, 30.0)]),
            (true, false, [(0.0, 7.0), (7.0, 17.0), (17.0, 24.0)]),
            (false, true, [(0.0, 7.0), (7.0, 37.0), (37.0, 44.0)]),
        ] {
            let mut infos = vec![
                card(
                    "a",
                    "Собеседник 1",
                    vec![1.0, 0.0],
                    a_matched,
                    if a_matched { 0.80 } else { 0.0 },
                    0.5,
                ),
                card(
                    "b",
                    "Собеседник 2",
                    vec![0.9, (1.0f64 - 0.81).sqrt()],
                    b_matched,
                    if b_matched { 0.80 } else { 0.0 },
                    0.5,
                ),
                card(
                    "c",
                    "Собеседник 3",
                    vec![0.62, (1.0f64 - 0.62 * 0.62).sqrt()],
                    false,
                    0.0,
                    0.5,
                ),
            ];
            let mut utterances = vec![
                utterance(spans[0].0, spans[0].1, "Собеседник 1", 1),
                utterance(spans[1].0, spans[1].1, "Собеседник 2", 1),
                utterance(spans[2].0, spans[2].1, "Собеседник 3", 1),
            ];
            merge_verified_cards(&mut infos, &mut utterances, false);
            assert_eq!(infos.len(), 2);
            assert_eq!(utterances[0].speaker, utterances[1].speaker);
            assert_ne!(utterances[2].speaker, utterances[0].speaker);
        }
    }

    #[test]
    fn small_fragment_attaches_through_largest_representative() {
        let mut infos = vec![
            card("a", "Собеседник 1", vec![1.0, 0.0], false, 0.0, 0.5),
            card("b", "Собеседник 2", vec![0.8, -0.6], false, 0.0, 0.5),
            card("c", "Собеседник 3", vec![0.7, 0.714], true, 0.48, 0.5),
        ];
        let mut utterances = vec![
            utterance(0.0, 100.0, "Собеседник 1", 1),
            utterance(100.0, 110.0, "Собеседник 2", 1),
            utterance(110.0, 116.9, "Собеседник 3", 1),
        ];

        merge_verified_cards(&mut infos, &mut utterances, false);

        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0].name, "Собеседник 1");
        assert!(utterances.iter().all(|u| u.speaker == "Собеседник 1"));
    }

    #[test]
    fn high_confidence_tail_does_not_join_anonymous_group() {
        let mut infos = vec![
            card("a", "Собеседник 1", vec![1.0, 0.0], false, 0.0, 0.5),
            card("b", "A", vec![0.8, -0.6], true, 0.48, 0.5),
            card("c", "B", vec![0.7, 0.714], true, 0.80, 0.5),
        ];
        let mut utterances = vec![
            utterance(0.0, 100.0, "Собеседник 1", 1),
            utterance(100.0, 110.0, "A", 1),
            utterance(110.0, 117.0, "B", 1),
        ];

        merge_verified_cards(&mut infos, &mut utterances, false);

        assert_eq!(infos.len(), 2);
        let merged = infos
            .iter()
            .find(|info| info.name == "Собеседник 1")
            .expect("анонимная пара");
        assert!(!merged.matched);
        assert_eq!(utterances[0].speaker, "Собеседник 1");
        assert_eq!(utterances[1].speaker, "Собеседник 1");
        assert_eq!(utterances[2].speaker, "B");
    }

    #[test]
    fn weak_tail_does_not_block_confident_card_from_merging() {
        let mut infos = vec![
            card("a", "Собеседник 1", vec![1.0, 0.0], false, 0.0, 0.5),
            card(
                "b",
                "Собеседник 2",
                vec![0.75, (1.0f64 - 0.75 * 0.75).sqrt()],
                false,
                0.0,
                0.5,
            ),
            card("c", "A", vec![1.0, 0.0], true, 0.85, 0.5),
        ];
        let mut utterances = vec![
            utterance(0.0, 100.0, "Собеседник 1", 1),
            utterance(100.0, 109.0, "Собеседник 2", 1),
            utterance(109.0, 117.0, "A", 1),
        ];

        assert!(merge_verified_cards(&mut infos, &mut utterances, false));
        assert_eq!(infos.len(), 1);
        assert!(infos[0].matched && infos[0].name == "A");
        assert!(utterances.iter().all(|u| u.speaker == "A"));
    }

    #[test]
    fn anonymous_groups_without_matched_profile_are_not_merged() {
        let emb = vec![0.9, (1.0f64 - 0.81).sqrt()];
        let cases: &[&[f64]] = &[
            &[10.0, 10.0],
            &[100.0, 4.0],
            &[100.0, 5.0],
            &[100.0, 3.0, 2.0],
            &[100.0, 1.5, 1.5, 1.5],
        ];
        for durs in cases {
            let mut infos: Vec<_> = durs
                .iter()
                .enumerate()
                .map(|(i, _)| {
                    let v = if i == 0 { vec![1.0, 0.0] } else { emb.clone() };
                    card(
                        &format!("id{i}"),
                        &format!("Собеседник {}", i + 1),
                        v,
                        false,
                        0.0,
                        0.5,
                    )
                })
                .collect();
            let mut t = 0.0;
            let mut utterances: Vec<_> = durs
                .iter()
                .enumerate()
                .map(|(i, &dur)| {
                    let u = utterance(t, t + dur, &format!("Собеседник {}", i + 1), 1);
                    t += dur;
                    u
                })
                .collect();
            assert!(
                !merge_verified_cards(&mut infos, &mut utterances, false),
                "{durs:?}"
            );
            assert_eq!(infos.len(), durs.len());
        }
    }

    #[test]
    fn all_matched_group_without_confident_name_gets_anonymous_name_and_clears_pack() {
        let mut first = card("a", "A", vec![1.0, 0.0], true, 0.51, 0.5);
        first.matched_pack_id = Some("pack-a".to_string());
        first.matched_pack_name = Some("Pack A".to_string());
        let mut second = card("b", "B", vec![0.9, (1.0f64 - 0.81).sqrt()], true, 0.52, 0.5);
        second.matched_pack_id = Some("pack-b".to_string());
        second.matched_pack_name = Some("Pack B".to_string());
        let mut infos = vec![first, second];
        let mut utterances = utts_for(&infos, 1);

        assert!(merge_verified_cards(&mut infos, &mut utterances, false));

        assert_eq!(infos.len(), 1);
        let info = &infos[0];
        assert!(!info.matched);
        assert!(info.matched_name.is_none());
        assert!(info.matched_pack_id.is_none());
        assert!(info.matched_pack_name.is_none());
        assert_eq!(info.similarity, 0.0);
        assert!(info.name.starts_with("Собеседник "));
        assert!(utterances.iter().all(|u| u.speaker == info.name));
        assert_eq!(info.samples.len(), 2);
    }

    #[test]
    fn fresh_anonymous_name_in_stereo_mic_uses_uchastnik_prefix() {
        let mut first = card("a", "A", vec![1.0, 0.0], true, 0.51, 0.5);
        first.channel = Some(0);
        let mut second = card("b", "B", vec![0.9, (1.0f64 - 0.81).sqrt()], true, 0.52, 0.5);
        second.channel = Some(0);
        let mut infos = vec![first, second];
        let mut utterances = utts_for(&infos, 0);

        merge_verified_cards(&mut infos, &mut utterances, true);

        assert_eq!(infos.len(), 1);
        assert!(!infos[0].matched);
        assert!(infos[0].name.starts_with("Участник "));
        assert!(utterances.iter().all(|u| u.speaker == infos[0].name));
        assert_eq!(infos[0].samples.len(), 2);
    }

    #[test]
    fn duplicate_names_are_not_merged() {
        let mut infos = vec![
            card("a", "Собеседник 1", vec![1.0, 0.0], false, 0.0, 0.5),
            card("b", "Собеседник 1", vec![1.0, 0.0], false, 0.0, 0.5),
            card("c", "A", vec![1.0, 0.0], true, 0.80, 0.5),
        ];
        let mut utterances = utts_for(&infos, 1);

        assert!(!merge_verified_cards(&mut infos, &mut utterances, false));
        assert_eq!(infos.len(), 3);
    }

    #[test]
    fn single_weak_name_keeps_without_substantial_anonymous_and_demotes_with_it() {
        let mut same_matched = vec![
            card("a", "A", vec![1.0, 0.0], true, 0.51, 0.5),
            card("b", "B", vec![0.9, (1.0f64 - 0.81).sqrt()], true, 0.51, 0.5),
        ];
        same_matched[0].matched_name = Some("A".to_string());
        same_matched[1].matched_name = Some("A".to_string());
        let mut utts_same = utts_for(&same_matched, 1);
        merge_verified_cards(&mut same_matched, &mut utts_same, false);
        assert_eq!(same_matched.len(), 1);
        assert!((same_matched[0].matched, same_matched[0].name.as_str()) == (true, "A"));

        let mut short_anon = vec![
            card("a", "A", vec![1.0, 0.0], true, 0.51, 0.5),
            card("b", "Собеседник 1", vec![0.8, 0.6], false, 0.0, 0.5),
        ];
        let mut utts_short = vec![
            utterance(0.0, 100.0, "A", 1),
            utterance(100.0, 101.6, "Собеседник 1", 1),
        ];
        merge_verified_cards(&mut short_anon, &mut utts_short, false);
        assert_eq!(short_anon.len(), 1);
        assert!(short_anon[0].matched && short_anon[0].name == "A");

        for (durs, expected_target) in [
            (vec![10.0, 40.0, 5.0], "Собеседник 1"),
            (vec![10.0, 10.0], "Собеседник 1"),
        ] {
            let mut infos = vec![
                card("a", "A", sim_vector(0, 3, 0.9), true, 0.51, 0.5),
                card("b", "Собеседник 1", sim_vector(1, 3, 0.9), false, 0.0, 0.5),
            ];
            if durs.len() == 3 {
                infos.push(card(
                    "c",
                    "Собеседник 2",
                    sim_vector(2, 3, 0.9),
                    false,
                    0.0,
                    0.5,
                ));
            }
            let mut t = 0.0;
            let mut utterances: Vec<_> = infos
                .iter()
                .zip(durs)
                .map(|(info, d)| {
                    let u = utterance(t, t + d, &info.name, 1);
                    t += d;
                    u
                })
                .collect();
            merge_verified_cards(&mut infos, &mut utterances, false);
            assert_eq!(infos.len(), 1);
            assert!(!infos[0].matched);
            assert_eq!(infos[0].name, expected_target);
            assert!(utterances.iter().all(|u| u.speaker == expected_target));
        }
    }

    #[test]
    fn fresh_anonymous_name_skips_used_candidate_and_matched_names() {
        let c1 = vec![
            card("a", "Собеседник 1", vec![1.0, 0.0], true, 0.51, 0.5),
            card("b", "A", vec![0.9, (1.0f64 - 0.81).sqrt()], true, 0.52, 0.5),
        ];
        let mut c2_first = card("a", "A", vec![1.0, 0.0], true, 0.51, 0.5);
        c2_first.candidates = vec![("Собеседник 1".to_string(), 0.9), ("A".to_string(), 0.51)];
        let c2 = vec![
            c2_first,
            card("b", "B", vec![0.9, (1.0f64 - 0.81).sqrt()], true, 0.52, 0.5),
        ];
        let mut c3_first = card("a", "B", vec![1.0, 0.0], true, 0.51, 0.5);
        c3_first.matched_name = Some("Собеседник 1".to_string());
        c3_first.candidates.clear();
        let mut c3_second = card("b", "D", vec![0.9, (1.0f64 - 0.81).sqrt()], true, 0.51, 0.5);
        c3_second.matched_name = Some("Собеседник 2".to_string());
        c3_second.candidates.clear();
        let c3 = vec![c3_first, c3_second];

        for (mut infos, expected) in [
            (c1, "Собеседник 2"),
            (c2, "Собеседник 2"),
            (c3, "Собеседник 3"),
        ] {
            let mut utterances = utts_for(&infos, 1);
            merge_verified_cards(&mut infos, &mut utterances, false);
            assert_eq!(infos.len(), 1);
            assert!(!infos[0].matched);
            assert_eq!(infos[0].name, expected);
            assert!(utterances.iter().all(|u| u.speaker == expected));
        }
    }

    #[test]
    fn named_target_collision_with_outside_card_skips_group() {
        let mut infos = vec![
            card("a", "A", vec![0.0, 1.0], false, 0.0, 0.5),
            card("b", "B", vec![1.0, 0.0], true, 0.80, 0.5),
            card("c", "C", vec![1.0, 0.0], true, 0.80, 0.5),
        ];
        infos[1].matched_name = Some("A".to_string());
        infos[2].matched_name = Some("A".to_string());
        let mut utterances = utts_for(&infos, 1);

        assert!(!merge_verified_cards(&mut infos, &mut utterances, false));
        assert_eq!(infos.len(), 3);
        assert_eq!(utterances[1].speaker, "B");
        assert_eq!(utterances[2].speaker, "C");
    }

    #[test]
    fn ineligible_duplicate_name_does_not_block_merge() {
        let eligible = card("a", "Собеседник 1", vec![1.0, 0.0], false, 0.0, 0.5);
        let mut missing = card("b", "Собеседник 1", vec![1.0, 0.0], false, 0.0, 0.5);
        missing.embedding = None;
        let mut infos = vec![
            eligible,
            missing,
            card("c", "A", vec![1.0, 0.0], true, 0.80, 0.5),
        ];
        let mut utterances = vec![
            utterance(0.0, 10.0, "Собеседник 1", 1),
            utterance(10.0, 20.0, "A", 1),
        ];

        assert!(merge_verified_cards(&mut infos, &mut utterances, false));
        assert_eq!(infos.len(), 2);
        assert!(utterances.iter().all(|u| u.speaker == "A"));
    }

    #[test]
    fn multiple_groups_and_middle_removal() {
        let mut infos = vec![
            card("a", "A", vec![1.0, 0.0, 0.0], true, 0.80, 0.5),
            card("b", "Собеседник 2", vec![1.0, 0.0, 0.0], false, 0.0, 0.5),
            card("c", "Собеседник 3", vec![0.0, 1.0, 0.0], false, 0.0, 0.5),
            card("d", "B", vec![0.0, 0.0, 1.0], true, 0.80, 0.5),
            card("e", "Собеседник 5", vec![0.0, 0.0, 1.0], false, 0.0, 0.5),
        ];
        let mut utterances = utts_for(&infos, 1);

        assert!(merge_verified_cards(&mut infos, &mut utterances, false));
        assert_eq!(
            infos.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(),
            vec!["A", "Собеседник 3", "B"]
        );
        assert_eq!(
            utterances
                .iter()
                .map(|u| u.speaker.as_str())
                .collect::<Vec<_>>(),
            vec!["A", "A", "Собеседник 3", "B", "B"]
        );
    }

    #[test]
    fn merged_card_channel_uses_dominant_utterance_channel() {
        let mut infos = vec![
            card("a", "A", vec![1.0, 0.0], true, 0.80, 0.5),
            card(
                "b",
                "Собеседник 1",
                vec![0.9, (1.0f64 - 0.81).sqrt()],
                false,
                0.0,
                0.5,
            ),
        ];
        infos[0].channel = Some(0);
        let mut utterances = utts_for(&infos, 1);
        merge_verified_cards(&mut infos, &mut utterances, false);
        assert_eq!(infos[0].channel, Some(1));

        let mut mono_infos = vec![
            card("a", "A", vec![1.0, 0.0], true, 0.80, 0.5),
            card(
                "b",
                "Собеседник 1",
                vec![0.9, (1.0f64 - 0.81).sqrt()],
                false,
                0.0,
                0.5,
            ),
        ];
        mono_infos.iter_mut().for_each(|i| i.channel = None);
        let mut mono_utts = utts_for(&mono_infos, 0);
        mono_utts.iter_mut().for_each(|u| u.channel = None);
        merge_verified_cards(&mut mono_infos, &mut mono_utts, false);
        assert_eq!(mono_infos[0].channel, None);
    }

    #[test]
    fn card_without_embedding_is_not_merged() {
        let mut missing = card("a", "A", vec![1.0, 0.0], true, 0.51, 0.5);
        missing.embedding = None;
        let mut infos = vec![
            missing,
            card("b", "Собеседник 1", vec![1.0, 0.0], false, 0.0, 0.5),
        ];
        let mut utterances = utts_for(&infos, 1);

        assert!(!merge_verified_cards(&mut infos, &mut utterances, false));
        assert_eq!(infos.len(), 2);
        assert_eq!(
            (
                utterances[0].speaker.as_str(),
                utterances[1].speaker.as_str()
            ),
            ("A", "Собеседник 1")
        );
    }

    #[test]
    fn large_anonymous_card_absorbs_weak_fragment() {
        let mut infos = vec![
            card("a", "Собеседник 1", vec![1.0, 0.0], false, 0.0, 0.5),
            card(
                "b",
                "A",
                vec![0.86, (1.0f64 - 0.86 * 0.86).sqrt()],
                true,
                0.48,
                0.5,
            ),
        ];
        let mut utterances = vec![
            utterance(0.0, 100.0, "Собеседник 1", 1),
            utterance(100.0, 107.0, "A", 1),
        ];

        assert!(merge_verified_cards(&mut infos, &mut utterances, false));
        assert_eq!(infos.len(), 1);
        assert!(!infos[0].matched && infos[0].name == "Собеседник 1");
        assert!(utterances.iter().all(|u| u.speaker == "Собеседник 1"));
    }

    #[test]
    fn merge_then_finalize_and_refresh_has_no_ghost_speaker() {
        let mut infos = vec![
            card("a", "A", vec![1.0, 0.0], true, 0.80, 0.5),
            card(
                "b",
                "Собеседник 1",
                vec![0.9, (1.0f64 - 0.81).sqrt()],
                false,
                0.0,
                0.5,
            ),
        ];
        let mut utterances = vec![
            utterance(0.0, 10.0, "A", 1),
            utterance(10.0, 20.0, "Собеседник 1", 1),
        ];
        assert!(merge_verified_cards(&mut infos, &mut utterances, false));

        crate::transcribe::profile_verification::finalize_verified_utterances(
            &mut utterances,
            &mut infos,
            &HashMap::new(),
            None,
        );
        super::super::refresh_speaker_stats(&mut infos, &utterances);

        assert_eq!(infos.len(), 1);
        assert_eq!(infos[0].name, "A");
        assert_eq!(infos[0].utterances_count, utterances.len());
        assert!(!infos[0].samples.is_empty());
        assert!(utterances.iter().all(|u| u.speaker == "A"));
    }
}
