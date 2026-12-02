use std::collections::{BTreeSet, HashMap, HashSet};

use crate::extract;
use crate::noise;
use crate::parse::{ParsedItem, ParsedSummary};
use crate::preset::{Preset, SectionRole};
use crate::text::{self, Transcript, Utterance};

use super::rules::{decision_topic, reversal_signal};
use super::PairScorer;

pub(super) const MAX_CANDIDATES_PER_ITEM: usize = 8;
pub(super) const MAX_SOURCE_TURNS: usize = 4;
const NEURAL_SALIENT_TURN_MIN: f32 = 0.18;
const NEURAL_FALLBACK_TURN_MIN: f32 = 0.12;
pub(super) const NEURAL_ACTION_MIN_PROB: f32 = 0.22;
pub(super) const NEURAL_PLAIN_MIN_PROB: f32 = 0.12;

#[derive(Clone)]
pub(super) struct ItemEval {
    pub is_housekeeping: bool,
    pub candidates: Vec<usize>,
    pub context: BTreeSet<usize>,
    pub neural_applied: bool,
    pub max_prob: f32,
    pub turn_probs: HashMap<usize, f32>,
    pub source_turns: Vec<usize>,
}

pub(super) fn calibrate_logit(logit: f32) -> f32 {
    if !logit.is_finite() {
        return 0.0;
    }
    1.0 / (1.0 + (-logit / 2.0).exp())
}

pub(super) fn evaluate(
    parsed: &ParsedSummary,
    transcript: &Transcript,
    preset: &Preset,
    stems: &[HashSet<String>],
    scorer: &mut dyn PairScorer,
) -> Vec<Vec<ItemEval>> {
    let utterances = &transcript.utterances;
    let mut evals: Vec<Vec<ItemEval>> = parsed
        .sections
        .iter()
        .map(|sec| {
            sec.items
                .iter()
                .map(|item| {
                    let is_empty_stub = !preset.hide_empty
                        && crate::parse::is_absence_item(&sec.id, sec.role, &item.text);
                    build_item_eval(
                        item,
                        utterances,
                        stems,
                        preset.ignore_chatter,
                        is_empty_stub,
                    )
                })
                .collect()
        })
        .collect();

    if !scorer.is_neural() || utterances.is_empty() {
        return evals;
    }

    let mut queries: Vec<String> = Vec::new();
    let mut docs: HashMap<usize, String> = HashMap::new();
    let mut jobs: Vec<(usize, usize, usize, usize)> = Vec::new();

    for (sec_idx, sec) in parsed.sections.iter().enumerate() {
        for (item_idx, item) in sec.items.iter().enumerate() {
            let eval = &evals[sec_idx][item_idx];
            if eval.is_housekeeping || eval.candidates.is_empty() {
                continue;
            }
            let q_idx = queries.len();
            queries.push(format_query(item));
            for &turn_idx in &eval.candidates {
                docs.entry(turn_idx).or_insert_with(|| {
                    let turn = &utterances[turn_idx];
                    if turn.speaker.trim().is_empty() {
                        turn.text.clone()
                    } else {
                        format!("{}: {}", turn.speaker.trim(), turn.text)
                    }
                });
                jobs.push((sec_idx, item_idx, turn_idx, q_idx));
            }
        }
    }

    if jobs.is_empty() {
        return evals;
    }

    let pairs: Vec<(&str, &str)> = jobs
        .iter()
        .map(|&(_, _, turn_idx, q_idx)| (queries[q_idx].as_str(), docs[&turn_idx].as_str()))
        .collect();

    let Ok(logits) = scorer.score_pairs(&pairs) else {
        return evals;
    };
    if logits.len() != jobs.len() {
        return evals;
    }

    for (&(sec_idx, item_idx, turn_idx, _), logit) in jobs.iter().zip(logits) {
        let eval = &mut evals[sec_idx][item_idx];
        let prob = calibrate_logit(logit);
        eval.turn_probs.insert(turn_idx, prob);
        if prob > eval.max_prob {
            eval.max_prob = prob;
        }
        eval.neural_applied = true;
    }

    for (sec_idx, sec) in parsed.sections.iter().enumerate() {
        for (item_idx, item) in sec.items.iter().enumerate() {
            let eval = &mut evals[sec_idx][item_idx];
            if !eval.neural_applied || eval.turn_probs.is_empty() {
                continue;
            }
            let item_stems = item_tokens(item);
            let mut ranked: Vec<(usize, f32)> =
                eval.turn_probs.iter().map(|(&t, &p)| (t, p)).collect();
            ranked.sort_unstable_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

            let mut selected: Vec<usize> = ranked
                .iter()
                .filter(|&&(t, p)| {
                    p >= NEURAL_SALIENT_TURN_MIN
                        && (item.evidence.contains(&t)
                            || !item_stems.is_disjoint(&stems[t])
                            || p >= 0.45)
                })
                .take(MAX_SOURCE_TURNS)
                .map(|&(t, _)| t)
                .collect();

            if selected.is_empty() {
                if let Some(&(best_t, best_p)) = ranked.first() {
                    if best_p >= NEURAL_FALLBACK_TURN_MIN
                        && (item.evidence.contains(&best_t)
                            || !item_stems.is_disjoint(&stems[best_t]))
                    {
                        selected.push(best_t);
                    }
                }
            }

            if !selected.is_empty() {
                selected.sort_unstable();
                selected.dedup();
                eval.source_turns = selected;
            }
        }
    }

    evals
}

fn build_item_eval(
    item: &ParsedItem,
    utterances: &[Utterance],
    stems: &[HashSet<String>],
    ignore_chatter: bool,
    is_empty_stub: bool,
) -> ItemEval {
    if is_empty_stub {
        return ItemEval {
            is_housekeeping: false,
            candidates: Vec::new(),
            context: BTreeSet::new(),
            neural_applied: false,
            max_prob: 0.0,
            turn_probs: HashMap::new(),
            source_turns: Vec::new(),
        };
    }
    if ignore_chatter && noise::is_housekeeping_item(&item.text) {
        return ItemEval {
            is_housekeeping: true,
            candidates: Vec::new(),
            context: BTreeSet::new(),
            neural_applied: false,
            max_prob: 0.0,
            turn_probs: HashMap::new(),
            source_turns: Vec::new(),
        };
    }

    let tokens = item_tokens(item);
    let object = (item.role == SectionRole::Task)
        .then(|| extract::task_object_key(&item.text))
        .flatten();
    let overlap = |idx: usize| tokens.intersection(&stems[idx]).count();

    let citations: Vec<usize> = item
        .evidence
        .iter()
        .copied()
        .filter(|&i| i < utterances.len() && !utterances[i].text.trim().is_empty())
        .take(MAX_SOURCE_TURNS)
        .collect();

    let mut ranked: Vec<(usize, usize)> = (0..stems.len())
        .map(|i| (overlap(i), i))
        .filter(|&(score, _)| score > 0)
        .collect();
    ranked.sort_unstable_by_key(|&(score, i)| {
        let same_object = object.as_ref().is_some_and(|key| stems[i].contains(key));
        (std::cmp::Reverse((same_object, score)), i)
    });

    let best_overlap = citations
        .iter()
        .copied()
        .filter(|&i| overlap(i) > 0)
        .max_by_key(|&i| overlap(i))
        .or_else(|| ranked.first().map(|&(_, i)| i));

    let mut context: BTreeSet<usize> = citations.iter().copied().collect();
    if let Some(best) = best_overlap {
        if !utterances.is_empty() {
            context.extend(best.saturating_sub(1)..=(best + 1).min(utterances.len() - 1));
        }
    }
    let correction = best_overlap.and_then(|best| {
        ranked
            .iter()
            .filter_map(|&(_, j)| (j > best && reversal_signal(&utterances[j].text)).then_some(j))
            .max()
    });
    let later = best_overlap.and_then(|best| {
        ranked
            .iter()
            .find(|&&(score, j)| j > best && score >= 2)
            .map(|&(_, j)| j)
    });
    context.extend(correction);
    context.extend(later);
    context.extend(ranked.iter().take(4).map(|&(_, i)| i));

    let mut candidates: Vec<usize> = Vec::with_capacity(MAX_CANDIDATES_PER_ITEM);
    for &idx in &citations {
        if !candidates.contains(&idx) {
            candidates.push(idx);
        }
        if let Some(prev) = idx.checked_sub(1) {
            if !utterances[prev].text.trim().is_empty() && !candidates.contains(&prev) {
                candidates.push(prev);
            }
        }
    }
    for &(_, idx) in &ranked {
        if candidates.len() >= MAX_CANDIDATES_PER_ITEM {
            break;
        }
        if !candidates.contains(&idx) {
            candidates.push(idx);
        }
    }
    for &idx in &context {
        if candidates.len() >= MAX_CANDIDATES_PER_ITEM {
            break;
        }
        if !utterances[idx].text.trim().is_empty() && !candidates.contains(&idx) {
            candidates.push(idx);
        }
    }
    candidates.truncate(MAX_CANDIDATES_PER_ITEM);

    let mut heuristic: Vec<usize> = citations
        .iter()
        .copied()
        .filter(|&i| overlap(i) > 0)
        .collect();
    if heuristic.is_empty() {
        heuristic = ranked.iter().take(3).map(|&(_, i)| i).collect();
    } else {
        for &c in &citations {
            if !heuristic.contains(&c) && c.checked_sub(1).is_some_and(|p| heuristic.contains(&p)) {
                heuristic.push(c);
            }
        }
    }
    heuristic.sort_unstable();
    heuristic.dedup();
    heuristic.truncate(MAX_SOURCE_TURNS);

    ItemEval {
        is_housekeeping: false,
        candidates,
        context,
        neural_applied: false,
        max_prob: 0.0,
        turn_probs: HashMap::new(),
        source_turns: heuristic,
    }
}

fn item_tokens(item: &ParsedItem) -> HashSet<String> {
    if item.role == SectionRole::Decision {
        decision_topic(&item.text)
    } else {
        text::stem_set(&item.text)
    }
}

fn format_query(item: &ParsedItem) -> String {
    let Some(ref task) = item.task else {
        return item.text.clone();
    };
    let mut extras = Vec::new();
    if let Some(ref who) = task.assignee {
        extras.push(who.as_str());
    }
    if let Some(ref due) = task.deadline {
        extras.push(due.as_str());
    }
    if extras.is_empty() {
        item.text.clone()
    } else {
        format!("{} ({})", item.text, extras.join(", "))
    }
}
