use std::collections::HashMap;

use mr_ml::{match_voiceprints_matrix_with_f0, ClusterMatch, SpeakerProfile};

use super::super::profiles::{eligible_clusters, empty_match, pick_samples};
use super::super::{MIN_NAMED_CLEAN_SEC, SHORT_NAME_MIN_MARGIN, SHORT_NAME_MIN_SIM};
use crate::transcribe::{SpeakerInfo, Utterance};

use super::merge::members_centroid;
use super::DiarState;

fn cluster_centroid(
    label_of: &HashMap<usize, usize>,
    embs: &[Option<Vec<f64>>],
    durs: &[f64],
    quals: &[f64],
    c: usize,
) -> Vec<f64> {
    let mut members: Vec<usize> = label_of
        .iter()
        .filter(|(_, &l)| l == c)
        .map(|(&i, _)| i)
        .collect();
    // Порядок обхода HashMap не должен влиять на сумму центроида.
    members.sort_unstable();
    members_centroid(&members, embs, durs, quals).unwrap_or_else(|| vec![0.0; mr_ml::EMBEDDING_DIM])
}

fn cluster_f0_median(
    label_of: &HashMap<usize, usize>,
    utterances: &[Utterance],
    samples: &[f32],
    c: usize,
) -> Option<f64> {
    const MAX_F0_SAMPLES: usize = 16_000 * 15;
    const GAP_ZERO_SAMPLES: usize = 1_600;
    let mut spans: Vec<(f64, f64, f64)> = label_of
        .iter()
        .filter(|(_, &l)| l == c)
        .filter_map(|(&idx, _)| utterances.get(idx))
        .map(|u| ((u.end - u.start).max(0.0), u.start.max(0.0), u.end.max(0.0)))
        .collect();
    spans.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut buf = Vec::with_capacity(MAX_F0_SAMPLES.min(samples.len()));
    for (_, s, e) in spans {
        if buf.len() >= MAX_F0_SAMPLES {
            break;
        }
        let lo = (s * 16_000.0).floor().max(0.0) as usize;
        let hi = ((e * 16_000.0).ceil().max(0.0) as usize).min(samples.len());
        if hi <= lo {
            continue;
        }
        if !buf.is_empty() {
            buf.resize((buf.len() + GAP_ZERO_SAMPLES).min(MAX_F0_SAMPLES), 0.0);
        }
        let remain = MAX_F0_SAMPLES.saturating_sub(buf.len());
        let take = (hi - lo).min(remain);
        buf.extend_from_slice(&samples[lo..lo + take]);
    }
    mr_metrics::estimate_f0_median_hz(&buf)
}

pub(super) fn short_name_allowed(candidate: &ClusterMatch) -> bool {
    candidate.matched
        && candidate.similarity >= SHORT_NAME_MIN_SIM
        && candidate.margin >= SHORT_NAME_MIN_MARGIN
}

fn short_unrounded_margin_ok(embedding: &[f64], profiles: &[SpeakerProfile]) -> bool {
    if profiles.len() <= 1 {
        return true;
    }
    mr_ml::best_profile_match(embedding, profiles)
        .is_some_and(|(_, best, second)| best - second >= SHORT_NAME_MIN_MARGIN)
}

pub(super) fn match_profiles(ctx: &mut DiarState<'_>) {
    let eligible = eligible_clusters(&ctx.raw_clusters, &ctx.label_of, &ctx.embs, &ctx.durs);
    let (long, short): (Vec<_>, Vec<_>) = eligible
        .into_iter()
        .partition(|&(_, clean_sec)| clean_sec >= MIN_NAMED_CLEAN_SEC);
    ctx.matches = ctx.raw_clusters.iter().map(|_| empty_match()).collect();
    // Длинные кластеры матчатся первыми и не конкурируют с коротким образцом:
    // иначе точное совпадение короткой реплики могло занять имя и оставить
    // длинный кластер того же человека безымянным.
    let long_centroids: Vec<Vec<f64>> = long
        .iter()
        .map(|&(k, _)| {
            cluster_centroid(
                &ctx.label_of,
                &ctx.embs,
                &ctx.durs,
                &ctx.quals,
                ctx.raw_clusters[k],
            )
        })
        .collect();
    let long_f0: Vec<Option<f64>> = long
        .iter()
        .map(|&(k, _)| {
            cluster_f0_median(
                &ctx.label_of,
                ctx.utterances,
                ctx.samples,
                ctx.raw_clusters[k],
            )
        })
        .collect();
    let matched_long = match_voiceprints_matrix_with_f0(
        &long_centroids,
        &long_f0,
        ctx.profiles,
        mr_ml::DEFAULT_MATCH_THRESHOLD,
        mr_ml::DEFAULT_MIN_MARGIN,
    );
    for (slot, &(k, _)) in long.iter().enumerate() {
        ctx.matches[k] = matched_long[slot].clone();
    }
    let short_centroids: Vec<Vec<f64>> = short
        .iter()
        .map(|&(k, _)| {
            cluster_centroid(
                &ctx.label_of,
                &ctx.embs,
                &ctx.durs,
                &ctx.quals,
                ctx.raw_clusters[k],
            )
        })
        .collect();
    let short_f0: Vec<Option<f64>> = short
        .iter()
        .map(|&(k, _)| {
            cluster_f0_median(
                &ctx.label_of,
                ctx.utterances,
                ctx.samples,
                ctx.raw_clusters[k],
            )
        })
        .collect();
    let matched_short = match_voiceprints_matrix_with_f0(
        &short_centroids,
        &short_f0,
        ctx.profiles,
        SHORT_NAME_MIN_SIM,
        SHORT_NAME_MIN_MARGIN,
    );
    for (slot, &(k, _)) in short.iter().enumerate() {
        let candidate = &matched_short[slot];
        if short_name_allowed(candidate)
            && short_unrounded_margin_ok(&short_centroids[slot], ctx.profiles)
        {
            ctx.matches[k] = candidate.clone();
        }
    }
    ctx.cluster_name = HashMap::new();
    ctx.cluster_pack_id = HashMap::new();
    ctx.cluster_pack_name = HashMap::new();
    let mut unmatched = vec![];
    for (k, &c) in ctx.raw_clusters.iter().enumerate() {
        if ctx.matches[k].matched {
            let m_name = ctx.matches[k].name.clone().unwrap();
            ctx.cluster_name.insert(c, m_name);
            if let Some(pid) = &ctx.matches[k].pack_id {
                ctx.cluster_pack_id.insert(c, pid.clone());
            }
            if let Some(pname) = &ctx.matches[k].pack_name {
                ctx.cluster_pack_name.insert(c, pname.clone());
            }
        } else {
            unmatched.push(c);
        }
    }
    unmatched.sort_by(|&a, &b| {
        let ca = ctx.label_of.values().filter(|&&l| l == a).count();
        let cb = ctx.label_of.values().filter(|&&l| l == b).count();
        let first_start = |cluster: usize| {
            ctx.label_of
                .iter()
                .filter(|(_, &l)| l == cluster)
                .map(|(&i, _)| ctx.utterances[i].start)
                .fold(f64::INFINITY, f64::min)
        };
        cb.cmp(&ca)
            .then_with(|| first_start(a).total_cmp(&first_start(b)))
            .then_with(|| a.cmp(&b))
    });
    let generic = [
        "Собеседник",
        "Собеседники",
        "Участник",
        "Участники",
        "Other",
    ];
    if ctx.raw_clusters.len() == 1 && unmatched.len() == 1 {
        ctx.cluster_name
            .insert(ctx.raw_clusters[0], ctx.default_name.to_string());
    } else {
        let mut used: std::collections::HashSet<String> =
            ctx.cluster_name.values().cloned().collect();
        let default_used = used.contains(ctx.default_name) || !ctx.cluster_name.is_empty();
        let mut next_num = 1usize;
        for (idx, c) in unmatched.into_iter().enumerate() {
            let name = if idx == 0 && !default_used && !generic.contains(&ctx.default_name) {
                ctx.default_name.to_string()
            } else {
                while used.contains(&format!("{} {next_num}", ctx.prefix)) {
                    next_num += 1;
                }
                let name = format!("{} {next_num}", ctx.prefix);
                next_num += 1;
                name
            };
            used.insert(name.clone());
            ctx.cluster_name.insert(c, name);
        }
    }
}

pub(super) fn build_speaker_cards(ctx: &mut DiarState<'_>) {
    let mut unique: Vec<String> = vec![];
    for c in ctx.raw_clusters.iter() {
        let nm = &ctx.cluster_name[c];
        if !unique.contains(nm) {
            unique.push(nm.clone());
        }
    }
    ctx.infos = vec![];
    for name in unique {
        let cids: Vec<usize> = ctx
            .raw_clusters
            .iter()
            .copied()
            .filter(|c| ctx.cluster_name[c] == name)
            .collect();
        let members: Vec<usize> = {
            let mut members: Vec<usize> = ctx
                .label_of
                .iter()
                .filter(|(_, &l)| cids.contains(&l))
                .map(|(&i, _)| i)
                .collect();
            members.sort_unstable();
            members
        };
        if members.is_empty() {
            continue;
        }
        let is_matched = cids.iter().any(|c| {
            let k = ctx
                .raw_clusters
                .iter()
                .position(|x| x == c)
                .expect("c из raw_clusters");
            ctx.matches[k].matched && ctx.matches[k].name.as_deref() == Some(&name)
        });
        let sim = cids
            .iter()
            .map(|c| {
                ctx.matches[ctx
                    .raw_clusters
                    .iter()
                    .position(|x| x == c)
                    .expect("c из raw_clusters")]
                .similarity
            })
            .fold(0.0f64, f64::max);
        let mut cands = vec![];
        for c in cids.iter() {
            let k = ctx
                .raw_clusters
                .iter()
                .position(|x| x == c)
                .expect("c из raw_clusters");
            for mc in &ctx.matches[k].candidates {
                if !cands.iter().any(|(n, _): &(String, f64)| n == &mc.name) {
                    cands.push((mc.name.clone(), mc.similarity));
                }
            }
        }
        let member_utts: Vec<&Utterance> = members.iter().map(|&i| &ctx.utterances[i]).collect();
        let samples = pick_samples(&member_utts, 3);
        let (weighted_sil, sil_weight) = members.iter().filter(|&&i| ctx.embs[i].is_some()).fold(
            (0.0, 0.0),
            |(sum, total), &i| {
                let weight = ctx.durs[i].min(8.0) * ctx.quals[i];
                (sum + ctx.silhouettes[i] * weight, total + weight)
            },
        );
        let speaker_silhouette = if sil_weight > 0.0 {
            weighted_sil / sil_weight
        } else {
            0.0
        };
        let emb = members_centroid(&members, &ctx.embs, &ctx.durs, &ctx.quals);
        let spk_id = if ctx.channel_idx == Some(0) && name == ctx.default_name {
            "speaker_me".to_string()
        } else if let Some(ch) = ctx.channel_idx {
            format!("spk_ch{ch}_{name}")
        } else {
            format!("spk_{name}")
        };
        let matched_pack_id = if is_matched {
            cids.iter()
                .find_map(|c| ctx.cluster_pack_id.get(c))
                .cloned()
        } else {
            None
        };
        let matched_pack_name = if is_matched {
            cids.iter()
                .find_map(|c| ctx.cluster_pack_name.get(c))
                .cloned()
        } else {
            None
        };
        ctx.infos.push(SpeakerInfo {
            id: spk_id,
            name: name.clone(),
            channel: ctx.channel_idx,
            matched: is_matched,
            matched_name: if is_matched { Some(name.clone()) } else { None },
            matched_pack_id,
            matched_pack_name,
            similarity: (sim * 1000.0).round() / 1000.0,
            silhouette: (speaker_silhouette * 1000.0).round() / 1000.0,
            candidates: cands,
            embedding: emb.filter(|v| v.iter().any(|&x| x.abs() > 1e-12)),
            samples,
            utterances_count: members.len(),
            total_speech_sec: (members
                .iter()
                .map(|&i| (ctx.utterances[i].end - ctx.utterances[i].start).max(0.0))
                .sum::<f64>()
                * 10.0)
                .round()
                / 10.0,
        });
    }
}
