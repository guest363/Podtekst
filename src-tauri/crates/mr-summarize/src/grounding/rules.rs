use std::sync::OnceLock;

use regex::Regex;

use crate::text::Utterance;
use crate::{cues, text};
use std::collections::{BTreeSet, HashSet};

/// Факт из соседней реплики — не выдумка: сводка законно склеивает контекст.
/// `support` уже нормализован вызывающим: нормализация всего транскрипта на
/// каждый пункт была квадратичной по размеру встречи.
pub(super) fn hard_facts_supported(item: &str, known: &[String], support: &str) -> bool {
    hard_facts(item, known)
        .iter()
        .all(|fact| fact_supported(fact, support))
}

fn hard_facts(text: &str, known: &[String]) -> Vec<String> {
    let mut facts = Vec::new();
    for pattern in fact_patterns() {
        for m in pattern.find_iter(text) {
            facts.push(m.as_str().to_owned());
        }
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    for (index, word) in words.iter().enumerate() {
        let clean = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
        let mut chars = clean.chars();
        let Some(first) = chars.next() else {
            continue;
        };
        if !first.is_uppercase() || !chars.any(|c| c.is_lowercase()) {
            continue;
        }
        // Заглавная в начале пункта — начало фразы («Обсудили», «Команда»),
        // а не имя; имя в этой позиции подтверждает только список спикеров.
        if sentence_start(&words, index) && !known_speaker(clean, known) {
            continue;
        }
        facts.push(clean.to_owned());
    }
    facts
}

fn known_speaker(word: &str, known: &[String]) -> bool {
    let word = text::normalize(word);
    known.iter().any(|name| {
        let name = text::normalize(name);
        word.chars()
            .zip(name.chars())
            .take_while(|(a, b)| a == b)
            .count()
            >= 3
    })
}

fn sentence_start(words: &[&str], index: usize) -> bool {
    index == 0
        || words[index - 1]
            .chars()
            .last()
            .is_some_and(|c| matches!(c, '.' | '!' | '?' | ':' | ';' | '—'))
}

fn fact_patterns() -> &'static [Regex] {
    static RE: OnceLock<Vec<Regex>> = OnceLock::new();
    RE.get_or_init(|| {
        [
            r"\d+(?:[.,]\d+)?",
            r"(?i)\b(января|февраля|марта|апреля|мая|июня|июля|августа|сентября|октября|ноября|декабря|january|february|march|april|may|june|july|august|september|october|november|december)\b",
            r"(?i)\b(понедельник(?:а|у|ом)?|вторник(?:а|у|ом)?|сред(?:а|у|ы|е|ой)|четверг(?:а|у|ом)?|пятниц(?:а|у|ы|е|ей)|суббот(?:а|у|ы|е|ой)|воскресень(?:е|я|ю|ем)|monday|tuesday|wednesday|thursday|friday|saturday|sunday)\b",
            r"\b\d{1,2}[:.]\d{2}\b",
            r"(?i)(₽|руб\.?|рублей|доллар(?:ов|а)?|евро|\$|€)",
            r"%",
            r"(?i)(№|ст\.|статья|article|дело)\s*\d+",
            r"[A-Za-z][A-Za-z0-9_-]{2,}",
        ]
        .iter()
        .map(|p| Regex::new(p).expect("fact regex"))
        .collect()
    })
}

fn fact_supported(fact: &str, normalized_support: &str) -> bool {
    let normalized_fact = text::normalize(fact);
    if normalized_fact.is_empty() {
        return true;
    }
    if normalized_fact.contains(' ') {
        return format!(" {normalized_support} ").contains(&format!(" {normalized_fact} "));
    }
    let fact_stem = text::stem_token(&normalized_fact);
    let name_like = normalized_fact.chars().all(char::is_alphabetic);
    normalized_support.split_whitespace().any(|token| {
        token == normalized_fact
            || (normalized_fact.chars().count() >= 5 && token.starts_with(&normalized_fact))
            || (token.chars().count() >= 5 && normalized_fact.starts_with(token))
            || (normalized_fact.chars().count() >= 4 && fact_stem == text::stem_token(token))
            // Падеж меняет 4–5-й символ («Катя/Катю»), короткие имена — по общему началу.
            || (name_like
                && common_prefix(&normalized_fact, token)
                    >= if normalized_fact.chars().count().min(token.chars().count()) <= 4 {
                        3
                    } else {
                        4
                    })
    })
}

fn common_prefix(a: &str, b: &str) -> usize {
    a.chars().zip(b.chars()).take_while(|(a, b)| a == b).count()
}

pub(super) fn decision_cue(support: &str) -> bool {
    crate::cues::decision_cue(support)
}

pub(super) fn reversal_signal(text: &str) -> bool {
    let normalized = text::normalize(text);
    normalized.split_whitespace().any(|word| {
        [
            "отмен",
            "отказал",
            "передумал",
            "cancel",
            "revoke",
            "withdraw",
        ]
        .iter()
        .any(|prefix| word.starts_with(prefix))
    }) || ["не будем", "не делаем", "не решили", "no longer"]
        .iter()
        .any(|phrase| text::contains_phrase_normalized(&normalized, phrase))
}

pub(super) fn decision_rejected(text: &str) -> bool {
    let normalized = text::normalize(text);
    [
        "отменили",
        "отменяем",
        "отменено",
        "отменяется",
        "не будем",
        "не делаем",
        "не приняли",
        "не принято",
        "не принимаем",
        "не решили",
        "не согласовали",
        "not agreed",
        "not approved",
        "not decided",
        "called off",
        "cancelled",
        "canceled",
    ]
    .iter()
    .any(|phrase| text::contains_phrase_normalized(&normalized, phrase))
}

pub(super) fn explicit_decision(clause: &str) -> bool {
    let normalized = text::normalize(clause);
    cues::DECISION_CUES
        .iter()
        .filter(|&&cue| !matches!(cue, "решение" | "decision"))
        .chain(
            [
                "подтверждаю",
                "согласовано",
                "утверждено",
                "так и сделаем",
                "go ahead",
            ]
            .iter(),
        )
        .any(|cue| text::contains_phrase_normalized(&normalized, cue))
        && !decision_rejected(clause)
        && !reversal_signal(clause)
        && !cues::decision_recap(clause)
        && !cues::question_line(clause)
        && ![
            "предлага",
            "предлож",
            "может быть",
            "suggest",
            "propos",
            "could",
        ]
        .iter()
        .any(|marker| normalized.contains(marker))
}

// shortcut: direct proof requires the same wording, use the local review for paraphrases or assent.
pub(super) fn verbatim_decision(item: &str, source: &str) -> bool {
    let topic = text::normalize(item);
    source.split_inclusive(['.', '!', '?', ';']).any(|clause| {
        explicit_decision(clause)
            && text::contains_phrase_normalized(&text::normalize(clause), &topic)
    })
}

pub(super) fn decision_topic(item: &str) -> HashSet<String> {
    let mut topic = text::stem_set(item);
    for cue in cues::DECISION_CUES
        .iter()
        .chain(["подтвердили", "подтверждено", "согласовано"].iter())
    {
        topic.remove(&text::stem_token(cue));
    }
    topic
}

pub(super) fn confirmed_decision(
    context: &BTreeSet<usize>,
    cited: &[usize],
    topic: &HashSet<String>,
    utterances: &[Utterance],
) -> bool {
    let relates = |text| !topic.is_disjoint(&text::stem_set(text));
    cited.iter().copied().any(|i| {
        let reply = &utterances[i].text;
        let topical_approval = reply
            .split_inclusive(['.', '!', '?', ';'])
            .any(|clause| explicit_decision(clause) && relates(clause));
        let short_approval = matches!(
            text::normalize(reply).as_str(),
            "да" | "да согласовано"
                | "да согласен"
                | "согласовано"
                | "так и сделаем"
                | "yes"
                | "agreed"
                | "approved"
                | "go ahead"
        ) && i.checked_sub(1).is_some_and(|previous| {
            cited.contains(&previous)
                && relates(&utterances[previous].text)
                && !decision_rejected(&utterances[previous].text)
        });
        (topical_approval || short_approval)
            && !context.range(i + 1..).any(|&later| {
                let update = &utterances[later].text;
                decision_rejected(update)
                    && (relates(update)
                        || (later == i + 1
                            && matches!(
                                text::normalize(update).as_str(),
                                "отменяем"
                                    | "нет отменяем"
                                    | "не принимаем"
                                    | "не будем"
                                    | "cancelled"
                                    | "canceled"
                            )))
            })
    })
}
