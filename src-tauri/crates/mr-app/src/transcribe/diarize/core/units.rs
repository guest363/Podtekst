use std::collections::HashMap;

use super::super::acoustic_units;
use super::super::constraint_links::cannot_link_units;
use super::super::turn_anchors;
use super::super::{AcoustUnit, CORE_MIN_DUR};
use super::DiarState;
use super::EarlyExit;
use crate::transcribe::experiment::Anchors;

pub(super) fn core_geometry(
    units: &[AcoustUnit],
    core_units: &[usize],
) -> (Vec<Vec<f64>>, Vec<f64>) {
    (
        core_units
            .iter()
            .map(|&index| units[index].embedding.clone())
            .collect(),
        core_units
            .iter()
            .map(|&index| units[index].dur.clamp(0.4, 4.0) * units[index].quality)
            .collect(),
    )
}

/// Верхняя граница auto-k, если пользователь не задал max_speakers: защита от
/// дробления шума на десятки «голосов». shortcut: 12 без размеченного набора.
const AUTO_K_MAX_SPEAKERS: usize = 12;

pub(super) fn build_units(ctx: &mut DiarState<'_>) -> Result<(), EarlyExit> {
    let acoustic_units = {
        let _perf = crate::transcribe::perf::stage("diar_units");
        acoustic_units::build(
            ctx.samples,
            ctx.utterances,
            &mut ctx.extractor,
            ctx.support,
            ctx.echo,
            ctx.on_event,
        )
    };
    ctx.anchors = acoustic_units.anchors;
    ctx.units = acoustic_units.items;
    if ctx.units.is_empty() {
        for u in ctx.utterances.iter_mut() {
            u.speaker = ctx.default_name.to_string();
            u.diarized = true;
        }
        return Err(EarlyExit);
    }
    Ok(())
}

pub(super) fn select_core_units(ctx: &mut DiarState<'_>) {
    ctx.core_units = match ctx.experiment.anchors {
        Anchors::Turns => turn_anchors::core_indices(&ctx.units, &ctx.anchors),
        Anchors::Windows => {
            let core: Vec<_> = (0..ctx.units.len())
                .filter(|&index| ctx.units[index].dur >= CORE_MIN_DUR)
                .collect();
            if core.is_empty() {
                (0..ctx.units.len()).collect()
            } else {
                core
            }
        }
    };
    let (dur_min, dur_max) = ctx
        .core_units
        .iter()
        .fold((f64::INFINITY, 0.0f64), |(min, max), &index| {
            (min.min(ctx.units[index].dur), max.max(ctx.units[index].dur))
        });
    log::debug!(
        target: "diar",
        ch = ctx.ch,
        utts = ctx.n,
        units = ctx.units.len(),
        anchors = ctx.anchors.len(),
        core_units = ctx.core_units.len(),
        dur_min = if dur_min.is_finite() { dur_min } else { 0.0 },
        dur_max = dur_max;
        "ev=diar.units"
    );
    (ctx.core_vecs, ctx.core_weights) = core_geometry(&ctx.units, &ctx.core_units);
}

pub(super) fn resolve_speaker_bounds(ctx: &mut DiarState<'_>) {
    ctx.k = if ctx.min_speakers > 0 && ctx.min_speakers == ctx.max_speakers {
        Some(ctx.min_speakers)
    } else {
        None
    };
    // Калибровка: авто-режим допускает монологи 1..max_speakers без принуждения к 2 спикерам.
    ctx.min_auto = if ctx.min_speakers == 0 {
        1
    } else {
        ctx.min_speakers
    };
    let core_pos: HashMap<usize, usize> = ctx
        .core_units
        .iter()
        .enumerate()
        .map(|(position, &index)| (index, position))
        .collect();
    ctx.pairs = if ctx.max_speakers == 1 {
        Vec::new()
    } else {
        cannot_link_units(&ctx.units, &core_pos, ctx.support, &ctx.core_vecs)
    };
    ctx.auto_max = if ctx.max_speakers > 0 {
        ctx.max_speakers.max(ctx.min_auto)
    } else {
        AUTO_K_MAX_SPEAKERS.max(ctx.min_auto)
    };
}
