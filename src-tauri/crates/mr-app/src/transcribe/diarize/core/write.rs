use std::collections::HashMap;

use mr_ml::cosine_similarity;

use super::super::acoustic_units;
use super::super::split::refine_ch1_with_verifier;
use super::DiarState;
use crate::transcribe::{SpeakerInfo, Utterance};

pub(super) fn write_back(ctx: &mut DiarState<'_>) -> (Vec<SpeakerInfo>, Vec<Utterance>) {
    for (i, u) in ctx.utterances.iter_mut().enumerate() {
        u.speaker = ctx.cluster_name[&ctx.label_of[&i]].clone();
        u.diarized = true;
        u.silhouette = ctx.silhouettes[i];
    }
    let voice_timeline: Vec<Utterance> = ctx
        .voice_runs
        .iter()
        .filter_map(|span| {
            ctx.cluster_name.get(&span.label).map(|name| Utterance {
                start: span.start,
                end: span.end,
                speaker: name.clone(),
                channel: ctx.channel_idx,
                text: String::new(),
                diarized: true,
                silhouette: 0.0,
                words: Vec::new(),
                ctc_used: false,
            })
        })
        .collect();
    // Консервативное доразбиение только для ch=1: моно и микрофон сохраняют прежнюю геометрию.
    if ctx.channel_idx == Some(1) {
        let centroids: HashMap<&str, &[f64]> = ctx
            .infos
            .iter()
            .filter_map(|info| {
                info.embedding
                    .as_deref()
                    .map(|emb| (info.name.as_str(), emb))
            })
            .collect();
        let extractor = &mut ctx.extractor;
        let samples = ctx.samples;
        let support = ctx.support;
        refine_ch1_with_verifier(
            ctx.utterances,
            &voice_timeline,
            &ctx.protected,
            &ctx.promoted_utts,
            &mut |own, target, start, end| {
                let (Some(ext), Some(own_emb), Some(target_emb)) = (
                    extractor.as_deref_mut(),
                    centroids.get(own).copied(),
                    centroids.get(target).copied(),
                ) else {
                    return true;
                };
                let Some((chunk, _)) =
                    acoustic_units::extract_clean_chunk(samples, start, end, support)
                else {
                    return false;
                };
                let Ok(Some(piece_emb)) = ext.embed(&chunk) else {
                    return false;
                };
                cosine_similarity(&piece_emb, target_emb) > cosine_similarity(&piece_emb, own_emb)
            },
        );
    }
    if cfg!(debug_assertions) {
        // Контракт бенчмарка: харнесс считает DER по отрезкам диаризации независимо от ASR-текста.
        let segments: Vec<serde_json::Value> = ctx
            .utterances
            .iter()
            .map(|u| {
                serde_json::json!({
                    "start": u.start,
                    "end": u.end,
                    "speaker": crate::logging::speaker_token(&u.speaker),
                    "channel": ctx.channel_idx,
                })
            })
            .collect();
        crate::logging::write_artifact_json(
            &format!("diar/ch{}.segments.json", ctx.ch),
            &serde_json::json!({ "segments": segments }),
        );
    }
    (std::mem::take(&mut ctx.infos), voice_timeline)
}
