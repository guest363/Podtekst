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
const MAX_VERIFY_WINDOW_TURNS: usize = 7;
const MAX_VERIFY_WINDOW_CHARS: usize = 1550;
const NEIGHBOR_RESERVE_CHARS: usize = 650;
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
    pub has_lexical_evidence: bool,
    pub date_time_turn: Option<usize>,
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
                    let allow_far = sec.role == SectionRole::Plain
                        && !matches!(sec.id.as_str(), "questions" | "open_topics");
                    build_item_eval(
                        item,
                        utterances,
                        stems,
                        &bm25,
                        preset.ignore_chatter,
                        is_empty_stub,
                        allow_far,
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

            if let Some(dt_idx) = eval.date_time_turn {
                if !selected.contains(&dt_idx) {
                    if selected.len() >= MAX_SOURCE_TURNS {
                        selected.pop();
                    }
                    selected.push(dt_idx);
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
    allow_far: bool,
) -> ItemEval {
    if is_empty_stub {
        return ItemEval {
            is_housekeeping: false,
            has_lexical_evidence: false,
            date_time_turn: None,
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
            has_lexical_evidence: false,
            date_time_turn: None,
            candidates: Vec::new(),
            context: BTreeSet::new(),
            neural_applied: false,
            max_prob: 0.0,
            turn_probs: HashMap::new(),
            source_turns: Vec::new(),
        };
    }

    let date_time_turn = super::rules::find_date_time_turn(&item.text, utterances);
    let tokens = item_tokens(item);
    let object = (item.role == SectionRole::Task)
        .then(|| extract::task_object_key(&item.text))
        .flatten();
    let overlap = |idx: usize| tokens.intersection(&stems[idx]).count();

    let mut citations: Vec<usize> = item
        .evidence
        .iter()
        .copied()
        .filter(|&i| i < utterances.len() && !utterances[i].text.trim().is_empty())
        .collect();
    if !allow_far {
        citations =
            text::prune_far_turn_cluster(citations, &item.text, |t| utterances[t].text.clone());
    }
    text::top_relevant_turns(&mut citations, &item.text, utterances, MAX_SOURCE_TURNS);

    // Опора - два совпадения или одно редкое (не чаще чем в четверти реплик): один общий стем
    // («нужн», «сдела») давал пункту без опоры окно из первых реплик и LLM-сверку вместо отбраковки.
    let is_evidence = |idx: usize| {
        overlap(idx) >= 2
            || stems[idx].intersection(&tokens).any(|stem| {
                let df = *bm25.df.get(stem.as_str()).unwrap_or(&1) as f64;
                df * 4.0 <= bm25.doc_count
            })
    };
    let mut ranked: Vec<(f64, usize, usize)> = (0..stems.len())
        .filter(|&i| is_evidence(i))
        .map(|i| (bm25.score(&tokens, &stems[i]), overlap(i), i))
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
    if let Some(dt_idx) = date_time_turn {
        context.extend(dt_idx.saturating_sub(1)..=(dt_idx + 1).min(utterances.len() - 1));
    }
    context.extend(ranked.iter().take(4).map(|&(_, _, i)| i));

    // Если модель уже указала подтверждённую стемами реплику, ограничиваемся 2 окнами для скорости CPU.
    let cited_with_overlap: Vec<usize> = citations
        .iter()
        .copied()
        .filter(|&i| overlap(i) > 0)
        .collect();
    let cand_cap = if cited_with_overlap.is_empty() {
        MAX_CANDIDATES_PER_ITEM
    } else if date_time_turn.is_some_and(|dt| !cited_with_overlap.contains(&dt)) {
        3
    } else {
        2
    };
    let mut candidates: Vec<usize> = Vec::with_capacity(cand_cap);
    if let Some(dt_idx) = date_time_turn {
        candidates.push(dt_idx);
    }
    for &idx in &cited_with_overlap {
        if candidates.len() >= cand_cap {
            break;
        }
        if !candidates.contains(&idx) {
            candidates.push(idx);
        }
    }
    for &idx in &citations {
        if candidates.len() >= cand_cap {
            break;
        }
        if !candidates.contains(&idx) {
            candidates.push(idx);
        }
        if cand_cap > 2 {
            if let Some(prev) = idx.checked_sub(1) {
                if !utterances[prev].text.trim().is_empty() && !candidates.contains(&prev) {
                    candidates.push(prev);
                }
            }
        }
    }
    for &(_, _, idx) in &ranked {
        if candidates.len() >= cand_cap {
            break;
        }
        if !candidates.contains(&idx) {
            candidates.push(idx);
        }
    }
    for &idx in &context {
        if candidates.len() >= cand_cap {
            break;
        }
        if !utterances[idx].text.trim().is_empty() && !candidates.contains(&idx) {
            candidates.push(idx);
        }
    }
    candidates.truncate(cand_cap);

    let mut heuristic: Vec<usize> = citations
        .iter()
        .copied()
        .filter(|&i| overlap(i) > 0)
        .collect();
    for &c in &citations {
        if crate::noise::is_assent(&utterances[c].text) {
            if let Some(prev) = c.checked_sub(1).filter(|&p| overlap(p) > 0) {
                if !heuristic.contains(&prev) {
                    heuristic.push(prev);
                }
                if !heuristic.contains(&c) {
                    heuristic.push(c);
                }
            }
        }
    }
    if heuristic.is_empty() {
        heuristic = ranked.iter().take(3).map(|&(_, _, i)| i).collect();
    } else {
        for &c in &citations {
            if !heuristic.contains(&c) && c.checked_sub(1).is_some_and(|p| heuristic.contains(&p)) {
                heuristic.push(c);
            }
        }
    }
    if let Some(dt_idx) = date_time_turn {
        if !heuristic.contains(&dt_idx) {
            heuristic.push(dt_idx);
        }
    }
    text::top_relevant_turns(&mut heuristic, &item.text, utterances, MAX_SOURCE_TURNS);

    let has_lexical_evidence = date_time_turn.is_some()
        || citations.iter().any(|&i| {
            overlap(i) > 0
                || (crate::noise::is_assent(&utterances[i].text)
                    && i.checked_sub(1).is_some_and(|p| overlap(p) > 0))
        })
        || !ranked.is_empty();

    ItemEval {
        is_housekeeping: false,
        has_lexical_evidence,
        date_time_turn,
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
// Cue - это начало слова, а не подстрока: иначе «обсудим», «история» и «заявка»
// принимаются за представление роли.
pub(super) fn role_cue(txt: &str) -> bool {
    let norm = text::normalize(txt);
    [
        "суд",
        "истец",
        "истиц",
        "истц",
        "ответчик",
        "ответчиц",
        "заявител",
        "юрист",
        "представител",
        "plaintiff",
        "defendant",
        "court",
        "меня зовут",
    ]
    .iter()
    .any(|cue| text::stem_hit(&norm, cue))
}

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
    // Без якорей окно пустое: иначе запасной max_anchor = 0 выдавал пункту без опоры реплики 1–3,
    // и защита «пустое окно - отбросить» не срабатывала.
    if anchors.is_empty() {
        return Vec::new();
    }
    let compact_plain = item.role == SectionRole::Plain
        && eval.neural_applied
        && eval.max_prob >= 0.55
        && !role_cue(&item.text)
        && !anchors.iter().any(|&a| role_cue(&utterances[a].text));
    let win_turn_cap = if compact_plain {
        4
    } else {
        MAX_VERIFY_WINDOW_TURNS
    };
    let win_char_cap = if compact_plain {
        900
    } else {
        MAX_VERIFY_WINDOW_CHARS
    };
    let mut picked: BTreeSet<usize> = BTreeSet::new();
    let mut chars = 0usize;
    let try_add =
        |idx: usize, limit: usize, picked: &mut BTreeSet<usize>, chars: &mut usize| -> bool {
            if idx >= utterances.len() || picked.contains(&idx) || picked.len() >= win_turn_cap {
                return false;
            }
            let len = utterances[idx].text.trim().chars().count();
            if len == 0 || (*chars > 0 && *chars + len > limit) {
                return false;
            }
            *chars += len;
            picked.insert(idx);
            true
        };
    for &a in &anchors {
        try_add(a, win_char_cap, &mut picked, &mut chars);
    }
    // Резервируем место для границ (max_a + 1..=3 и min_a - 1) раньше внутренних соседей,
    // чтобы длинные многоякорные окна не отрезали поправку или уточнение сразу после якорей.
    let neighbor_limit = win_char_cap.max(chars.saturating_add(NEIGHBOR_RESERVE_CHARS));
    let min_anchor = anchors.iter().copied().min();
    let max_anchor = anchors.iter().copied().max().unwrap_or(0);
    if max_anchor + 1 < utterances.len() {
        try_add(max_anchor + 1, neighbor_limit, &mut picked, &mut chars);
    }
    if max_anchor + 2 < utterances.len() {
        try_add(max_anchor + 2, neighbor_limit, &mut picked, &mut chars);
    }
    if let Some(prev) = min_anchor.and_then(|m| m.checked_sub(1)) {
        try_add(prev, neighbor_limit, &mut picked, &mut chars);
    }
    if let Some(prev_max) = max_anchor.checked_sub(1) {
        try_add(prev_max, neighbor_limit, &mut picked, &mut chars);
    }
    if max_anchor + 3 < utterances.len() {
        try_add(max_anchor + 3, neighbor_limit, &mut picked, &mut chars);
    }
    let has_role_context = (!compact_plain && item.role == SectionRole::Plain)
        || role_cue(&item.text)
        || picked.iter().any(|&p| role_cue(&utterances[p].text));
    if item.role == SectionRole::Plain && !compact_plain {
        // Короткие возражения сразу после основного якоря Кратко не должны теряться на пороге лимита.
        if let Some(&first_a) = anchors.first() {
            let rebuttal_chars = neighbor_limit.saturating_add(500);
            for offset in 1..=4 {
                let next = first_a + offset;
                if next < utterances.len() && !picked.contains(&next) {
                    let len = utterances[next].text.trim().chars().count();
                    if len > 0
                        && picked.len() < MAX_VERIFY_WINDOW_TURNS + 2
                        && chars + len <= rebuttal_chars
                    {
                        chars += len;
                        picked.insert(next);
                    }
                }
            }
        }
    }
    if has_role_context {
        // Для атрибуции ролей добавляем <= 1 самую раннюю ролевую реплику спикера
        // (до якоря, а при отсутствии — среди первых 60 реплик встречи).
        let mut added_intro = false;
        let scan_end = utterances.len().min(60);
        'intro: for &a in &anchors {
            let spk = utterances[a].speaker.trim();
            if spk.is_empty() || text::normalize(spk) == "я" {
                continue;
            }
            if picked
                .iter()
                .any(|&p| utterances[p].speaker.trim() == spk && role_cue(&utterances[p].text))
            {
                continue;
            }
            let role_idx = utterances
                .iter()
                .enumerate()
                .take(a)
                .find(|&(idx, u)| {
                    !picked.contains(&idx) && u.speaker.trim() == spk && role_cue(&u.text)
                })
                .or_else(|| {
                    utterances
                        .iter()
                        .enumerate()
                        .take(scan_end)
                        .find(|&(idx, u)| {
                            !picked.contains(&idx) && u.speaker.trim() == spk && role_cue(&u.text)
                        })
                })
                .map(|(idx, _)| idx);
            let intro_idx = role_idx.or_else(|| {
                if item.role != SectionRole::Plain
                    || a <= 10
                    || picked
                        .iter()
                        .any(|&p| p < a && utterances[p].speaker.trim() == spk)
                {
                    return None;
                }
                utterances
                    .iter()
                    .enumerate()
                    .take(a)
                    .find(|&(idx, u)| {
                        !picked.contains(&idx)
                            && u.speaker.trim() == spk
                            && u.text.trim().chars().count() >= 40
                    })
                    .map(|(idx, _)| idx)
            });
            if let Some(idx) = intro_idx {
                let len = utterances[idx].text.trim().chars().count();
                let limit_turns = if role_idx.is_some() {
                    MAX_VERIFY_WINDOW_TURNS + 1
                } else {
                    MAX_VERIFY_WINDOW_TURNS
                };
                if len > 0
                    && !picked.contains(&idx)
                    && picked.len() < limit_turns
                    && chars + len <= neighbor_limit
                {
                    chars += len;
                    picked.insert(idx);
                    added_intro = true;
                    break 'intro;
                }
            }
        }
        if !added_intro {
            if let Some(min_a) = min_anchor {
                let anchor_speakers: HashSet<&str> = anchors
                    .iter()
                    .filter_map(|&idx| utterances.get(idx).map(|u| u.speaker.trim()))
                    .filter(|s| !s.is_empty())
                    .collect();
                if let Some(mid_idx) = ((min_a + 1)..max_anchor).find(|&idx| {
                    !picked.contains(&idx)
                        && utterances.get(idx).is_some_and(|u| {
                            anchor_speakers.contains(u.speaker.trim()) && role_cue(&u.text)
                        })
                }) {
                    try_add(mid_idx, neighbor_limit, &mut picked, &mut chars);
                }
            }
        }
    }
    for &a in &anchors {
        if let Some(prev) = a.checked_sub(1) {
            try_add(prev, neighbor_limit, &mut picked, &mut chars);
        }
        if a + 1 < utterances.len() {
            try_add(a + 1, neighbor_limit, &mut picked, &mut chars);
        }
    }
    for &a in &anchors {
        if a + 2 < utterances.len() {
            try_add(a + 2, neighbor_limit, &mut picked, &mut chars);
        }
        if let Some(prev) = a.checked_sub(2) {
            try_add(prev, neighbor_limit, &mut picked, &mut chars);
        }
    }
    for &later in eval.context.range(max_anchor + 1..) {
        if reversal_signal(&utterances[later].text)
            || crate::cues::decision_rejected(&utterances[later].text)
            || (item.role == SectionRole::Task
                && crate::cues::task_negated(&utterances[later].text))
        {
            try_add(later, neighbor_limit, &mut picked, &mut chars);
        }
    }
    let mut q_stems = item_tokens(item);
    for &a in &anchors {
        if let Some(u) = utterances.get(a) {
            q_stems.extend(text::stem_set(&u.text));
        }
    }
    let is_correction_or_override = |txt: &str| {
        let norm = text::normalize(txt);
        reversal_signal(txt)
            || crate::cues::decision_rejected(txt)
            || super::rules::status_quo_revert(txt)
            || (item.role == SectionRole::Task
                && (crate::cues::task_negated(txt) || extract::has_self_takeover(txt)))
            || [
                "с другой стороны",
                "пока не",
                "только если",
                "если я",
                "все на",
                "давай сделаем",
                "давайте сделаем",
                "не могу",
                "instead",
                "however",
                "unless",
                "не будем",
                "отпадает",
                "убираем",
                "не берем",
            ]
            .iter()
            .any(|m| text::contains_phrase_normalized(&norm, m))
            || norm.split_whitespace().any(|w| {
                matches!(w, "но" | "против" | "вместо" | "вероятность" | "риск")
                    || w.starts_with("услови")
                    || w.starts_with("ошибк")
                    || w.starts_with("отказ")
                    || w.starts_with("отмен")
                    || w.starts_with("пометк")
            })
    };
    if !q_stems.is_empty() {
        let cancel_chars = neighbor_limit.saturating_add(400);
        let add_override = |idx: usize, picked: &mut BTreeSet<usize>, chars: &mut usize| -> bool {
            let len = utterances[idx].text.trim().chars().count();
            if len > 0
                && !picked.contains(&idx)
                && picked.len() < MAX_VERIFY_WINDOW_TURNS + 2
                && *chars + len <= cancel_chars
            {
                *chars += len;
                picked.insert(idx);
                true
            } else {
                false
            }
        };
        // Ловим явную отмену или отказ вплотную перед якорями без захвата общих «но/если».
        let mut back_added = 0usize;
        'back: for &a in &anchors {
            for prev in (a.saturating_sub(4)..a).rev() {
                if back_added >= 4 {
                    break 'back;
                }
                let txt = &utterances[prev].text;
                let has_strong_cancel = reversal_signal(txt)
                    || crate::cues::decision_rejected(txt)
                    || (item.role == SectionRole::Task && crate::cues::task_negated(txt));
                if !has_strong_cancel {
                    continue;
                }
                let has_topic = text::stem_set(txt)
                    .intersection(&q_stems)
                    .any(|s| s.chars().count() >= 4);
                if has_topic && add_override(prev, &mut picked, &mut chars) {
                    back_added += 1;
                }
            }
        }
        for (later, u) in utterances.iter().enumerate().skip(max_anchor + 1) {
            let txt = &u.text;
            if matches!(item.role, SectionRole::Task | SectionRole::Decision)
                && later <= max_anchor + 4
                && extract::has_self_takeover(txt)
            {
                if let Some(prev) = later.checked_sub(1) {
                    if prev > max_anchor {
                        add_override(prev, &mut picked, &mut chars);
                    }
                }
                add_override(later, &mut picked, &mut chars);
                continue;
            }
            let in_near_window = later <= max_anchor + 14;
            if !in_near_window && !matches!(item.role, SectionRole::Decision | SectionRole::Task) {
                break;
            }
            if !is_correction_or_override(txt) {
                continue;
            }
            let t_stems = text::stem_set(txt);
            let hits = q_stems.intersection(&t_stems).count();
            let shared_long_stem = in_near_window
                && q_stems
                    .intersection(&t_stems)
                    .any(|s| s.chars().count() >= 4);
            if hits >= 2 || shared_long_stem {
                add_override(later, &mut picked, &mut chars);
            }
        }
    }
    picked.into_iter().collect()
}

fn format_turn_window_3(utterances: &[Utterance], idx: usize) -> String {
    // Целевая реплика идёт первой, чтобы длинная соседняя реплика не вытеснила её при правом усечении 512 токенов BGE.
    let mut order = Vec::with_capacity(3);
    order.push(idx);
    if let Some(prev) = idx.checked_sub(1) {
        order.push(prev);
    }
    if idx + 1 < utterances.len() {
        order.push(idx + 1);
    }
    let mut parts = Vec::with_capacity(3);
    for i in order {
        let u = &utterances[i];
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

/// Локальный BM25-поиск наиболее релевантных реплик стенограммы по запросу.
pub fn rank_relevant_turns(transcript: &Transcript, query: &str, limit: usize) -> Vec<usize> {
    if limit == 0 || transcript.utterances.is_empty() {
        return Vec::new();
    }
    let query_stems = text::stem_set(query);
    let query_nums = super::rules::numeric_tokens(query);
    if query_stems.is_empty() && query_nums.is_empty() {
        return Vec::new();
    }
    let doc_stems: Vec<HashSet<String>> = transcript
        .utterances
        .iter()
        .map(|u| text::stem_set(&u.text))
        .collect();
    let bm25 = Bm25Index::build(&doc_stems);
    let mut scored: Vec<(usize, f64)> = transcript
        .utterances
        .iter()
        .enumerate()
        .filter_map(|(idx, u)| {
            let base = bm25.score(&query_stems, &doc_stems[idx]);
            let num_bonus = if !query_nums.is_empty()
                && super::rules::numeric_tokens(&u.text)
                    .intersection(&query_nums)
                    .next()
                    .is_some()
            {
                1.5
            } else {
                0.0
            };
            let total = base + num_bonus;
            (total > 0.0).then_some((idx, total))
        })
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored.into_iter().take(limit).map(|(idx, _)| idx).collect()
}

#[cfg(test)]
mod rank_tests {
    use super::*;

    #[test]
    fn rank_relevant_turns_prefers_matching_topic_and_numbers() {
        let t = Transcript {
            utterances: vec![
                Utterance {
                    start: 0.0,
                    end: 1.0,
                    speaker: "Анна".into(),
                    text: "Обсудили расписание встреч на месяц.".into(),
                },
                Utterance {
                    start: 1.0,
                    end: 2.0,
                    speaker: "Борис".into(),
                    text: "Лимит бюджета утвердили на уровне 512 тысяч.".into(),
                },
                Utterance {
                    start: 2.0,
                    end: 3.0,
                    speaker: "Вера".into(),
                    text: "Утвердили бюджет и лимит расходов.".into(),
                },
            ],
        };
        let ranked = rank_relevant_turns(&t, "Какой лимит бюджета 512?", 2);
        assert_eq!(ranked[0], 1);
        assert_eq!(ranked.len(), 2);
    }
}
