//! Ограниченное назначение локальных спикеров PyAnnote глобальным кластерам.

use std::collections::{HashMap, HashSet};

use mr_ml::onnx::segmentation::{Segmentation, FRAME_SAMPLES};
use mr_ml::{cosine_similarity, linear_sum_assignment_max, weighted_centroid};

use super::Utterance;

mod resolve;
mod spans;

use resolve::{apply_resolved_labels, resolve_label_conflicts};
use spans::{aggregate_spans, collect_spans, collect_voice_runs, local_frames};

/// Ниже этого сходства собственный вектор реплики не подтверждает целевой
/// кластер: калибровка ERes2NetV2 даёт ≤ 0.22 для разных дикторов, поэтому
/// 0.30 — граница «явно чужой голос». Порог нужен только для реплик,
/// получивших собственный кластер как неизвестный голос: иначе решение окна
/// перебивает решение кластеризации.
pub(in crate::transcribe) const PROMOTED_OVERRIDE_MIN_SIM: f64 = 0.30;
/// Длинная неконфликтная реплика (≥ 1.5 с) с устойчивым сходством к своему
/// кластеру AHC не должна перетираться голосованием 10-секундных окон `PyAnnote`.
const SELF_CLUSTER_MIN_DUR: f64 = 1.5;
const SELF_CLUSTER_MIN_SIM: f64 = 0.45;
const SELF_CLUSTER_MIN_MARGIN: f64 = 0.12;
const COOCCUR_CONFLICT_MIN_OVERLAP: f64 = 0.5;
/// При ложном разбиении монолога PyAnnote (нулевое перекрытие в окне) второй
/// локальный класс акустически явно ближе к уже занятому голосу, чем к свободному.
// ЗАЧЕМ: порог 0.70 без перекрытий захватывал тихого/похожего второго спикера в ov0;
// 0.85 удерживает монолог одного голоса, но не подавляет смену диктора в паузе.
const MONOLOGUE_SAME_VOICE_SIM: f64 = 0.85;
const MONOLOGUE_PEER_MIN_SIM: f64 = 0.50;
const MONOLOGUE_REASSIGN_MARGIN: f64 = 0.25;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct SpeakerSpan {
    pub start: f64,
    pub end: f64,
    pub label: usize,
}

pub(super) struct Outcome {
    /// Смены спикера, где зона перекрытия отнесена входящему голосу.
    pub spans: Vec<SpeakerSpan>,
    /// Прогоны чистых кадров одного локального голоса, без зон перекрытия.
    pub voice_runs: Vec<SpeakerSpan>,
}

/// Венгерский алгоритм внутри каждого окна не даёт двум локальным спикерам
/// занять один глобальный кластер. При нехватке кластеров создаётся новый,
/// если это разрешено явным ограничением `max_speakers`.
#[allow(clippy::too_many_arguments)]
pub(super) fn apply(
    segmentation: &Segmentation,
    utterances: &[Utterance],
    embs: &[Option<Vec<f64>>],
    durs: &[f64],
    quals: &[f64],
    label_of: &mut HashMap<usize, usize>,
    protected: &HashSet<usize>,
    separated_labels: &HashSet<(usize, usize)>,
    max_speakers: usize,
) -> Outcome {
    let mut members: HashMap<usize, Vec<usize>> = HashMap::new();
    for (&index, &label) in label_of.iter() {
        if embs.get(index).is_some_and(Option::is_some) {
            members.entry(label).or_default().push(index);
        }
    }
    let mut globals: HashMap<usize, Vec<f64>> = members
        .into_iter()
        .map(|(label, indices)| {
            let vectors: Vec<Vec<f64>> = indices
                .iter()
                .filter_map(|&index| embs[index].clone())
                .collect();
            let weights: Vec<f64> = indices
                .iter()
                .map(|&index| durs[index].min(8.0) * quals[index])
                .collect();
            (label, weighted_centroid(&vectors, &weights))
        })
        .collect();
    if globals.is_empty() {
        return Outcome {
            spans: vec![],
            voice_runs: vec![],
        };
    }
    let mut next_label = globals.keys().max().map_or(0, |label| label + 1);
    let mut spans = Vec::new();
    let mut voice_runs = Vec::new();
    let mut votes: HashMap<usize, HashMap<usize, f64>> = HashMap::new();
    let mut cooccur: HashMap<(usize, usize), f64> = HashMap::new();
    let mut multi_local_votes: HashSet<(usize, usize)> = HashSet::new();
    let starts: Vec<f64> = utterances.iter().map(|u| u.start).collect();
    let assign_min_sim = crate::config::configured_diar_assign_min_sim();
    let new_speaker_min_sim = crate::config::configured_diar_new_speaker_min_sim();

    for window in &segmentation.windows {
        let window_end = window.start_sample + window.classes.len() * FRAME_SAMPLES;
        let mut local_members: [Vec<usize>; 3] = Default::default();
        let mut frame_weights = vec![];
        for (index, utterance) in utterances.iter().enumerate() {
            let utterance_start = (utterance.start.max(0.0) * 16000.0) as usize;
            let utterance_end = (utterance.end.max(0.0) * 16000.0) as usize;
            if utterance_start >= window_end || utterance_end <= window.start_sample {
                continue;
            }
            let mut scores = [0.0f64; 3];
            for (frame, &class) in window.classes.iter().enumerate() {
                if !(1..=3).contains(&class) {
                    continue;
                }
                let frame_start = window.start_sample + frame * FRAME_SAMPLES;
                let frame_end = frame_start + FRAME_SAMPLES;
                let overlap = frame_end
                    .min(utterance_end)
                    .saturating_sub(frame_start.max(utterance_start));
                scores[class as usize - 1] += overlap as f64;
            }
            for (local, &weight) in scores.iter().enumerate() {
                if weight > 0.0 {
                    frame_weights.push((index, local, weight));
                }
            }
            if embs[index].is_some() {
                if let Some((local, _)) = scores
                    .iter()
                    .enumerate()
                    .filter(|(_, weight)| **weight > 0.0)
                    .max_by(|a, b| a.1.total_cmp(b.1))
                {
                    local_members[local].push(index);
                }
            }
        }

        for a in 0..3 {
            for b in (a + 1)..3 {
                for &i in &local_members[a] {
                    for &j in &local_members[b] {
                        let overlap = utterances[i]
                            .end
                            .min(utterances[j].end)
                            .min(window_end as f64 / 16000.0)
                            - utterances[i]
                                .start
                                .max(utterances[j].start)
                                .max(window.start_sample as f64 / 16000.0);
                        if overlap > 0.0 {
                            // Окна PyAnnote перекрываются: сумма раздувает один
                            // и тот же стык, поэтому храним максимум.
                            let seen = cooccur.entry((i.min(j), i.max(j))).or_insert(0.0);
                            *seen = seen.max(overlap);
                        }
                    }
                }
            }
        }

        let locals: Vec<(usize, Vec<f64>)> = local_members
            .iter()
            .enumerate()
            .filter(|(_, indices)| !indices.is_empty())
            .map(|(local, indices)| {
                let vectors: Vec<Vec<f64>> = indices
                    .iter()
                    .filter_map(|&index| embs[index].clone())
                    .collect();
                let weights: Vec<f64> = indices
                    .iter()
                    .map(|&index| durs[index].min(8.0) * quals[index])
                    .collect();
                (local, weighted_centroid(&vectors, &weights))
            })
            .collect();
        if locals.is_empty() {
            continue;
        }
        let mut global_ids: Vec<usize> = globals.keys().copied().collect();
        global_ids.sort_unstable();
        let scores: Vec<Vec<f64>> = locals
            .iter()
            .map(|(_, embedding)| {
                global_ids
                    .iter()
                    .map(|label| cosine_similarity(embedding, &globals[label]))
                    .collect()
            })
            .collect();
        let mut assignment = HashMap::new();
        let mut assigned = vec![false; locals.len()];
        let mut assigned_globals: std::collections::HashSet<usize> =
            std::collections::HashSet::new();
        for (local, global) in linear_sum_assignment_max(&scores) {
            if scores[local][global] >= assign_min_sim {
                let gid = global_ids[global];
                assignment.insert(locals[local].0, gid);
                assigned[local] = true;
                assigned_globals.insert(gid);
            }
        }
        let has_overlap_frames = window.classes.iter().any(|&class| (4..=6).contains(&class));
        for (row, &(local, ref embedding)) in locals.iter().enumerate() {
            if assigned[row] {
                continue;
            }
            let best_free = global_ids
                .iter()
                .filter(|&&label| !assigned_globals.contains(&label))
                .map(|&label| (label, cosine_similarity(embedding, &globals[&label])))
                .max_by(|a, b| a.1.total_cmp(&b.1));
            if !has_overlap_frames {
                let best_overall = global_ids
                    .iter()
                    .map(|&label| (label, cosine_similarity(embedding, &globals[&label])))
                    .max_by(|a, b| a.1.total_cmp(&b.1));
                if let Some((overall_label, overall_sim)) = best_overall {
                    let has_cooccur = assignment
                        .iter()
                        .filter(|(_, &gid)| gid == overall_label)
                        .any(|(&other_local, _)| {
                            local_members[local].iter().any(|&i| {
                                local_members[other_local].iter().any(|&j| {
                                    i != j
                                        && cooccur
                                            .get(&(i.min(j), i.max(j)))
                                            .copied()
                                            .unwrap_or(0.0)
                                            > 0.0
                                })
                            })
                        });
                    let peers_match = locals
                        .iter()
                        .filter(|&&(other_local, _)| {
                            assignment.get(&other_local) == Some(&overall_label)
                        })
                        .all(|(_, peer_emb)| {
                            cosine_similarity(embedding, peer_emb) >= MONOLOGUE_PEER_MIN_SIM
                        });
                    let margin_ok = best_free.is_none_or(|(_, free_sim)| {
                        overall_sim - free_sim >= MONOLOGUE_REASSIGN_MARGIN
                    });
                    if assigned_globals.contains(&overall_label)
                        && !has_cooccur
                        && peers_match
                        && overall_sim >= MONOLOGUE_SAME_VOICE_SIM
                        && margin_ok
                    {
                        assignment.insert(local, overall_label);
                        continue;
                    }
                }
            }
            if let Some((label, sim)) = best_free {
                if sim >= new_speaker_min_sim {
                    assignment.insert(local, label);
                    assigned_globals.insert(label);
                    continue;
                }
            }
            let local_dur: f64 = local_members[local]
                .iter()
                .map(|&index| durs.get(index).copied().unwrap_or(0.0))
                .sum();
            if local_dur >= super::diarize::MIN_LOCAL_EMBED_SEC
                && (max_speakers == 0 || globals.len() < max_speakers)
            {
                globals.insert(next_label, embedding.clone());
                global_ids.push(next_label);
                assignment.insert(local, next_label);
                assigned_globals.insert(next_label);
                next_label += 1;
            }
        }
        let locals = local_frames(&window.classes);
        collect_spans(window, &locals, &assignment, &mut spans);
        collect_voice_runs(window, &assignment, &mut voice_runs);
        let mut globals_iter = assignment.values().copied();
        let multi_speaker = globals_iter
            .next()
            .is_some_and(|first| globals_iter.any(|gid| gid != first));
        if multi_speaker {
            for (&local, &global) in &assignment {
                for &index in &local_members[local] {
                    multi_local_votes.insert((index, global));
                }
            }
        }
        for (index, local, weight) in frame_weights {
            if let Some(&global) = assignment.get(&local) {
                *votes.entry(index).or_default().entry(global).or_default() += weight;
            }
        }
    }

    let (labels, conflict_moved) = resolve_label_conflicts(
        &votes,
        &cooccur,
        &starts,
        max_speakers,
        &globals,
        &mut next_label,
    );
    apply_resolved_labels(
        &labels,
        &conflict_moved,
        &cooccur,
        embs,
        durs,
        &globals,
        protected,
        separated_labels,
        &multi_local_votes,
        label_of,
    );
    Outcome {
        spans: aggregate_spans(&spans),
        voice_runs: aggregate_spans(&voice_runs),
    }
}

#[cfg(test)]
#[path = "speaker_assignment_tests.rs"]
mod tests;
