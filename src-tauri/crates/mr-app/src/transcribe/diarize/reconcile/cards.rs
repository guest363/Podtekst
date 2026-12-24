use std::collections::HashSet;

use crate::transcribe::{SpeakerInfo, Utterance};

mod targets;

use targets::{apply_group, card_stats, group_cards, resolve_target};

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

#[cfg(test)]
#[path = "cards_tests.rs"]
mod tests;
