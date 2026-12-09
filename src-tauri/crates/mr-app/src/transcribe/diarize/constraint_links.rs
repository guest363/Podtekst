use std::collections::{HashMap, HashSet};

use mr_ml::cosine_similarity;
use mr_ml::onnx::segmentation::FRAME_SAMPLES;

use super::super::clean_speech::SpeechSupport;
use super::{AcoustUnit, CORE_MIN_DUR};

/// Замер на AMI (real10, 120 с) и на synth-ru-2spk: ложные пары PyAnnote, где
/// один голос разведён на два локальных класса, дают sim юнитов 0.66–0.81 при
/// min_purity 0.98–1.0; единственная верная пара перекрытия в synth-ru-2spk —
/// sim 0.677 при min_purity 0.679. Дискриминатор — сочетание: уверенная
/// локальная метка вместе с акустическим сходством «один голос» означает
/// ошибку меток, а не перекрытие; при размытой метке ограничение сохраняется.
const CONTRADICTION_SIM: f64 = 0.65;
const CONTRADICTION_PURITY: f64 = 0.90;
/// Выше эталонной пары перекрытия (0.677 в synth-ru-2spk): при sim ≥ 0.75 оба
/// юнита принадлежат одному голосу, даже если наложение кадров сбило min_purity
/// ниже 0.90; без сброса ложный cannot-link дробит моно-кластер на дубли.
const HIGH_CONTRADICTION_SIM: f64 = 0.75;

fn pair_sim(core_vecs: &[Vec<f64>], i: usize, j: usize) -> f64 {
    match (core_vecs.get(i), core_vecs.get(j)) {
        (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() => cosine_similarity(a, b),
        _ => f64::NAN,
    }
}

fn pair_contradicts(sim: f64, purity: f64) -> bool {
    sim >= HIGH_CONTRADICTION_SIM || (sim >= CONTRADICTION_SIM && purity >= CONTRADICTION_PURITY)
}

pub(super) fn cannot_link_units(
    units: &[AcoustUnit],
    core_pos: &HashMap<usize, usize>,
    support: SpeechSupport<'_>,
    core_vecs: &[Vec<f64>],
) -> Vec<(usize, usize)> {
    let Some(segmentation) = support.segmentation else {
        return vec![];
    };
    const SR: f64 = 16000.0;
    let frame_sec = FRAME_SAMPLES as f64 / SR;
    let mut pairs = HashSet::new();
    let mut cross_turn_pairs = 0;
    let mut supported_memberships = 0;
    let mut evidence: HashMap<(usize, usize), PairStats> = HashMap::new();
    let mut window_contradicted: HashSet<(usize, usize)> = HashSet::new();
    for window in &segmentation.windows {
        let window_start = window.start_sample as f64 / SR;
        let window_end = (window.start_sample + window.classes.len() * FRAME_SAMPLES) as f64 / SR;
        let mut members: [Vec<Member>; 3] = Default::default();
        for (&index, &position) in core_pos {
            let unit = &units[index];
            let start = unit.start.max(window_start);
            let end = unit.end.min(window_end);
            if end <= start {
                continue;
            }
            let from =
                (((start - window_start) / frame_sec).floor() as usize).min(window.classes.len());
            let to = (((end - window_start) / frame_sec).ceil() as usize).min(window.classes.len());
            let mut intervals: [Vec<(f64, f64)>; 3] = Default::default();
            for (offset, &class) in window.classes[from..to].iter().enumerate() {
                if !(1..=3).contains(&class) {
                    continue;
                }
                let frame_start_sample = window.start_sample + (from + offset) * FRAME_SAMPLES;
                let frame_start = (frame_start_sample as f64 / SR).max(start);
                let frame_end = ((frame_start_sample + FRAME_SAMPLES) as f64 / SR).min(end);
                if frame_end <= frame_start {
                    continue;
                }
                let spans = &mut intervals[usize::from(class) - 1];
                if let Some(last) = spans.last_mut().filter(|last| last.1 == frame_start) {
                    last.1 = frame_end;
                } else {
                    spans.push((frame_start, frame_end));
                }
            }
            let overlap = intervals.map(|intervals| support.duration(&intervals));
            let total: f64 = overlap.iter().sum();
            let Some((local, &best)) = overlap.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1))
            else {
                continue;
            };
            if best >= CORE_MIN_DUR && best / total >= 0.6 {
                members[local].push(Member {
                    position,
                    utterance: unit.utterance,
                    purity: best / total,
                    support: best,
                });
                supported_memberships += 1;
            }
        }
        for a in 0..3 {
            for b in (a + 1)..3 {
                if members[a].is_empty() || members[b].is_empty() {
                    continue;
                }
                let split_contradicts = members[a].iter().any(|ma| {
                    members[b].iter().any(|mb| {
                        let sim = pair_sim(core_vecs, ma.position, mb.position);
                        pair_contradicts(sim, ma.purity.min(mb.purity))
                    })
                });
                for member_a in &members[a] {
                    for member_b in &members[b] {
                        let key = (
                            member_a.position.min(member_b.position),
                            member_a.position.max(member_b.position),
                        );
                        // Если сплит (a, b) в окне уже опровергнут уверенной парой одного голоса,
                        // пограничная пара с тем же порогом сходства — тоже ложная.
                        if split_contradicts
                            && pair_sim(core_vecs, key.0, key.1) >= CONTRADICTION_SIM
                        {
                            window_contradicted.insert(key);
                        }
                        let slot = evidence.entry(key).or_insert(PairStats {
                            utt_a: member_a.utterance,
                            utt_b: member_b.utterance,
                            local_a: a,
                            local_b: b,
                            min_purity: 1.0,
                            min_support: f64::INFINITY,
                        });
                        slot.min_purity = slot.min_purity.min(member_a.purity).min(member_b.purity);
                        slot.min_support =
                            slot.min_support.min(member_a.support).min(member_b.support);
                        if pairs.insert(key) && member_a.utterance != member_b.utterance {
                            cross_turn_pairs += 1;
                        }
                    }
                }
            }
        }
    }
    let mut pairs: Vec<_> = pairs.into_iter().collect();
    pairs.sort_unstable();
    let mut evidence: Vec<_> = evidence.into_iter().collect();
    evidence.sort_unstable_by_key(|(key, _)| *key);
    let mut dropped: HashSet<(usize, usize)> = HashSet::new();
    for ((i, j), stats) in &evidence {
        let sim = pair_sim(core_vecs, *i, *j);
        let conflicts =
            pair_contradicts(sim, stats.min_purity) || window_contradicted.contains(&(*i, *j));
        if conflicts {
            dropped.insert((*i, *j));
        }
        log::debug!(
            target: "diar",
            i,
            j,
            utt_a = stats.utt_a,
            utt_b = stats.utt_b,
            local_a = stats.local_a,
            local_b = stats.local_b,
            min_purity = stats.min_purity,
            min_support = stats.min_support,
            sim,
            dropped = conflicts;
            "ev=diar.cannot_link_pair"
        );
    }
    let dropped_pairs = dropped.len();
    pairs.retain(|key| !dropped.contains(key));
    log::debug!(
        target: "diar",
        windows = segmentation.windows.len(),
        core_units = core_pos.len(),
        supported_memberships = supported_memberships,
        pairs = pairs.len(),
        dropped_pairs = dropped_pairs,
        cross_turn_pairs = cross_turn_pairs;
        "ev=diar.cannot_link"
    );
    pairs
}

struct Member {
    position: usize,
    utterance: usize,
    purity: f64,
    support: f64,
}

struct PairStats {
    utt_a: usize,
    utt_b: usize,
    local_a: usize,
    local_b: usize,
    min_purity: f64,
    min_support: f64,
}

pub(super) fn pairs_above_sim(
    core_vecs: &[Vec<f64>],
    pairs: &[(usize, usize)],
    min_sim: f64,
) -> Vec<(usize, usize)> {
    pairs
        .iter()
        .filter(|&&(i, j)| {
            core_vecs
                .get(i)
                .zip(core_vecs.get(j))
                .is_some_and(|(a, b)| cosine_similarity(a, b) >= min_sim)
        })
        .copied()
        .collect()
}

#[cfg(test)]
mod tests;
