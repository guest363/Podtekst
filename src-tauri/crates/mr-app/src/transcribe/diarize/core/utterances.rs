use std::collections::{HashMap, HashSet};

use super::super::coverage;
use super::super::diagnostics;
use super::super::profiles::reassign_short_replies;
use super::super::segments::{fill_labels_by_time, promoted_utterances, smooth_labels_mono};
use super::assignment_max_speakers;
use super::merge::{merge_duplicate_clusters_post_assign, summarize_unit_members};
use super::{DiarState, EarlyExit};
use crate::transcribe::experiment::Guards;

pub(super) fn collect_utterance_data(ctx: &mut DiarState<'_>) -> Result<(), EarlyExit> {
    ctx.protected = match ctx.experiment.guards {
        Guards::On => coverage::split_covered_utterances(
            ctx.utterances,
            &mut ctx.units,
            &mut ctx.unit_label,
            ctx.support,
        ),
        Guards::Off => HashMap::new(),
    };
    ctx.n = ctx.utterances.len();
    ctx.embs.resize(ctx.n, None);
    ctx.durs.resize(ctx.n, 0.0);
    ctx.quals.resize(ctx.n, 1.0);
    let label_duration = coverage::label_durations(&ctx.units, &ctx.unit_label, ctx.support);
    let mut durations_by_utterance: HashMap<usize, Vec<(usize, f64)>> = HashMap::new();
    for (&(utterance, label), &duration) in &label_duration {
        durations_by_utterance
            .entry(utterance)
            .or_default()
            .push((label, duration));
    }
    let mut units_by_utterance: Vec<Vec<usize>> = vec![Vec::new(); ctx.n];
    for (index, unit) in ctx.units.iter().enumerate() {
        if unit.utterance < ctx.n {
            units_by_utterance[unit.utterance].push(index);
        }
    }
    let mut valid: Vec<usize> = vec![];
    for (utterance, utterance_units) in units_by_utterance.iter().enumerate() {
        let Some((label, _)) = durations_by_utterance
            .get(&utterance)
            .and_then(|durations| {
                durations
                    .iter()
                    .copied()
                    .max_by(|a, b| a.1.total_cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
            })
        else {
            continue;
        };
        let members: Vec<usize> = utterance_units
            .iter()
            .copied()
            .filter(|&index| ctx.unit_label.get(&index) == Some(&label))
            .collect();
        if members.is_empty() {
            continue;
        }
        let (embedding, covered, quality) =
            summarize_unit_members(&ctx.units, &members, ctx.support);
        ctx.embs[utterance] = Some(embedding);
        ctx.durs[utterance] = covered;
        ctx.quals[utterance] = quality;
        ctx.label_of.insert(utterance, label);
        valid.push(utterance);
    }
    if valid.is_empty() {
        for u in ctx.utterances.iter_mut() {
            u.speaker = ctx.default_name.to_string();
            u.diarized = true;
        }
        return Err(EarlyExit);
    }
    // Короткие реплики без совпадения в diar.assign всё равно имеют готовый вектор:
    // без него speaker_assignment пропускает их и теряет разделение в окнах PyAnnote.
    for (utterance, utterance_units) in units_by_utterance.iter().enumerate() {
        if ctx.embs[utterance].is_none() && !utterance_units.is_empty() {
            let (embedding, covered, quality) =
                summarize_unit_members(&ctx.units, utterance_units, ctx.support);
            ctx.embs[utterance] = Some(embedding);
            ctx.durs[utterance] = covered;
            ctx.quals[utterance] = quality;
        }
    }
    // Индексы реплик уже пересобраны split_covered_utterances:
    // неизвестные голоса ищем по меткам, а не по индексам до split.
    ctx.promoted_utts = promoted_utterances(&ctx.label_of, &ctx.promoted);
    fill_labels_by_time(ctx.utterances, &mut ctx.label_of);
    ctx.after_coverage = ctx.label_of.values().copied().collect::<HashSet<_>>().len();
    diagnostics::turns(
        "assignment",
        ctx.ch,
        ctx.utterances,
        &ctx.label_of,
        ctx.support,
    );

    // Одиночный шумный кусок не должен рвать монолог на два голоса.
    // При явно заданном минимуме спикеров не сглаживаем: метки важнее.
    if ctx.channel_idx != Some(0) && ctx.min_speakers == 0 {
        smooth_labels_mono(
            ctx.utterances,
            &ctx.embs,
            &ctx.durs,
            &ctx.quals,
            &mut ctx.label_of,
            &ctx.separated_labels,
        );
        // На ch=1 одиночные реплики неизвестного собеседника не должны
        // поглощаться соседом: дальнейшее уточнение делает speaker_assignment.
        if ctx.channel_idx == Some(1) {
            coverage::restore_protected(&mut ctx.label_of, &ctx.promoted_utts);
        }
    }
    ctx.after_smooth = ctx.label_of.values().copied().collect::<HashSet<_>>().len();
    diagnostics::turns(
        "smoothing",
        ctx.ch,
        ctx.utterances,
        &ctx.label_of,
        ctx.support,
    );
    coverage::restore_protected(&mut ctx.label_of, &ctx.protected);
    let promoted_keys: HashSet<usize> = ctx.promoted_utts.keys().copied().collect();
    if let Some(segmentation) = ctx.segmentation {
        let assignment_max = assignment_max_speakers(&ctx.label_of, ctx.max_speakers, ctx.echo);
        let outcome = crate::transcribe::speaker_assignment::apply(
            segmentation,
            ctx.utterances,
            &ctx.embs,
            &ctx.durs,
            &ctx.quals,
            &mut ctx.label_of,
            &promoted_keys,
            &ctx.separated_labels,
            assignment_max,
        );
        // Поле spans нужно для unit-тестов speaker_assignment; доразбиение опирается на voice_runs.
        let _ = outcome.spans;
        ctx.voice_runs = outcome.voice_runs;
    }
    ctx.after_assignment = ctx.label_of.values().copied().collect::<HashSet<_>>().len();
    coverage::restore_protected(&mut ctx.label_of, &ctx.protected);
    if ctx.echo.is_some() {
        reassign_short_replies(
            ctx.utterances,
            &ctx.embs,
            &ctx.durs,
            &ctx.quals,
            &mut ctx.label_of,
        );
    }
    coverage::restore_protected(&mut ctx.label_of, &ctx.protected);
    if ctx.k.is_none() {
        merge_duplicate_clusters_post_assign(
            ctx.ch,
            &ctx.embs,
            &ctx.durs,
            &ctx.quals,
            &mut ctx.label_of,
            &mut ctx.voice_runs,
            &ctx.separated_labels,
            ctx.min_auto,
        );
    }
    let scored: Vec<usize> = (0..ctx.n).filter(|&i| ctx.embs[i].is_some()).collect();
    let final_vecs: Vec<Vec<f64>> = scored
        .iter()
        .map(|&i| ctx.embs[i].clone().unwrap())
        .collect();
    diagnostics::turns("final", ctx.ch, ctx.utterances, &ctx.label_of, ctx.support);
    let final_labels: Vec<usize> = scored.iter().map(|&i| ctx.label_of[&i]).collect();
    let final_scores = mr_ml::cluster::silhouette_scores(&final_vecs, &final_labels);
    ctx.silhouettes = vec![0.0f64; ctx.n];
    for (&i, score) in scored.iter().zip(final_scores) {
        ctx.silhouettes[i] = score;
    }
    ctx.raw_clusters = ctx.label_of.values().copied().collect();
    ctx.raw_clusters.sort();
    ctx.raw_clusters.dedup();
    let candidate_k = ctx
        .core_labels
        .iter()
        .copied()
        .collect::<HashSet<_>>()
        .len();
    if candidate_k >= 2 && ctx.raw_clusters.len() == 1 {
        log::debug!(target: "diar", ch = ctx.ch, before = candidate_k, after_ahc = ctx.after_ahc, after_coverage = ctx.after_coverage, after_smooth = ctx.after_smooth, after_assignment = ctx.after_assignment, after = 1; "ev=diar.collapse");
    }
    Ok(())
}
