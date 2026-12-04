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
            r"\b(1[3-9]|[23]\d)[./-](0?[1-9]|1[0-2])\b",
            r"\b(до|к|ко|на)\s+(0[1-9]|[12]\d|3[01])[./-](0?[1-9]|1[0-2])\b",
            r"\b\d{1,2}\s+(января|февраля|марта|апреля|мая|июня|июля|августа|сентября|октября|ноября|декабря)(?:\s+\d{4}(?:\s*(?:года|г\.?))?)?(?:,?\s*(?:в|на)\s+\d{1,2}(?:[:.]\d{2}|\s*час(?:а|ов)?(?:\s*\d{1,2}\s*минут)?))?\b",
            r"\b\d{1,2}(st|nd|rd|th)?\s+(of\s+)?(january|february|march|april|may|june|july|august|september|october|november|december)\b",
            ordinal_date.as_str(),
            r"\b(январь|февраль|март|апрель|май|июнь|июль|август|сентябрь|октябрь|ноябрь|декабрь)\s+\d{4}\b",
            r"\b(?:в|до|к)\s+(?:(?:начал[еу]|середин[еы]|конц[еу])\s+)?(январ[еяю]|феврал[еяю]|март[еау]|апрел[еяю]|ма[еяю]|июн[еяю]|июл[еяю]|август[еау]|сентябр[еяю]|октябр[еяю]|ноябр[еяю]|декабр[еяю])\b",
            r"\b(january|february|march|april|may|june|july|august|september|october|november|december)\s+\d{1,2}(st|nd|rd|th)?(,?\s*\d{4})?\b",
            r"\b(до|к)\s+\d{1,2}[:.]\d{2}\b",
            r"\b(до конца (квартала|года)|в (первом|втором|третьем|четвёртом) квартале|(?:к|до|в)\s+Q[1-4])\b",
            r"\b(end of (the )?(quarter|year)|in (the )?(first|second|third|fourth) quarter|(?:by|before|in|until)\s+Q[1-4])\b",
        ]
        .iter()
        .map(|p| Regex::new(&format!("(?i){p}")).expect("deadline regex"))
        .collect()
    })
}

/// Допускает только реальное указание времени/даты и отсекает придаточные условия.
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
            let placeholder = model.trim().is_empty()
                || matches!(
                    normalize(model).as_str(),
                    "срок не назван" | "не назван" | "no deadline" | "not stated" | "none"
                );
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

#[cfg(test)]
#[path = "deadline_tests.rs"]
mod tests;
