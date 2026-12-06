use std::sync::OnceLock;

use regex::Regex;

use crate::artifact::{DeadlineSource, Warning};
use crate::text::{normalize, Utterance};

#[derive(Debug, Clone, PartialEq)]
pub struct DeadlineMatch {
    pub phrase: String,
    pub utterance_index: usize,
    pub start: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeadlineOutcome {
    pub deadline: Option<String>,
    pub source: DeadlineSource,
    pub warning: Option<Warning>,
}

pub fn find(utterances: &[Utterance], indices: &[usize]) -> Option<DeadlineMatch> {
    let mut best: Option<(usize, usize, usize, DeadlineMatch)> = None;
    for (rank, index) in indices.iter().enumerate() {
        let Some(utterance) = utterances.get(*index) else {
            continue;
        };
        for (start, len, end) in matches_in(&utterance.text) {
            let better = best
                .as_ref()
                .is_none_or(|(best_rank, best_start, best_len, _)| {
                    rank < *best_rank
                        || (rank == *best_rank
                            && (start < *best_start || (start == *best_start && len > *best_len)))
                });
            if better {
                best = Some((
                    rank,
                    start,
                    len,
                    DeadlineMatch {
                        phrase: utterance.text[start..end].to_owned(),
                        utterance_index: *index,
                        start: utterance.start,
                    },
                ));
            }
        }
    }
    best.map(|(_, _, _, m)| m)
}

pub fn find_in_text(text: &str) -> Option<DeadlineMatch> {
    matches_in(text)
        .into_iter()
        .next()
        .map(|(s, _, e)| DeadlineMatch {
            phrase: text[s..e].to_owned(),
            utterance_index: 0,
            start: 0.0,
        })
}

fn matches_in(text: &str) -> Vec<(usize, usize, usize)> {
    let mut found = Vec::new();
    for pattern in patterns() {
        for m in pattern.find_iter(text) {
            if m.start() == m.end()
                || preceded_by_document_date_prep(text, m.start())
                || inside_compound_identifier(text, m.start(), m.end())
            {
                continue;
            }
            found.push((m.start(), m.end() - m.start(), m.end()));
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
    found
}

fn inside_compound_identifier(text: &str, start: usize, end: usize) -> bool {
    let prev = text[..start].chars().next_back();
    let next = text[end..].chars().next();
    matches!(prev, Some('-' | '/' | '.' | '№')) || matches!(next, Some('-' | '/'))
}

fn preceded_by_document_date_prep(text: &str, start: usize) -> bool {
    let prefix = &text[..start];
    let trimmed = prefix.trim_end();
    if trimmed.len() == prefix.len() {
        return false;
    }
    trimmed
        .rsplit(|c: char| !c.is_alphanumeric())
        .next()
        .is_some_and(|word| word.to_lowercase() == "от")
}

pub(crate) fn is_document_date_in_text(text: &str, phrase: &str) -> bool {
    let needle = phrase.trim();
    if needle.is_empty() {
        return false;
    }
    let lower_text = text.to_lowercase();
    let lower_needle = needle.to_lowercase();
    let mut matched = false;
    let mut offset = 0;
    while let Some(rel) = lower_text[offset..].find(&lower_needle) {
        matched = true;
        let start = offset + rel;
        let end = start + lower_needle.len();
        if !preceded_by_document_date_prep(&lower_text, start)
            && !inside_compound_identifier(&lower_text, start, end)
        {
            return false;
        }
        offset = end;
    }
    matched
}

fn patterns() -> &'static [Regex] {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        // В речи день чаще порядковым словом («до первого октября»), а не цифрой.
        let endings = "ого|его|ому|ему|ое|ые|ый|ий|ом|ем|ым|им|ой|ую|а|я|у|ю|е|ы";
        let ones = format!(
            "(?:перв|втор|четверт|четвёрт|пят|шест|седьм|восьм|девят|десят|одиннадцат|двенадцат|тринадцат|четырнадцат|пятнадцат|шестнадцат|семнадцат|восемнадцат|девятнадцат)(?:{endings})?|трет(?:ь(?:его|ему|ем|е|и|ю)|[ауеь]?)"
        );
        let day = format!(
            "(?:{ones}|(?:двадцат|тридцат)(?:{endings})?(?:ь|и)?(?:\\s+{ones})?)"
        );
        let ordinal_date = format!(r"\b(?:(?:до|к|ко|на|с|по)\s+)?{day}\s+(января|февраля|марта|апреля|мая|июня|июля|августа|сентября|октября|ноября|декабря)(?:\s+\d{{4}}(?:\s*(?:года|г\.?))?)?\b");
        [
            r"\b(?:раз\s+в\s+неделю\s+)?по\s+(понедельникам|вторникам|средам|четвергам|пятницам|субботам|воскресеньям)\b",
            r"\b(до|к|ко|в|во|на)\s+(?:(?:утр[ау]|вечер[ау]|конц[ау])\s+)?(?:(?:эт(?:у|ой|ом)|следующ(?:ую|ей|ем)|ближайш(?:ую|ей|ем)|текущ(?:ую|ей|ем))\s+)?(понедельник[ауе]?|вторник[ауе]?|сред[ауые]|четверг[ауе]?|пятниц[ауые]|суббот[ауые]|воскресень[еяю])\b",
            r"\b(by|before|on|until|till)\s+(monday|tuesday|wednesday|thursday|friday|saturday|sunday)\b",
            r"\b(сегодня|завтра|послезавтра|на этой неделе|на следующей неделе|в (?:первой|второй) половине дня(?:\s+(?:сегодня|завтра|послезавтра|(?:в|во)\s+(?:понедельник|вторник|среду|четверг|пятницу|субботу|воскресенье)))?|ближе к (?:утру|обеду|вечеру)|(?:до|к)\s+конц[ау]\s+(?:(?:этой|следующей)\s+)?(недели|месяца|квартала|года)|в конце (недели|месяца)|(?:до|к)\s+следующ(?:его|ей|ему)\s+(?:заседани[яю]|встреч[ие]|сесси[ию]|спринт[ау])|через\s+(?:\d+|пару)\s+(день|дня|дней|неделю|недели|недель|месяц|месяца|месяцев))\b",
            r"\b(today|tomorrow|tonight|this week|next week|next month|next quarter|by the end of (the )?(week|month|quarter|year)|in\s+\d+\s+(day|days|week|weeks|month|months))\b",
            r"\bза\s+(?:пару\s+|\d+\s+)?(день|дня|дней|неделю|недели|недель|месяц|месяца|месяцев)\s+до\b",
            // Только дата: «1.5»/«2.5» — десятичные числа и версии, а не срок.
            // Полная дата — с годом; без года день должен быть > 12 (иначе
            // не отличить от дроби) или стоять после предлога срока.
            r"\b(0?[1-9]|[12]\d|3[01])[./-](0?[1-9]|1[0-2])[./-](\d{2}|\d{4})\b",
            r"\b(1[3-9]|2\d|3[01])[./-](0?[1-9]|1[0-2])\b",
            r"\b(до|к|ко|на)\s+(0?[1-9]|[12]\d|3[01])[./-](0[1-9]|1[0-2])\b",
            r"\b\d{1,2}\s+(января|февраля|марта|апреля|мая|июня|июля|августа|сентября|октября|ноября|декабря)(?:\s+\d{4}(?:\s*(?:года|г\.?))?)?(?:,?\s*(?:в|на)\s+\d{1,2}(?:[:.]\d{2}|\s*час(?:а|ов)?(?:\s*\d{1,2}\s*минут)?))?\b",
            r"\b\d{1,2}(st|nd|rd|th)?\s+(of\s+)?(january|february|march|april|may|june|july|august|september|october|november|december)\b",
            ordinal_date.as_str(),
            r"\b(январь|февраль|март|апрель|май|июнь|июль|август|сентябрь|октябрь|ноябрь|декабрь)\s+\d{4}\b",
            r"\b(?:в|до|к)\s+(?:(?:начал[еу]|середин[еы]|конц[еу])\s+)?(январ[еяю]|феврал[еяю]|март[еау]|апрел[еяю]|ма[еяю]|июн[еяю]|июл[еяю]|август[еау]|сентябр[еяю]|октябр[еяю]|ноябр[еяю]|декабр[еяю])\b",
            r"\b(january|february|march|april|may|june|july|august|september|october|november|december)\s+\d{1,2}(st|nd|rd|th)?(,?\s*\d{4})?\b",
            r"\b(до|к)\s+\d{1,2}[:.]\d{2}\b",
            r"\b(до конца (квартала|года)|в (первом|втором|третьем|четв[её]ртом) квартале|(?:к|до|в)\s+Q[1-4])\b",
            r"\b(end of (the )?(quarter|year)|in (the )?(first|second|third|fourth) quarter|(?:by|before|in|until)\s+Q[1-4])\b",
        ]
        .iter()
        .map(|p| Regex::new(&format!("(?i){p}")).expect("deadline regex"))
        .collect()
    })
}

pub(crate) fn is_temporal_deadline(raw: &str) -> bool {
    let norm = normalize(raw);
    if norm.is_empty() || is_filler_deadline(&norm) {
        return false;
    }
    const COND_PREFIXES: &[&str] = &[
        "если ",
        "когда ",
        "при условии",
        "после того как",
        "пока ",
        "if ",
        "when ",
        "unless ",
    ];
    if COND_PREFIXES.iter().any(|p| norm.starts_with(p)) {
        return false;
    }
    find_in_text(raw).is_some()
}

/// Отсекает размытые наречия времени («сейчас», «потом», «скоро»), которые модель
/// нередко подставляет в срок задачи вместо фактической даты или дня недели.
pub(crate) fn is_filler_deadline(raw: &str) -> bool {
    matches!(
        normalize(raw).as_str(),
        "сейчас"
            | "прямо сейчас"
            | "тут"
            | "здесь"
            | "там"
            | "теперь"
            | "уже"
            | "потом"
            | "позже"
            | "попозже"
            | "скоро"
            | "тогда"
            | "сразу"
            | "в ближайшее время"
            | "now"
            | "right now"
            | "later"
            | "soon"
            | "here"
            | "there"
            | "asap"
    )
}

pub fn reconcile(model: Option<&str>, extracted: Option<&DeadlineMatch>) -> DeadlineOutcome {
    match (model, extracted) {
        (Some(model), Some(found)) => {
            if normalize(model) == normalize(&found.phrase) {
                DeadlineOutcome {
                    deadline: Some(model.to_owned()),
                    source: DeadlineSource::Extracted,
                    warning: None,
                }
            } else {
                DeadlineOutcome {
                    deadline: Some(found.phrase.clone()),
                    source: DeadlineSource::Extracted,
                    warning: Some(Warning::DeadlineRecovered),
                }
            }
        }
        (None, Some(found)) => DeadlineOutcome {
            deadline: Some(found.phrase.clone()),
            source: DeadlineSource::Extracted,
            warning: Some(Warning::DeadlineRecovered),
        },
        (Some(model), None) => {
            let placeholder = model.trim().is_empty() || is_absent_deadline(model);
            DeadlineOutcome {
                deadline: None,
                source: DeadlineSource::Model,
                warning: (!placeholder).then_some(Warning::DeadlineNotStated),
            }
        }
        (None, None) => DeadlineOutcome {
            deadline: None,
            source: DeadlineSource::Model,
            warning: None,
        },
    }
}

pub(crate) fn is_absent_deadline(val: &str) -> bool {
    matches!(
        normalize(val).as_str(),
        "срок не назван" | "не назван" | "нет" | "null" | "no deadline" | "not stated" | "none"
    )
}

fn temporal_stems(phrase: &str) -> std::collections::HashSet<String> {
    const PREPS: &[&str] = &[
        "до",
        "на",
        "по",
        "ко",
        "за",
        "через",
        "при",
        "под",
        "после",
        "около",
        "by",
        "before",
        "on",
        "until",
        "till",
        "in",
        "of",
        "the",
        "end",
    ];
    normalize(phrase)
        .split_whitespace()
        .filter(|t| t.chars().count() >= 3 && !PREPS.contains(t))
        .map(crate::text::stem_token)
        .collect()
}

fn topical_turns_in_scope(
    task_text: &str,
    turns: &[usize],
    utterances: &[Utterance],
) -> Vec<usize> {
    let item_stems = crate::text::stem_set(task_text);
    if item_stems.is_empty() || turns.len() <= 1 {
        return turns.to_vec();
    }
    let scored: Vec<(usize, usize, usize)> = turns
        .iter()
        .copied()
        .map(|idx| {
            utterances
                .get(idx)
                .map(|u| {
                    let stems = crate::text::stem_set(&u.text);
                    let overlap = item_stems.intersection(&stems).count();
                    (idx, overlap, stems.len())
                })
                .unwrap_or((idx, 0, 0))
        })
        .collect();
    let Some(&(best_turn, best_overlap, _)) = scored
        .iter()
        .filter(|(_, ov, _)| *ov > 0)
        .max_by(|(a_idx, a_ov, _), (b_idx, b_ov, _)| a_ov.cmp(b_ov).then_with(|| b_idx.cmp(a_idx)))
    else {
        return turns.to_vec();
    };
    let mut filtered: Vec<(usize, usize)> = scored
        .into_iter()
        .filter(|&(idx, ov, len)| {
            !(idx + 4 < best_turn && ov * 2 < best_overlap)
                && (ov > 0 || (idx > best_turn && len <= 4))
        })
        .map(|(idx, ov, _)| (idx, ov))
        .collect();
    filtered.sort_by(|(a_idx, a_ov), (b_idx, b_ov)| b_ov.cmp(a_ov).then_with(|| a_idx.cmp(b_idx)));
    if filtered.is_empty() {
        vec![best_turn]
    } else {
        filtered.into_iter().map(|(idx, _)| idx).collect()
    }
}

fn expanded_local_turns(
    source_turns: &[usize],
    window_turns: &[usize],
    utterances_len: usize,
) -> Vec<usize> {
    if utterances_len == 0 {
        return Vec::new();
    }
    if source_turns.is_empty() {
        return window_turns
            .iter()
            .copied()
            .filter(|&idx| idx < utterances_len)
            .collect();
    }
    let mut set = std::collections::BTreeSet::new();
    for &t in source_turns {
        let hi = (t + 3).min(utterances_len - 1);
        for n in t.saturating_sub(3)..=hi {
            set.insert(n);
        }
    }
    for &w in window_turns {
        if w < utterances_len && source_turns.iter().any(|&t| t.abs_diff(w) <= 3) {
            set.insert(w);
        }
    }
    let mut ordered: Vec<usize> = set.into_iter().collect();
    ordered.sort_by_key(|&idx| {
        let dist = source_turns
            .iter()
            .map(|&t| t.abs_diff(idx))
            .min()
            .unwrap_or(usize::MAX);
        (dist, idx)
    });
    ordered
}

fn neighbor_relates_to_task(
    idx: usize,
    due_phrase: &str,
    task_text: &str,
    context_stems: &std::collections::HashSet<String>,
    source_turns: &[usize],
    utterances: &[Utterance],
) -> bool {
    if source_turns.contains(&idx) {
        return true;
    }
    let Some(u) = utterances.get(idx) else {
        return false;
    };
    let stripped = u.text.replacen(due_phrase, " ", 1);
    let due_stems = temporal_stems(due_phrase);
    let non_verb_stems: std::collections::HashSet<String> = normalize(&stripped)
        .split_whitespace()
        .filter(|w| {
            w.chars().count() >= 4
                && !crate::text::is_stopword(w)
                && !crate::cues::action_verb(w)
                && !crate::cues::finite_action(w)
                && !w.ends_with("ть")
                && !w.ends_with("ться")
        })
        .map(crate::text::stem_token)
        .filter(|s| !due_stems.contains(s))
        .collect();
    if non_verb_stems.is_empty() || !non_verb_stems.is_disjoint(context_stems) {
        return true;
    }
    let turn_obj = crate::extract::task_object_key(&stripped);
    let task_obj = crate::extract::task_object_key(task_text);
    source_turns.contains(&(idx + 1))
        && (turn_obj.is_none() || turn_obj == task_obj)
        && utterances.get(idx + 1).is_some_and(|next| {
            next.speaker != u.speaker && next.text.split_whitespace().count() <= 7
        })
}

fn confirm_candidate_in_turns(
    raw: &str,
    turns: &[usize],
    task_text: &str,
    context_stems: &std::collections::HashSet<String>,
    source_turns: &[usize],
    utterances: &[Utterance],
) -> Option<(DeadlineOutcome, usize)> {
    let clean = raw.trim().trim_matches(['*', '"', '«', '»', '.']).trim();
    if clean.is_empty() || is_absent_deadline(clean) || is_filler_deadline(clean) {
        return None;
    }
    let norm_due = normalize(clean);
    if !norm_due.is_empty() && is_temporal_deadline(clean) {
        for &idx in turns {
            let Some(u) = utterances.get(idx) else {
                continue;
            };
            let norm_txt = normalize(&u.text);
            if crate::text::contains_phrase_normalized(&norm_txt, &norm_due)
                && !is_document_date_in_text(&u.text, clean)
                && neighbor_relates_to_task(
                    idx,
                    clean,
                    task_text,
                    context_stems,
                    source_turns,
                    utterances,
                )
            {
                return Some((
                    DeadlineOutcome {
                        deadline: Some(clean.to_owned()),
                        source: DeadlineSource::Extracted,
                        warning: None,
                    },
                    idx,
                ));
            }
        }
    }
    let cand_stems = temporal_stems(clean);
    if cand_stems.is_empty() {
        return None;
    }
    for &idx in turns {
        let Some(u) = utterances.get(idx) else {
            continue;
        };
        if let Some(found) = find(utterances, &[idx]) {
            if !cand_stems.is_disjoint(&temporal_stems(&found.phrase))
                && crate::grounding::numbers_supported_with_speakers(clean, &u.text, &[])
                && neighbor_relates_to_task(
                    idx,
                    &found.phrase,
                    task_text,
                    context_stems,
                    source_turns,
                    utterances,
                )
            {
                return Some((reconcile(Some(clean), Some(&found)), idx));
            }
        }
    }
    None
}

/// Согласие исполнителя часто звучит отдельно от реплики со сроком, поэтому до сброса
/// модельного срока в `None` учитывается локальная окрестность опорных реплик.
pub fn reconcile_in_window(
    model_candidates: &[Option<&str>],
    task_text: &str,
    utterances: &[Utterance],
    source_turns: &[usize],
    window_turns: &[usize],
) -> (DeadlineOutcome, Option<usize>) {
    let mut base_turns: Vec<usize> = source_turns.to_vec();
    for pair in source_turns.windows(2) {
        if pair[1] == pair[0] + 2 && pair[0] + 1 < utterances.len() {
            base_turns.push(pair[0] + 1);
        }
    }
    base_turns.sort_unstable();
    base_turns.dedup();
    let narrow: Vec<usize> = topical_turns_in_scope(task_text, &base_turns, utterances)
        .into_iter()
        .filter(|&idx| idx < utterances.len() && !utterances[idx].text.trim().is_empty())
        .collect();
    let expanded: Vec<usize> = expanded_local_turns(source_turns, window_turns, utterances.len())
        .into_iter()
        .filter(|&idx| !utterances[idx].text.trim().is_empty())
        .collect();
    let mut context_stems = crate::text::stem_set(task_text);
    for &t in source_turns {
        if let Some(u) = utterances.get(t) {
            context_stems.extend(crate::text::stem_set(&u.text));
        }
    }

    let mut first_explicit: Option<&str> = None;
    for cand in model_candidates.iter().flatten() {
        let clean = cand.trim().trim_matches(['*', '"', '«', '»', '.']).trim();
        if clean.is_empty() || is_absent_deadline(clean) {
            continue;
        }
        first_explicit.get_or_insert(clean);
        let mut cand_stems = context_stems.clone();
        for d_stem in temporal_stems(clean) {
            cand_stems.remove(&d_stem);
        }
        if let Some((out, turn)) = confirm_candidate_in_turns(
            clean,
            &narrow,
            task_text,
            &cand_stems,
            source_turns,
            utterances,
        )
        .or_else(|| {
            confirm_candidate_in_turns(
                clean,
                &expanded,
                task_text,
                &cand_stems,
                source_turns,
                utterances,
            )
        }) {
            return (out, Some(turn));
        }
    }

    if let Some(in_text) = find_in_text(task_text) {
        let mut text_stems = context_stems.clone();
        for d_stem in temporal_stems(&in_text.phrase) {
            text_stems.remove(&d_stem);
        }
        if let Some((out, turn)) = confirm_candidate_in_turns(
            &in_text.phrase,
            &narrow,
            task_text,
            &text_stems,
            source_turns,
            utterances,
        )
        .or_else(|| {
            confirm_candidate_in_turns(
                &in_text.phrase,
                &expanded,
                task_text,
                &text_stems,
                source_turns,
                utterances,
            )
        }) {
            return (out, Some(turn));
        }
    }

    if let Some(found) = find(utterances, &narrow) {
        return (
            reconcile(first_explicit, Some(&found)),
            Some(found.utterance_index),
        );
    }

    // Короткое согласие («Принято, заказ на мне») отвечает на срок из предыдущей реплики собеседника.
    for &t in &narrow {
        if t == 0 || utterances[t].text.split_whitespace().count() > 7 {
            continue;
        }
        let prev = &utterances[t - 1];
        if prev.speaker != utterances[t].speaker && prev.text.split_whitespace().count() <= 10 {
            let prev_stems = crate::text::stem_set(&prev.text);
            let prev_obj = crate::extract::task_object_key(&prev.text);
            if !context_stems.is_disjoint(&prev_stems) || prev_obj.is_none() {
                if let Some(found) = find(utterances, &[t - 1]) {
                    return (reconcile(first_explicit, Some(&found)), Some(t - 1));
                }
            }
        }
    }

    (reconcile(first_explicit, None), None)
}

#[cfg(test)]
#[path = "deadline_tests.rs"]
mod tests;
