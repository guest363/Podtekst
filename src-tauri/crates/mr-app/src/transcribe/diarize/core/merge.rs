use std::collections::{HashMap, HashSet};

use super::super::AcoustUnit;

use crate::transcribe::clean_speech::SpeechSupport;

/// shortcut: порог выше максимума разных дикторов в small (0.8457) и full (0.8836);
/// дубли одного голоса после speaker_assignment лежат на ≥ 0.894. При росте
/// эталонной базы пересмотреть совместно с speaker_assignment.
pub(in crate::transcribe::diarize) const POST_ASSIGN_MERGE_SIM: f64 = 0.89;
/// Для двух полноценных кластеров (≥ 10 с, ≥ 2 реплик), разведённых PyAnnote `cannot_link`
/// и бимодальных по парному силуэту (≥ 0.05 у обоих), не сливаем близкие голоса ниже 0.92;
/// одномодальный over-split одного диктора имеет просевший силуэт и сливается на 0.89.
const POST_ASSIGN_SEPARATED_MERGE_SIM: f64 = 0.92;
const POST_ASSIGN_SEPARATED_MIN_SEC: f64 = 10.0;
const POST_ASSIGN_SEPARATED_MIN_SIL: f64 = 0.05;

pub(super) fn members_centroid(
    members: &[usize],
    embs: &[Option<Vec<f64>>],
    durs: &[f64],
    quals: &[f64],
) -> Option<Vec<f64>> {
    // Пары «вектор-вес» строим вместе: иначе веса съезжают на
    // реплики без эмбеддинга и центроид считается не по тем голосам.
    let weighted: Vec<(Vec<f64>, f64)> = members
        .iter()
        .filter_map(|&i| {
            embs.get(i)
                .and_then(Option::as_ref)
                .map(|vector| (vector.clone(), durs[i].min(8.0) * quals[i]))
        })
        .collect();
    if weighted.is_empty() {
        None
    } else {
        let (vecs, ws): (Vec<Vec<f64>>, Vec<f64>) = weighted.into_iter().unzip();
        Some(mr_ml::weighted_centroid(&vecs, &ws))
    }
}

fn pair_is_bimodal(
    members_a: &[usize],
    members_b: &[usize],
    embs: &[Option<Vec<f64>>],
    durs: &[f64],
    quals: &[f64],
) -> bool {
    let mut vecs = Vec::with_capacity(members_a.len() + members_b.len());
    let mut labels = Vec::with_capacity(members_a.len() + members_b.len());
    let mut weights = Vec::with_capacity(members_a.len() + members_b.len());
    let mut counts = [0usize; 2];
    for (side, members) in [(0usize, members_a), (1usize, members_b)] {
        for &i in members {
            let Some(vec) = embs.get(i).and_then(Option::as_ref) else {
                continue;
            };
            let weight = durs[i].min(8.0) * quals[i];
            if weight <= 0.0 {
                continue;
            }
            vecs.push(vec.clone());
            labels.push(side);
            weights.push(weight);
            counts[side] += 1;
        }
    }
    if counts[0] < 2 || counts[1] < 2 {
        return false;
    }
    let scores = mr_ml::cluster::silhouette_scores(&vecs, &labels);
    let mut sil_sum = [0.0f64; 2];
    let mut weight_sum = [0.0f64; 2];
    for ((&side, &score), &weight) in labels.iter().zip(&scores).zip(&weights) {
        sil_sum[side] += score * weight;
        weight_sum[side] += weight;
    }
    weight_sum[0] > 0.0
        && weight_sum[1] > 0.0
        && sil_sum[0] / weight_sum[0] >= POST_ASSIGN_SEPARATED_MIN_SIL
        && sil_sum[1] / weight_sum[1] >= POST_ASSIGN_SEPARATED_MIN_SIL
}

#[allow(clippy::too_many_arguments)]
pub(in crate::transcribe::diarize) fn merge_duplicate_clusters_post_assign(
    ch: i32,
    embs: &[Option<Vec<f64>>],
    durs: &[f64],
    quals: &[f64],
    label_of: &mut HashMap<usize, usize>,
    voice_runs: &mut [crate::transcribe::speaker_assignment::SpeakerSpan],
    separated_labels: &HashSet<(usize, usize)>,
    min_keep: usize,
) {
    let min_keep = min_keep.max(1);
    let mut separated: HashSet<(usize, usize)> = separated_labels
        .iter()
        .filter(|&&(a, b)| a != b)
        .map(|&(a, b)| (a.min(b), a.max(b)))
        .collect();
    loop {
        let mut by_cluster: HashMap<usize, Vec<usize>> = HashMap::new();
        for (&utt, &label) in label_of.iter() {
            by_cluster.entry(label).or_default().push(utt);
        }
        if by_cluster.len() <= min_keep {
            return;
        }
        let mut clusters: Vec<(usize, f64, Vec<usize>, Vec<f64>)> = by_cluster
            .into_iter()
            .filter_map(|(label, mut members)| {
                // Порядок обхода HashMap не должен влиять на сумму центроида.
                members.sort_unstable();
                let centroid = members_centroid(&members, embs, durs, quals)?;
                let speech: f64 = members.iter().map(|&i| durs[i]).sum();
                Some((label, speech, members, centroid))
            })
            .collect();
        clusters.sort_unstable_by_key(|(label, ..)| *label);
        let mut best: Option<(usize, usize, f64)> = None;
        for i in 0..clusters.len() {
            for j in (i + 1)..clusters.len() {
                let (la, sa, ma, ca) = &clusters[i];
                let (lb, sb, mb, cb) = &clusters[j];
                let sim = mr_ml::cosine_similarity(ca, cb);
                if sim < POST_ASSIGN_MERGE_SIM {
                    continue;
                }
                if sim < POST_ASSIGN_SEPARATED_MERGE_SIM
                    && sa.min(*sb) >= POST_ASSIGN_SEPARATED_MIN_SEC
                    && separated.contains(&((*la).min(*lb), (*la).max(*lb)))
                    && pair_is_bimodal(ma, mb, embs, durs, quals)
                {
                    continue;
                }
                let a_wins = sa
                    .total_cmp(sb)
                    .then_with(|| ma.len().cmp(&mb.len()))
                    .then_with(|| lb.cmp(la))
                    .is_gt();
                let (into, from) = if a_wins { (*la, *lb) } else { (*lb, *la) };
                if best.is_none_or(|(bi, bf, bsim)| {
                    sim > bsim || (sim == bsim && (into, from) < (bi, bf))
                }) {
                    best = Some((into, from, sim));
                }
            }
        }
        let Some((into, from, sim)) = best else {
            return;
        };
        log::debug!(
            target: "diar",
            ch = ch,
            from = from,
            into = into,
            similarity = sim;
            "ev=diar.merge_post_assign"
        );
        for label in label_of.values_mut() {
            if *label == from {
                *label = into;
            }
        }
        for span in voice_runs.iter_mut() {
            if span.label == from {
                span.label = into;
            }
        }
        if !separated.is_empty() {
            separated = separated
                .into_iter()
                .filter_map(|(a, b)| {
                    let na = if a == from { into } else { a };
                    let nb = if b == from { into } else { b };
                    (na != nb).then(|| (na.min(nb), na.max(nb)))
                })
                .collect();
        }
    }
}

pub(super) fn summarize_unit_members(
    units: &[AcoustUnit],
    members: &[usize],
    support: SpeechSupport<'_>,
) -> (Vec<f64>, f64, f64) {
    let vecs: Vec<Vec<f64>> = members
        .iter()
        .map(|&index| units[index].embedding.clone())
        .collect();
    let mut intervals = Vec::with_capacity(members.len());
    let mut covered = 0.0;
    let ws: Vec<f64> = members
        .iter()
        .map(|&index| {
            let unit = &units[index];
            intervals.push((unit.start, unit.end));
            let total = support.duration(&intervals);
            let weight = (total - covered).max(0.0) * unit.quality;
            covered = total;
            weight
        })
        .collect();
    let total_dur: f64 = members.iter().map(|&index| units[index].dur).sum();
    let quality: f64 = members
        .iter()
        .map(|&index| units[index].quality * units[index].dur)
        .sum::<f64>()
        / total_dur.max(1e-6);
    (mr_ml::weighted_centroid(&vecs, &ws), covered, quality)
}
