use std::collections::{HashMap, HashSet};

use mr_ml::{cosine_similarity, weighted_centroid};

use super::super::diarize::{
    SEPARATED_CLUSTER_GUARD_MAX_SEC, SEPARATED_CLUSTER_GUARD_MIN_UTTERANCES,
};
use super::{
    COOCCUR_CONFLICT_MIN_OVERLAP, PROMOTED_OVERRIDE_MIN_SIM, SELF_CLUSTER_MIN_DUR,
    SELF_CLUSTER_MIN_MARGIN, SELF_CLUSTER_MIN_SIM,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_resolved_labels(
    labels: &HashMap<usize, usize>,
    conflict_moved: &HashSet<usize>,
    cooccur: &HashMap<(usize, usize), f64>,
    embs: &[Option<Vec<f64>>],
    durs: &[f64],
    globals: &HashMap<usize, Vec<f64>>,
    protected: &HashSet<usize>,
    separated_labels: &HashSet<(usize, usize)>,
    multi_local_votes: &HashSet<(usize, usize)>,
    label_of: &mut HashMap<usize, usize>,
) {
    // Снимок меток до записи защищает кластеры от каскадного размывания, пока цикл идёт по порядку.
    let initial_labels = label_of.clone();
    let is_separated = |a: usize, b: usize| {
        separated_labels.contains(&(a, b)) || separated_labels.contains(&(b, a))
    };
    let blind_separated_overwrite = |index: usize, old_label: usize, new_label: usize| {
        old_label != new_label
            && is_separated(old_label, new_label)
            && !multi_local_votes.contains(&(index, new_label))
    };
    let mut cluster_speech: HashMap<usize, f64> = HashMap::new();
    if initial_labels.len() >= SEPARATED_CLUSTER_GUARD_MIN_UTTERANCES {
        for (&index, &label) in &initial_labels {
            *cluster_speech.entry(label).or_default() += durs.get(index).copied().unwrap_or(0.0);
        }
    }
    let mut conflict_peers: HashMap<usize, Vec<usize>> = HashMap::new();
    for (&(i, j), &overlap) in cooccur {
        if overlap > COOCCUR_CONFLICT_MIN_OVERLAP {
            conflict_peers.entry(i).or_default().push(j);
            conflict_peers.entry(j).or_default().push(i);
        }
    }
    let mut indices: Vec<usize> = labels.keys().copied().collect();
    indices.sort_unstable();
    let mut planned = labels.clone();
    let mut deferred = Vec::new();
    for index in indices {
        let label = labels[&index];
        if protected.contains(&index) {
            let supported = embs
                .get(index)
                .and_then(Option::as_ref)
                .zip(globals.get(&label))
                .is_some_and(|(embedding, global)| {
                    cosine_similarity(embedding, global) >= PROMOTED_OVERRIDE_MIN_SIM
                });
            if !supported {
                if let Some(&old_label) = initial_labels.get(&index) {
                    planned.insert(index, old_label);
                }
                continue;
            }
        } else if !conflict_moved.contains(&index)
            && durs.get(index).copied().unwrap_or(0.0) >= SELF_CLUSTER_MIN_DUR
        {
            deferred.push((index, label));
            continue;
        } else if let Some(&old_label) = initial_labels.get(&index) {
            // Маленький separated-кластер длинной записи не перетираем голосом окна.
            if old_label != label
                && initial_labels.len() >= SEPARATED_CLUSTER_GUARD_MIN_UTTERANCES
                && cluster_speech.get(&old_label).copied().unwrap_or(0.0)
                    < SEPARATED_CLUSTER_GUARD_MAX_SEC
                && is_separated(old_label, label)
                && should_keep_self_cluster(
                    index,
                    old_label,
                    embs,
                    durs,
                    &initial_labels,
                    globals.get(&label).map(Vec::as_slice),
                    true,
                )
            {
                planned.insert(index, old_label);
                continue;
            }
        }
        label_of.insert(index, label);
    }
    for (index, label) in deferred {
        if let Some(&old_label) = initial_labels.get(&index) {
            let conflict = conflict_peers.get(&index).is_some_and(|peers| {
                peers.iter().any(|peer| {
                    planned
                        .get(peer)
                        .or_else(|| initial_labels.get(peer))
                        .is_some_and(|&peer_label| peer_label == old_label)
                })
            });
            if old_label != label
                && !conflict
                && should_keep_self_cluster(
                    index,
                    old_label,
                    embs,
                    durs,
                    &initial_labels,
                    globals.get(&label).map(Vec::as_slice),
                    blind_separated_overwrite(index, old_label, label),
                )
            {
                planned.insert(index, old_label);
                continue;
            }
        }
        label_of.insert(index, label);
    }
}

pub(super) fn should_keep_self_cluster(
    index: usize,
    old_label: usize,
    embs: &[Option<Vec<f64>>],
    durs: &[f64],
    initial_labels: &HashMap<usize, usize>,
    new_centroid: Option<&[f64]>,
    blind_separated: bool,
) -> bool {
    let (Some(embedding), Some(new_centroid)) =
        (embs.get(index).and_then(Option::as_deref), new_centroid)
    else {
        return false;
    };
    // ЗАЧЕМ: центроид без самого проверяемого фрагмента исключает самоутечку в микро-кластере
    // из 1-2 коротких реплик, а порог SAME_SPEAKER_MERGE_SIM не мешает окну вернуть осколок того же голоса.
    let mut peers: Vec<usize> = initial_labels
        .iter()
        .filter(|&(&i, &label)| i != index && label == old_label)
        .map(|(&i, _)| i)
        .collect();
    peers.sort_unstable();
    let (vecs, ws): (Vec<Vec<f64>>, Vec<f64>) = peers
        .into_iter()
        .filter_map(|peer| {
            embs.get(peer).and_then(Option::as_deref).map(|vec| {
                (
                    vec.to_vec(),
                    durs.get(peer).copied().unwrap_or(1.0).clamp(0.4, 8.0),
                )
            })
        })
        .unzip();
    if vecs.is_empty() {
        return false;
    }
    let old_centroid = weighted_centroid(&vecs, &ws);
    let old_sim = cosine_similarity(embedding, &old_centroid);
    let new_sim = cosine_similarity(embedding, new_centroid);
    (blind_separated || new_sim < mr_ml::SAME_SPEAKER_MERGE_SIM)
        && old_sim >= SELF_CLUSTER_MIN_SIM
        && old_sim - new_sim >= SELF_CLUSTER_MIN_MARGIN
}

/// Иначе одновременно звучавшие разные голоса слипаются в «средний» профиль.
pub(super) fn resolve_label_conflicts(
    votes: &HashMap<usize, HashMap<usize, f64>>,
    cooccur: &HashMap<(usize, usize), f64>,
    starts: &[f64],
    max_speakers: usize,
    globals: &HashMap<usize, Vec<f64>>,
    next_label: &mut usize,
) -> (HashMap<usize, usize>, HashSet<usize>) {
    let mut labels: HashMap<usize, usize> = HashMap::new();
    let mut conflict_moved: HashSet<usize> = HashSet::new();
    for (&index, scores) in votes {
        if let Some((&label, _)) = scores
            .iter()
            .max_by(|a, b| a.1.total_cmp(b.1).then_with(|| b.0.cmp(a.0)))
        {
            labels.insert(index, label);
        }
    }
    // Лимит считаем по всем глобальным кластерам, а не только по тем, что
    // получили голоса: иначе новый ярлык создаётся поверх уже занятого лимита.
    let mut taken: std::collections::HashSet<usize> = globals.keys().copied().collect();
    taken.extend(labels.values().copied());
    let mut conflicts: Vec<((usize, usize), f64)> = cooccur
        .iter()
        .filter(|(_, &overlap)| overlap > COOCCUR_CONFLICT_MIN_OVERLAP)
        .map(|(&pair, &overlap)| (pair, overlap))
        .collect();
    conflicts.sort_by(|a, b| b.1.total_cmp(&a.1));
    for ((i, j), _) in conflicts {
        if labels.get(&i) != labels.get(&j) {
            continue;
        }
        let Some(&current) = labels.get(&i) else {
            continue;
        };
        let moved = if starts.get(i) > starts.get(j) { i } else { j };
        let second = votes.get(&moved).and_then(|scores| {
            scores
                .iter()
                .filter(|(label, _)| **label != current)
                .max_by(|a, b| a.1.total_cmp(b.1).then_with(|| b.0.cmp(a.0)))
                .map(|(&label, _)| label)
        });
        let target = second.or_else(|| {
            (max_speakers == 0 || taken.len() < max_speakers).then(|| {
                let label = *next_label;
                *next_label += 1;
                label
            })
        });
        if let Some(label) = target {
            labels.insert(moved, label);
            conflict_moved.insert(moved);
            taken.insert(label);
        }
    }
    (labels, conflict_moved)
}
