use std::collections::{HashMap, HashSet};

use mr_ml::cluster::{
    agglomerative_gap, agglomerative_weighted, merge_by_centroid_cosine, CENTROID_MERGE_SIM,
};
use mr_ml::cosine_similarity;

use super::super::constraint_links::pairs_above_sim;
use super::super::coverage;
use super::super::diagnostics;
use super::super::segments::{
    constraint_retry_needed, fill_unit_labels_by_time, log_cluster_summary, merge_tiny_clusters,
    promote_unmatched_utterances, short_join_threshold, short_unit_matches,
};
use super::super::turn_anchors;
use super::super::{AcoustUnit, CORE_LINKAGE_THRESHOLD};
use super::units::core_geometry;
use super::DiarState;
use crate::transcribe::experiment::{Anchors, Centroids, Guards};

/// Замер 2026-11-13 (runs/crosslink-diag2, crosslink-esc2): пары схлопывающихся
/// синтетических сценариев — sim 0.55–0.68, пары main-набора — 0.13–0.33.
/// В первом прогоне активны только пары, противоречащие близости эмбеддингов
/// (локальное доказательство против глобального слияния); полный набор —
/// только при ретрае после коллапса в один кластер.
const CROSS_TURN_ACTIVE_SIM: f64 = 0.5;

fn cluster_core(
    core_vecs: &[Vec<f64>],
    core_weights: &[f64],
    constraints: &[(usize, usize)],
    k: Option<usize>,
    min_auto: usize,
    auto_max: usize,
) -> Vec<usize> {
    if let Some(k) = k {
        agglomerative_weighted(
            core_vecs,
            core_weights,
            constraints,
            CORE_LINKAGE_THRESHOLD,
            Some(k),
        )
    } else {
        agglomerative_gap(
            core_vecs,
            core_weights,
            constraints,
            CORE_LINKAGE_THRESHOLD,
            min_auto,
            auto_max,
        )
    }
}

fn recompute_units(
    units: &[AcoustUnit],
    label_of: &HashMap<usize, usize>,
) -> HashMap<usize, Vec<f64>> {
    let mut groups: HashMap<usize, Vec<usize>> = HashMap::new();
    for (&index, &label) in label_of {
        groups.entry(label).or_default().push(index);
    }
    groups
        .into_iter()
        .map(|(label, mut members)| {
            members.sort_unstable();
            let vecs: Vec<Vec<f64>> = members
                .iter()
                .map(|&index| units[index].embedding.clone())
                .collect();
            let ws: Vec<f64> = members
                .iter()
                .map(|&index| units[index].dur.clamp(0.4, 4.0) * units[index].quality)
                .collect();
            (label, mr_ml::weighted_centroid(&vecs, &ws))
        })
        .collect()
}

pub(super) fn cluster_with_retry(ctx: &mut DiarState<'_>) {
    // Замер 2026-11-12 (runs/crosslink-diag2, crosslink-esc): постоянные
    // cannot-link искажают выбор k даже при верных парах (main-en-quiet: 2 → 3),
    // а без них конвейер сваливается в один кластер в reject_small_clusters
    // (synth-ru-2spk: 2 → 1). Первый прогон — только горячие пары
    // (sim ≥ CROSS_TURN_ACTIVE_SIM); полный набор — при ретрае после k=1.
    let initial_core = ctx.core_units.clone();
    let mut use_full = ctx.k.is_some();
    let mut constraints = if use_full {
        ctx.pairs.clone()
    } else {
        pairs_above_sim(&ctx.core_vecs, &ctx.pairs, CROSS_TURN_ACTIVE_SIM)
    };
    let mut core_labels = cluster_core(
        &ctx.core_vecs,
        &ctx.core_weights,
        &constraints,
        ctx.k,
        ctx.min_auto,
        ctx.auto_max,
    );
    let mut after_ahc = 0;
    for attempt in 0..2 {
        if attempt > 0 {
            ctx.core_units = initial_core.clone();
            (ctx.core_vecs, ctx.core_weights) = core_geometry(&ctx.units, &ctx.core_units);
            constraints = if use_full {
                ctx.pairs.clone()
            } else {
                pairs_above_sim(&ctx.core_vecs, &ctx.pairs, CROSS_TURN_ACTIVE_SIM)
            };
            core_labels = cluster_core(
                &ctx.core_vecs,
                &ctx.core_weights,
                &constraints,
                ctx.k,
                ctx.min_auto,
                ctx.auto_max,
            );
        }
        let candidate_k = core_labels.iter().copied().collect::<HashSet<_>>().len();
        diagnostics::core(
            "ahc",
            ctx.ch,
            &ctx.units,
            &ctx.core_units,
            &core_labels,
            ctx.support,
        );
        if let Some(requested) = ctx.k {
            log::debug!(
                target: "diar",
                ch = ctx.ch,
                requested_k = requested,
                actual_k = candidate_k,
                coverage_enabled = false,
                merge_enabled = false,
                smoothing_enabled = ctx.min_speakers == 0;
                "ev=diar.fixed_k"
            );
        }
        if ctx.k.is_none() && ctx.experiment.guards == Guards::On {
            let validated = coverage::reject_small_clusters(
                &ctx.units,
                &ctx.core_units,
                core_labels,
                &ctx.core_weights,
                &constraints,
                ctx.support,
                ctx.min_auto..=ctx.auto_max,
            );
            ctx.core_units = validated.core_units;
            core_labels = validated.labels;
            (ctx.core_vecs, ctx.core_weights) = core_geometry(&ctx.units, &ctx.core_units);
            constraints = validated.constraints;
        }
        after_ahc = core_labels.iter().copied().collect::<HashSet<_>>().len();
        diagnostics::core(
            "coverage",
            ctx.ch,
            &ctx.units,
            &ctx.core_units,
            &core_labels,
            ctx.support,
        );
        // Короткие шумные куски часто образуют ложные «голоса». Сливаем их с
        // ближайшим похожим голосом (косинус ≥ 0.45) как в моно, так и в стерео.
        if ctx.k.is_none() {
            let weights: Vec<f64> = ctx
                .core_units
                .iter()
                .map(|&index| ctx.units[index].dur)
                .collect();
            merge_tiny_clusters(
                &ctx.core_vecs,
                &mut core_labels,
                &weights,
                ctx.min_auto,
                ctx.profiles,
                &constraints,
            );
        }
        diagnostics::core(
            "tiny_merge",
            ctx.ch,
            &ctx.units,
            &ctx.core_units,
            &core_labels,
            ctx.support,
        );
        if ctx.k.is_none() {
            let mut uniq: Vec<usize> = core_labels.clone();
            uniq.sort();
            uniq.dedup();
            if ctx.max_speakers > 0 && uniq.len() > ctx.max_speakers {
                log::debug!(
                    target: "diar",
                    ch = ctx.ch,
                    before = uniq.len(),
                    after = ctx.max_speakers,
                    max_spk = ctx.max_speakers;
                    "ev=diar.max_speakers"
                );
                core_labels = agglomerative_weighted(
                    &ctx.core_vecs,
                    &ctx.core_weights,
                    &constraints,
                    f64::INFINITY,
                    Some(ctx.max_speakers),
                );
            } else if ctx.min_speakers > 1
                && uniq.len() < ctx.min_speakers
                && ctx.core_vecs.len() >= ctx.min_speakers
            {
                log::debug!(
                    target: "diar",
                    ch = ctx.ch,
                    before = uniq.len(),
                    after = ctx.min_speakers,
                    min_spk = ctx.min_speakers;
                    "ev=diar.max_speakers"
                );
                core_labels = agglomerative_weighted(
                    &ctx.core_vecs,
                    &ctx.core_weights,
                    &constraints,
                    f64::INFINITY,
                    Some(ctx.min_speakers),
                );
            }
        }
        if ctx.k.is_none() {
            merge_by_centroid_cosine(
                &ctx.core_vecs,
                &ctx.core_weights,
                &mut core_labels,
                &constraints,
                CENTROID_MERGE_SIM,
                ctx.min_auto,
            );
        }
        if ctx.k.is_none() && ctx.experiment.guards == Guards::On {
            let validated = coverage::reject_small_clusters(
                &ctx.units,
                &ctx.core_units,
                core_labels,
                &ctx.core_weights,
                &constraints,
                ctx.support,
                ctx.min_auto..=ctx.auto_max,
            );
            ctx.core_units = validated.core_units;
            core_labels = validated.labels;
            (ctx.core_vecs, ctx.core_weights) = core_geometry(&ctx.units, &ctx.core_units);
            constraints = validated.constraints;
        }
        diagnostics::core(
            "validated",
            ctx.ch,
            &ctx.units,
            &ctx.core_units,
            &core_labels,
            ctx.support,
        );
        log_cluster_summary(
            ctx.ch,
            ctx.k,
            &ctx.core_vecs,
            &core_labels,
            constraints.len(),
        );
        if constraint_retry_needed(
            ctx.k.is_some(),
            use_full,
            core_labels.iter().copied().collect::<HashSet<_>>().len(),
            !ctx.pairs.is_empty(),
        ) {
            log::debug!(
                target: "diar",
                ch = ctx.ch,
                pairs = ctx.pairs.len();
                "ev=diar.constraint_escalation"
            );
            use_full = true;
            continue;
        }
        break;
    }
    let separated_labels: HashSet<(usize, usize)> = constraints
        .iter()
        .filter_map(|&(a, b)| {
            let la = *core_labels.get(a)?;
            let lb = *core_labels.get(b)?;
            (la != lb).then(|| (la.min(lb), la.max(lb)))
        })
        .collect();
    ctx.core_labels = core_labels;
    ctx.after_ahc = after_ahc;
    ctx.separated_labels = separated_labels;
}

pub(super) fn assign_unit_labels(ctx: &mut DiarState<'_>) {
    (ctx.on_event)(88, "Голоса разделены по спикерам");
    ctx.unit_label = ctx
        .core_units
        .iter()
        .copied()
        .zip(ctx.core_labels.iter().copied())
        .collect();
    let mut unit_centroids = recompute_units(&ctx.units, &ctx.unit_label);
    for (index, unit) in ctx.units.iter().enumerate() {
        if ctx.unit_label.contains_key(&index) {
            continue;
        }
        let scored = |skip: Option<usize>| {
            unit_centroids
                .iter()
                .filter(|(&label, _)| Some(label) != skip)
                .map(|(&label, centroid)| (label, cosine_similarity(&unit.embedding, centroid)))
                // Тай-брейк по номеру кластера: обход `HashMap` случаен.
                .max_by(|a, b| a.1.total_cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
        };
        let Some((best_label, best_score)) = scored(None) else {
            continue;
        };
        let second_score = scored(Some(best_label))
            .map(|(_, score)| score)
            .unwrap_or(f64::NEG_INFINITY);
        let threshold = short_join_threshold(unit.dur);
        let matched = short_unit_matches(best_score, second_score, unit.dur);
        log::debug!(
            target: "diar",
            ch = ctx.ch,
            i = index,
            top1_id = best_label as i64,
            top1_sim = best_score,
            top2_sim = if second_score.is_finite() { second_score } else { 0.0 },
            margin = if second_score.is_finite() { best_score - second_score } else { best_score },
            threshold = threshold,
            matched = matched;
            "ev=diar.assign"
        );
        if matched {
            ctx.unit_label.insert(index, best_label);
            if ctx.experiment.centroids == Centroids::Online {
                unit_centroids = recompute_units(&ctx.units, &ctx.unit_label);
            }
        }
    }
    let mut next_label = ctx
        .unit_label
        .values()
        .copied()
        .max()
        .map_or(0, |label| label + 1);
    let promoted: HashSet<usize> = promote_unmatched_utterances(
        &ctx.units,
        &mut ctx.unit_label,
        &mut next_label,
        ctx.auto_max,
        ctx.support,
        ctx.echo,
    )
    .into_iter()
    .collect();
    ctx.promoted = promoted;
    if !ctx.promoted.is_empty() {
        log::debug!(
            target: "diar",
            ch = ctx.ch,
            promoted = ctx.promoted.len();
            "ev=diar.promote_unknown"
        );
    }
    fill_unit_labels_by_time(&ctx.units, &mut ctx.unit_label);
    if ctx.experiment.anchors == Anchors::Turns {
        turn_anchors::retain_refinement_labels(&ctx.units, &ctx.anchors, &mut ctx.unit_label);
    }
}
