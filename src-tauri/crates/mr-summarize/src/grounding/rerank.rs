use std::collections::{BTreeSet, HashMap, HashSet};

use crate::extract;
use crate::noise;
use crate::parse::{ParsedItem, ParsedSummary};
use crate::preset::{Preset, SectionRole};
use crate::text::{self, Transcript, Utterance};

use super::rules::{decision_topic, reversal_signal};
use super::PairScorer;

pub(super) const MAX_CANDIDATES_PER_ITEM: usize = 6;
pub(super) const MAX_SOURCE_TURNS: usize = 3;
const MAX_VERIFY_WINDOW_TURNS: usize = 8;
const MAX_VERIFY_WINDOW_CHARS: usize = 2600;
const NEURAL_SALIENT_TURN_MIN: f32 = 0.16;
const NEURAL_FALLBACK_TURN_MIN: f32 = 0.10;
pub(super) const NEURAL_ACTION_MIN_PROB: f32 = 0.14;
pub(super) const NEURAL_PLAIN_MIN_PROB: f32 = 0.10;

struct Bm25Index<'a> {
    df: HashMap<&'a str, usize>,
    doc_count: f64,
    avg_len: f64,
}

impl<'a> Bm25Index<'a> {
    fn build(stems: &'a [HashSet<String>]) -> Self {
        let mut df: HashMap<&'a str, usize> = HashMap::new();
        let mut total_len = 0usize;
        for doc in stems {
            total_len += doc.len();
            for stem in doc {
                *df.entry(stem.as_str()).or_insert(0) += 1;
            }
        }
        let doc_count = stems.len().max(1) as f64;
        let avg_len = (total_len as f64 / doc_count).max(1.0);
        Self {
            df,
            doc_count,
            avg_len,
        }
    }

    fn score(&self, query: &HashSet<String>, doc: &HashSet<String>) -> f64 {
        if query.is_empty() || doc.is_empty() {
            return 0.0;
        }
        let mut sum = 0.0;
        for stem in query {
            if doc.contains(stem) {
                let df = *self.df.get(stem.as_str()).unwrap_or(&1) as f64;
                sum += ((self.doc_count - df + 0.5) / (df + 0.5) + 1.0).ln();
            }
        }
        if sum == 0.0 {
            return 0.0;
        }
        let norm = (0.5 + 0.5 * (doc.len() as f64 / self.avg_len)).max(0.5);
        sum / norm
    }
}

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
    let bm25 = Bm25Index::build(stems);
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
                        &bm25,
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
                docs.entry(turn_idx)
                    .or_insert_with(|| format_turn_window_3(utterances, turn_idx));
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
            // Короткие междометия вроде «Ага.» и «Oh.» не должны заменять содержательную
            // опору пункта при ранжировании реранкером.
            if ranked
                .iter()
                .any(|&(t, _)| !is_short_backchannel_anchor(&utterances[t].text))
            {
                ranked.retain(|&(t, _)| !is_short_backchannel_anchor(&utterances[t].text));
            }

            // При 3-репликовом окне соседняя реплика наследует скор цели, поэтому
            // в якоря берём только реплики с цитатой модели или пересечением стемов.
            let mut selected: Vec<usize> = ranked
                .iter()
                .filter(|&&(t, p)| {
                    p >= NEURAL_SALIENT_TURN_MIN
                        && (item.evidence.contains(&t) || !item_stems.is_disjoint(&stems[t]))
                })
                .take(MAX_SOURCE_TURNS)
                .map(|&(t, _)| t)
                .collect();

            if selected.is_empty() {
                if let Some(&(best_t, best_p)) = ranked.first() {
                    if best_p >= NEURAL_FALLBACK_TURN_MIN
                        && (item.evidence.contains(&best_t)
                            || !item_stems.is_disjoint(&stems[best_t])
                            || best_p >= 0.45)
                    {
                        selected.push(best_t);
                    }
                }
            }

            if !selected.is_empty() {
                selected.sort_unstable();
                selected.dedup();
                selected.truncate(MAX_SOURCE_TURNS);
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
    bm25: &Bm25Index<'_>,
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

    let mut ranked: Vec<(f64, usize, usize)> = (0..stems.len())
        .filter_map(|i| {
            let hits = overlap(i);
            (hits > 0).then(|| (bm25.score(&tokens, &stems[i]), hits, i))
        })
        .collect();
    ranked.sort_unstable_by(|&(score_a, _, a), &(score_b, _, b)| {
        let obj_a = object.as_ref().is_some_and(|key| stems[a].contains(key));
        let obj_b = object.as_ref().is_some_and(|key| stems[b].contains(key));
        obj_b
            .cmp(&obj_a)
            .then_with(|| score_b.total_cmp(&score_a))
            .then_with(|| a.cmp(&b))
    });

    let best_overlap = citations
        .iter()
        .copied()
        .filter(|&i| overlap(i) > 0)
        .max_by(|&a, &b| {
            bm25.score(&tokens, &stems[a])
                .total_cmp(&bm25.score(&tokens, &stems[b]))
                .then_with(|| b.cmp(&a))
        })
        .or_else(|| ranked.first().map(|&(_, _, i)| i));

    let mut context: BTreeSet<usize> = citations.iter().copied().collect();
    if let Some(best) = best_overlap {
        if !utterances.is_empty() {
            context.extend(best.saturating_sub(1)..=(best + 1).min(utterances.len() - 1));
        }
    }
    let correction = best_overlap.and_then(|best| {
        ranked
            .iter()
            .filter_map(|&(_, _, j)| {
                (j > best
                    && (reversal_signal(&utterances[j].text)
                        || crate::cues::decision_rejected(&utterances[j].text)))
                .then_some(j)
            })
            .max()
    });
    let later = best_overlap.and_then(|best| {
        ranked
            .iter()
            .find(|&&(_, hits, j)| j > best && hits >= 2)
            .map(|&(_, _, j)| j)
    });
    context.extend(correction);
    context.extend(later);
    context.extend(ranked.iter().take(4).map(|&(_, _, i)| i));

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
    for &(_, _, idx) in &ranked {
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
        heuristic = ranked.iter().take(3).map(|&(_, _, i)| i).collect();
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

/// Собирает компактное окно смежных реплик (предложение + согласие / вопрос + ответ)
/// и возможную последующую отмену для точечной проверки спорного пункта.
pub(super) fn dialogue_window(
    eval: &ItemEval,
    item: &ParsedItem,
    utterances: &[Utterance],
) -> Vec<usize> {
    if utterances.is_empty() {
        return Vec::new();
    }
    let mut anchors: Vec<usize> = Vec::new();
    for &idx in eval
        .source_turns
        .iter()
        .chain(item.evidence.iter())
        .chain(eval.candidates.iter().take(2))
    {
        if idx < utterances.len()
            && !utterances[idx].text.trim().is_empty()
            && !anchors.contains(&idx)
        {
            anchors.push(idx);
        }
        if anchors.len() >= 3 {
            break;
        }
    }
    let mut picked: BTreeSet<usize> = BTreeSet::new();
    let mut chars = 0usize;
    let mut try_add = |idx: usize| -> bool {
        if idx >= utterances.len()
            || picked.contains(&idx)
            || picked.len() >= MAX_VERIFY_WINDOW_TURNS
        {
            return false;
        }
        let len = utterances[idx].text.trim().chars().count();
        if len == 0 || (chars > 0 && chars + len > MAX_VERIFY_WINDOW_CHARS) {
            return false;
        }
        chars += len;
        picked.insert(idx);
        true
    };
    for &a in &anchors {
        try_add(a);
    }
    for &a in &anchors {
        for delta in 1..=2usize {
            if let Some(prev) = a.checked_sub(delta) {
                try_add(prev);
            }
            if a + delta < utterances.len() {
                try_add(a + delta);
            }
        }
    }
    let max_anchor = anchors.iter().copied().max().unwrap_or(0);
    for &later in eval.context.range(max_anchor + 1..) {
        if reversal_signal(&utterances[later].text)
            || crate::cues::decision_rejected(&utterances[later].text)
        {
            try_add(later);
        }
    }
    if item.role == SectionRole::Decision {
        let q_stems = item_tokens(item);
        if !q_stems.is_empty() {
            for (later, u) in utterances.iter().enumerate().skip(max_anchor + 1) {
                let txt = &u.text;
                if (reversal_signal(txt) || crate::cues::decision_rejected(txt))
                    && q_stems.intersection(&text::stem_set(txt)).count() >= 2
                {
                    try_add(later);
                }
            }
        }
    }
    picked.into_iter().collect()
}

fn format_turn_window_3(utterances: &[Utterance], idx: usize) -> String {
    let start = idx.saturating_sub(1);
    let end = (idx + 2).min(utterances.len());
    let mut parts = Vec::with_capacity(3);
    for u in &utterances[start..end] {
        let txt = u.text.trim();
        if txt.is_empty() {
            continue;
        }
        let spk = u.speaker.trim();
        if spk.is_empty() {
            parts.push(txt.to_owned());
        } else {
            parts.push(format!("{spk}: {txt}"));
        }
    }
    parts.join(" ")
}

fn is_short_backchannel_anchor(raw: &str) -> bool {
    let words = raw.split_whitespace().count();
    let has_digit = raw.chars().any(|c| c.is_ascii_digit());
    if has_digit {
        return false;
    }
    // Однословные вставки и обрывки диаризации в 3-репликовом окне собирают скор соседей,
    // поэтому не должны вытеснять содержательные реплики из якорей.
    words <= 1 || (words <= 2 && (noise::is_pure_backchannel(raw) || noise::is_assent(raw)))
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
