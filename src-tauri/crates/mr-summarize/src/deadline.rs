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
        [
            r"\b(?:раз\s+в\s+неделю\s+)?по\s+(понедельникам|вторникам|средам|четвергам|пятницам|субботам|воскресеньям)\b",
            r"\b(до|к|ко|в|во|на)\s+(?:(?:утр[ау]|вечер[ау]|конц[ау])\s+)?(?:(?:эт(?:у|ой|ом)|следующ(?:ую|ей|ем)|ближайш(?:ую|ей|ем)|текущ(?:ую|ей|ем))\s+)?(понедельник[ауе]?|вторник[ауе]?|сред[ауые]|четверг[ауе]?|пятниц[ауые]|суббот[ауые]|воскресень[еяю])\b",
            r"\b(by|before|on|until|till)\s+(monday|tuesday|wednesday|thursday|friday|saturday|sunday)\b",
            r"\b(сегодня|завтра|послезавтра|на этой неделе|на следующей неделе|(?:до|к)\s+конц[ау]\s+(?:(?:этой|следующей)\s+)?(недели|месяца|квартала|года)|в конце (недели|месяца)|(?:до|к)\s+следующ(?:его|ей|ему)\s+(?:заседани[яю]|встреч[ие]|сесси[ию]|спринт[ау])|через\s+(?:\d+|пару)\s+(день|дня|дней|неделю|недели|недель|месяц|месяца|месяцев))\b",
            r"\b(today|tomorrow|tonight|this week|next week|next month|next quarter|by the end of (the )?(week|month|quarter|year)|in\s+\d+\s+(day|days|week|weeks|month|months))\b",
            // Только дата: «1.5»/«2.5» — десятичные числа и версии, а не срок.
            // Полная дата — с годом; без года день должен быть > 12 (иначе
            // не отличить от дроби) или стоять после предлога срока.
            r"\b(0?[1-9]|[12]\d|3[01])[./-](0?[1-9]|1[0-2])[./-](\d{2}|\d{4})\b",
            r"\b(1[3-9]|[23]\d)[./-](0?[1-9]|1[0-2])\b",
            r"\b(до|к|ко|на)\s+(0[1-9]|[12]\d|3[01])[./-](0?[1-9]|1[0-2])\b",
            r"\b\d{1,2}\s+(января|февраля|марта|апреля|мая|июня|июля|августа|сентября|октября|ноября|декабря)(?:\s+\d{4}(?:\s*(?:года|г\.?))?)?(?:,?\s*(?:в|на)\s+\d{1,2}(?:[:.]\d{2}|\s*час(?:а|ов)?(?:\s*\d{1,2}\s*минут)?))?\b",
            r"\b\d{1,2}(st|nd|rd|th)?\s+(of\s+)?(january|february|march|april|may|june|july|august|september|october|november|december)\b",
            r"\b(январь|февраль|март|апрель|май|июнь|июль|август|сентябрь|октябрь|ноябрь|декабрь)\s+\d{4}\b",
            r"\b(?:в|до|к)\s+(?:(?:начал[еу]|середин[еы]|конц[еу])\s+)?(январ[еяю]|феврал[еяю]|март[еау]|апрел[еяю]|ма[еяю]|июн[еяю]|июл[еяю]|август[еау]|сентябр[еяю]|октябр[еяю]|ноябр[еяю]|декабр[еяю])\b",
            r"\b(january|february|march|april|may|june|july|august|september|october|november|december)\s+\d{1,2}(st|nd|rd|th)?(,?\s*\d{4})?\b",
            r"\b(до|к)\s+\d{1,2}[:.]\d{2}\b",
            r"\b(до конца (квартала|года)|в (первом|втором|третьем|четвёртом) квартале|Q[1-4])\b",
            r"\b(end of (the )?(quarter|year)|in (the )?(first|second|third|fourth) quarter)\b",
        ]
        .iter()
        .map(|p| Regex::new(&format!("(?i){p}")).expect("deadline regex"))
        .collect()
    })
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
mod tests {
    use super::*;

    fn u(text: &str) -> Utterance {
        Utterance {
            start: 0.0,
            end: 1.0,
            speaker: "A".into(),
            text: text.into(),
        }
    }

    #[test]
    fn recall_english_relative_and_absolute() {
        let utterances = [
            u("I will send the report by Friday."),
            u("We will check it tomorrow."),
            u("Prepare the deck by the end of the week."),
            u("Ship it on November 14."),
        ];
        let phrases: Vec<_> = (0..4)
            .map(|i| find(&utterances, &[i]).unwrap().phrase)
            .collect();
        assert_eq!(
            phrases,
            [
                "by Friday",
                "tomorrow",
                "by the end of the week",
                "November 14"
            ]
        );
    }

    #[test]
    fn english_placeholder_is_not_an_invented_deadline() {
        let outcome = reconcile(Some("no deadline"), None);
        assert!(outcome.deadline.is_none());
        assert!(outcome.warning.is_none());
    }

    #[test]
    fn recall_three_relative_and_one_absolute() {
        let utterances = [
            u("Сделаю отчёт до среды."),
            u("Позвоню завтра."),
            u("Проверю к концу недели."),
            u("Отправлю 14.11.2026."),
        ];
        let phrases: Vec<_> = (0..4)
            .map(|i| find(&utterances, &[i]).unwrap().phrase)
            .collect();
        assert_eq!(
            phrases,
            ["до среды", "завтра", "к концу недели", "14.11.2026"]
        );
    }

    #[test]
    fn decimal_numbers_and_versions_are_not_deadlines() {
        for text in [
            "Обновлю до версии 1.5.",
            "Сократим до 2.5 млн.",
            "Проверю на 0.5 с.",
        ] {
            assert!(find_in_text(text).is_none(), "{text}");
        }
        assert_eq!(
            find_in_text("Отправлю 14.11.2026.")
                .map(|found| found.phrase)
                .as_deref(),
            Some("14.11.2026")
        );
    }

    #[test]
    fn negative_task_stays_null() {
        let utterances = [u("Проверю журнал ошибок.")];
        assert!(find(&utterances, &[0]).is_none());
        let outcome = reconcile(None, None);
        assert!(outcome.deadline.is_none());
        assert!(outcome.warning.is_none());
    }

    #[test]
    fn model_invented_deadline_is_removed() {
        let outcome = reconcile(Some("до пятницы"), None);
        assert!(outcome.deadline.is_none());
        assert_eq!(outcome.warning, Some(Warning::DeadlineNotStated));
    }

    #[test]
    fn extracted_phrase_overrides_model() {
        let utterances = [u("Сделаю до среды.")];
        let found = find(&utterances, &[0]).unwrap();
        let outcome = reconcile(Some("до четверга"), Some(&found));
        assert_eq!(outcome.deadline.as_deref(), Some("до среды"));
        assert_eq!(outcome.warning, Some(Warning::DeadlineRecovered));
    }

    #[test]
    fn leftmost_longest_prefers_earlier_phrase() {
        let utterances = [u("Сделаю до среды или 14.11.2026.")];
        assert_eq!(find(&utterances, &[0]).unwrap().phrase, "до среды");
    }

    #[test]
    fn supplied_ref_order_wins_over_utterance_index() {
        let utterances = [u("Сделаю до среды."), u("Позвоню в пятницу.")];
        let found = find(&utterances, &[1, 0]).unwrap();
        assert_eq!(found.utterance_index, 1);
        assert_eq!(found.phrase, "в пятницу");
    }

    #[test]
    fn document_dates_and_compound_ids_are_not_deadlines() {
        assert!(find_in_text("Проверить договор от 12.05.2025.").is_none());
        assert!(find_in_text("Сверить акт №14-05/2026.").is_none());
        assert!(is_document_date_in_text(
            "Проверить договор от 12.05.2025.",
            "12.05.2025"
        ));
        assert!(!is_document_date_in_text(
            "Отправить отчёт 12.05.2025.",
            "12.05.2025"
        ));
        assert_eq!(
            find_in_text("Подготовить отчёт к следующему заседанию.")
                .map(|m| m.phrase)
                .as_deref(),
            Some("к следующему заседанию")
        );
        assert_eq!(
            find_in_text("Прогнать тесты к вечеру среды.")
                .map(|m| m.phrase)
                .as_deref(),
            Some("к вечеру среды")
        );
        assert!(find_in_text("Сейчас проверим журнал.").is_none());
        assert!(is_filler_deadline("сейчас"));
        assert!(is_filler_deadline("прямо сейчас"));
        assert!(is_filler_deadline("later"));
        assert!(!is_filler_deadline("до пятницы"));
    }
}
