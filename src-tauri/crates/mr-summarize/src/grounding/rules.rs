use std::sync::OnceLock;

use regex::Regex;

use crate::text::Utterance;
use crate::{cues, text};
use std::collections::{BTreeSet, HashSet};

/// Факт из соседней реплики — не выдумка: сводка законно склеивает контекст.
/// `support` уже нормализован вызывающим: нормализация всего транскрипта на
/// каждый пункт была квадратичной по размеру встречи.
pub(super) fn hard_facts_supported(item: &str, known: &[String], support: &str) -> bool {
    hard_facts_supported_with_speakers(item, known, support, &[])
}

/// Проверяет факты по тексту реплик, допуская имя спикера только в позиции
/// подлежащего в начале предложения (но не как выдуманного бенефициара в середине).
pub(super) fn hard_facts_supported_with_speakers(
    item: &str,
    known: &[String],
    text_support: &str,
    speakers: &[&str],
) -> bool {
    let mut word_nums: Option<HashSet<String>> = None;
    hard_facts(item, known).iter().all(|(fact, at_start)| {
        fact_supported(fact, text_support, &mut word_nums)
            || (*at_start
                && speakers
                    .iter()
                    .any(|spk| crate::extract::person_matches(fact, spk)))
            || (fact.chars().all(|c| c.is_ascii_digit())
                && speakers.iter().any(|spk| {
                    spk.split(|c: char| !c.is_ascii_digit())
                        .any(|tok| tok == fact)
                }))
    })
}

fn scrub_internal_markers(text: &str) -> String {
    static MARKERS: OnceLock<Regex> = OnceLock::new();
    // Внутренние теги карты и сегментации не звучат в речи, поэтому не должны
    // восприниматься сверкой как выдуманные числа или имена.
    let re = MARKERS.get_or_init(|| {
        Regex::new(r"(?i)\b(?:Q[1-4](?:\s*[–-]\s*Q?[1-4])?|E\d{2}|SPEAKER_\d+)\b")
            .expect("marker scrub regex")
    });
    re.replace_all(text, " ").into_owned()
}

fn hard_facts(text: &str, known: &[String]) -> Vec<(String, bool)> {
    let scrubbed = scrub_internal_markers(text);
    let mut facts = Vec::new();
    for pattern in fact_patterns() {
        for m in pattern.find_iter(&scrubbed) {
            facts.push((m.as_str().to_owned(), false));
        }
    }
    let words: Vec<&str> = scrubbed.split_whitespace().collect();
    for (index, word) in words.iter().enumerate() {
        let clean = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
        let at_start = at_speaker_subject(&words, index, clean, known);
        if clean.contains('-') {
            for (part_idx, part) in clean.split('-').enumerate() {
                let mut chars = part.chars();
                let Some(first) = chars.next() else {
                    continue;
                };
                if !first.is_uppercase() || !chars.any(|c| c.is_lowercase()) {
                    continue;
                }
                if at_start && part_idx == 0 && !known_speaker(part, known) {
                    continue;
                }
                facts.push((part.to_owned(), at_start && part_idx == 0));
            }
            continue;
        }
        let mut chars = clean.chars();
        let Some(first) = chars.next() else {
            continue;
        };
        if !first.is_uppercase() || !chars.any(|c| c.is_lowercase()) {
            continue;
        }
        // Заглавная в начале пункта — начало фразы («Обсудили», «Команда»),
        // а не имя; имя в этой позиции подтверждает только список спикеров.
        if at_start && !known_speaker(clean, known) {
            continue;
        }
        facts.push((clean.to_owned(), at_start));
    }
    facts
}

fn at_speaker_subject(words: &[&str], index: usize, clean: &str, known: &[String]) -> bool {
    if sentence_start(words, index) {
        return true;
    }
    if index == 0 || !sentence_start(words, index - 1) {
        return false;
    }
    // Фамилия во втором слове подлежащего «Имя Фамилия» не произносится в речи, но подтверждается спикером окна.
    let prev = words[index - 1].trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
    known.iter().any(|name| {
        name.split_whitespace().count() >= 2
            && crate::extract::person_matches(prev, name)
            && crate::extract::person_matches(clean, name)
    })
}

fn known_speaker(word: &str, known: &[String]) -> bool {
    known
        .iter()
        .any(|name| crate::extract::person_matches(word, name))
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

fn russian_ordinal_ge2(token: &str) -> Option<u32> {
    // «первый» и вводные «во-вторых/в-третьих» исключены, чтобы не ломать идиомы вроде «в первую очередь».
    match token {
        "второй" | "вторая" | "второе" | "вторую" | "второго" | "второму" | "вторым" => {
            Some(2)
        }
        "третий" | "третья" | "третье" | "третью" | "третьего" | "третьему" | "третьим"
        | "третьей" => Some(3),
        "четвертый"
        | "четвертая"
        | "четвертое"
        | "четвертую"
        | "четвертого"
        | "четвертому"
        | "четвертым"
        | "четвертой" => Some(4),
        "пятый" | "пятая" | "пятое" | "пятую" | "пятого" | "пятому" | "пятым" | "пятой" => {
            Some(5)
        }
        "шестой" | "шестая" | "шестое" | "шестую" | "шестого" | "шестому" | "шестым" => {
            Some(6)
        }
        "седьмой" | "седьмая" | "седьмое" | "седьмую" | "седьмого" | "седьмому" | "седьмым" => {
            Some(7)
        }
        "восьмой" | "восьмая" | "восьмое" | "восьмую" | "восьмого" | "восьмому" | "восьмым" => {
            Some(8)
        }
        "девятый" | "девятая" | "девятое" | "девятую" | "девятого" | "девятому" | "девятым"
        | "девятой" => Some(9),
        "десятый" | "десятая" | "десятое" | "десятую" | "десятого" | "десятому" | "десятым"
        | "десятой" => Some(10),
        _ => None,
    }
}

fn russian_word_number(token: &str) -> Option<u32> {
    if let Some(ord) = russian_ordinal_ge2(token) {
        return Some(ord);
    }
    match token {
        "один" | "одна" | "одно" | "одну" | "одним" | "одного" | "одной" | "первый" | "первая"
        | "первое" | "первую" | "первого" => Some(1),
        "два" | "две" | "двух" | "двумя" => Some(2),
        "три" | "трех" => Some(3),
        "четыре" | "четырех" => Some(4),
        "пять" | "пяти" => Some(5),
        "шесть" | "шести" => Some(6),
        "семь" | "семи" => Some(7),
        "восемь" | "восьми" => Some(8),
        "девять" | "девяти" => Some(9),
        "десять" | "десяти" => Some(10),
        "одиннадцать" | "одиннадцати" => Some(11),
        "двенадцать" | "двенадцати" => Some(12),
        "тринадцать" | "тринадцати" => Some(13),
        "четырнадцать" | "четырнадцати" => Some(14),
        "пятнадцать" | "пятнадцати" => Some(15),
        "шестнадцать" | "шестнадцати" => Some(16),
        "семнадцать" | "семнадцати" => Some(17),
        "восемнадцать" | "восемнадцати" => Some(18),
        "девятнадцать" | "девятнадцати" => Some(19),
        "двадцать" | "двадцати" => Some(20),
        "тридцать" | "тридцати" => Some(30),
        "сорок" | "сорока" => Some(40),
        "пятьдесят" | "пятидесяти" => Some(50),
        "шестьдесят" | "шестидесяти" => Some(60),
        "семьдесят" | "семидесяти" => Some(70),
        "восемьдесят" | "восьмидесяти" => Some(80),
        "девяносто" | "девяноста" => Some(90),
        "сто" | "ста" | "сотня" | "сотни" => Some(100),
        "двести" | "двухсот" => Some(200),
        "триста" | "трехсот" => Some(300),
        "четыреста" | "четырехсот" => Some(400),
        "пятьсот" | "пятисот" => Some(500),
        "шестьсот" | "шестисот" => Some(600),
        "семьсот" | "семисот" => Some(700),
        "восемьсот" | "восьмисот" => Some(800),
        "девятьсот" | "девятисот" => Some(900),
        "тысяча" | "тысячи" | "тысяч" | "тыс" => Some(1000),
        _ => None,
    }
}

fn collect_word_numbers(norm: &str, out: &mut HashSet<String>) {
    let mut group: u32 = 0;
    let mut total: u32 = 0;
    let mut last_rank: u8 = u8::MAX;
    let mut prev_digits: Option<u32> = None;
    let flush =
        |total: &mut u32, group: &mut u32, last_rank: &mut u8, out: &mut HashSet<String>| {
            let sum = total.saturating_add(*group);
            if sum > 0 {
                out.insert(sum.to_string());
            }
            *total = 0;
            *group = 0;
            *last_rank = u8::MAX;
        };
    for token in norm.split_whitespace() {
        let Some(val) = russian_word_number(token) else {
            flush(&mut total, &mut group, &mut last_rank, out);
            prev_digits = token
                .chars()
                .all(|c| c.is_ascii_digit())
                .then(|| token.parse::<u32>().ok())
                .flatten();
            continue;
        };
        // Вставляем только итоговое собранное число на flush, чтобы «сто пятьдесят тысяч»
        // не подтверждало выдуманные «50» или «100».
        if val == 1000 {
            let mult = if group > 0 {
                group
            } else {
                prev_digits.unwrap_or(1)
            };
            total = total.saturating_add(mult.saturating_mul(1000));
            group = 0;
            last_rank = 3;
            prev_digits = None;
            continue;
        }
        prev_digits = None;
        let rank = if val >= 100 {
            2
        } else if val >= 20 {
            1
        } else {
            0
        };
        if rank < last_rank {
            group = group.saturating_add(val);
            last_rank = rank;
        } else {
            flush(&mut total, &mut group, &mut last_rank, out);
            group = val;
            last_rank = rank;
        }
    }
    flush(&mut total, &mut group, &mut last_rank, out);
}

#[cfg(test)]
pub(super) fn numbers_supported(item: &str, source: &str) -> bool {
    numbers_supported_with_speakers(item, source, &[])
}

fn number_regex() -> &'static Regex {
    static NUMBERS: OnceLock<Regex> = OnceLock::new();
    NUMBERS.get_or_init(|| Regex::new(r"[+-]?\d+(?:[.,:/-]\d+)*").expect("number regex"))
}

pub(super) fn numeric_tokens(text: &str) -> HashSet<String> {
    let clean = scrub_internal_markers(text);
    number_regex()
        .find_iter(&clean)
        .map(|m| m.as_str().trim().replace(',', "."))
        .collect()
}

pub(super) fn numbers_supported_with_speakers(item: &str, source: &str, speakers: &[&str]) -> bool {
    static GROUPED: OnceLock<Regex> = OnceLock::new();
    static CLOCK_MIN: OnceLock<Regex> = OnceLock::new();
    static CLOCK_HOUR: OnceLock<Regex> = OnceLock::new();
    let re = number_regex();
    let re_grouped =
        GROUPED.get_or_init(|| Regex::new(r"\b\d{1,3}(?:\s+\d{3})+\b").expect("grouped regex"));
    let re_clock_min = CLOCK_MIN.get_or_init(|| {
        Regex::new(r"(?i)\b(\d{1,2})\s*час(?:а|ов)?\s+(\d{1,2})\s*минут\b")
            .expect("clock min regex")
    });
    let re_clock_hour = CLOCK_HOUR
        .get_or_init(|| Regex::new(r"(?i)\b(\d{1,2})\s*час(?:а|ов)?\b").expect("clock hour regex"));

    let clean_item = scrub_internal_markers(item);
    let combined_source = if speakers.is_empty() {
        source.to_owned()
    } else {
        format!("{source} {}", speakers.join(" "))
    };
    let clean_source = scrub_internal_markers(&combined_source);

    let mut numbers: HashSet<String> = re
        .find_iter(&clean_source)
        .map(|m| m.as_str().trim().replace(',', "."))
        .collect();
    for m in re_grouped.find_iter(&clean_source) {
        let collapsed: String = m.as_str().chars().filter(char::is_ascii_digit).collect();
        numbers.insert(collapsed);
    }
    for cap in re_clock_min.captures_iter(&clean_source) {
        if let (Ok(h), Ok(m)) = (cap[1].parse::<u8>(), cap[2].parse::<u8>()) {
            if h <= 23 && m <= 59 {
                numbers.insert(format!("{h}:{m:02}"));
                numbers.insert(format!("{h}.{m:02}"));
            }
        }
    }
    for cap in re_clock_hour.captures_iter(&clean_source) {
        if let Ok(h) = cap[1].parse::<u8>() {
            if h <= 23 {
                numbers.insert(format!("{h}:00"));
                numbers.insert(format!("{h}.00"));
            }
        }
    }
    let norm_source = text::normalize(&clean_source);
    collect_word_numbers(&norm_source, &mut numbers);

    let grouped_ranges: Vec<(usize, usize)> = re_grouped
        .find_iter(&clean_item)
        .map(|m| (m.start(), m.end()))
        .collect();
    for &(start, end) in &grouped_ranges {
        let collapsed: String = clean_item[start..end]
            .chars()
            .filter(char::is_ascii_digit)
            .collect();
        if !numbers.contains(&collapsed) {
            return false;
        }
    }

    let digits_ok = re.find_iter(&clean_item).all(|m| {
        if grouped_ranges
            .iter()
            .any(|&(s, e)| m.start() >= s && m.end() <= e)
        {
            return true;
        }
        let token = m.as_str().trim().replace(',', ".");
        numbers.contains(&token) || time_token_supported_as_words(&token, &norm_source)
    });
    if !digits_ok {
        return false;
    }
    let norm_item = text::normalize(&clean_item);
    norm_item
        .split_whitespace()
        .all(|tok| russian_ordinal_ge2(tok).is_none_or(|n| numbers.contains(&n.to_string())))
}

fn time_token_supported_as_words(token: &str, norm_source: &str) -> bool {
    let Some((h_str, m_str)) = token.split_once(':').or_else(|| token.split_once('.')) else {
        return false;
    };
    let (Ok(h), Ok(m)) = (h_str.parse::<u8>(), m_str.parse::<u8>()) else {
        return false;
    };
    if h > 23 || m > 59 || m_str.len() != 2 {
        return false;
    }
    let has_h = norm_source.contains(&format!("{h} час"));
    if m == 0 {
        has_h
    } else {
        has_h && norm_source.contains(&format!("{m} мин"))
    }
}

fn fact_supported(
    fact: &str,
    normalized_support: &str,
    word_nums: &mut Option<HashSet<String>>,
) -> bool {
    if fact.trim() == "%" {
        return normalized_support.contains("процент") || normalized_support.contains('%');
    }
    let normalized_fact = text::normalize(fact);
    if normalized_fact.is_empty() {
        return true;
    }
    if time_token_supported_as_words(fact.trim(), normalized_support) {
        return true;
    }
    if normalized_fact.contains(' ') {
        return text::contains_phrase_normalized(normalized_support, &normalized_fact);
    }
    let fact_len = normalized_fact.chars().count();
    let fact_stem = stem_slice(&normalized_fact);
    let name_like = normalized_fact.chars().all(char::is_alphabetic);
    if normalized_support.split_whitespace().any(|token| {
        let tok_len = token.chars().count();
        token == normalized_fact
            || (fact_len >= 5 && token.starts_with(&normalized_fact))
            || (tok_len >= 5 && normalized_fact.starts_with(token))
            || (fact_len >= 4 && fact_stem == stem_slice(token))
            // Падеж меняет 4–5-й символ («Катя/Катю»), короткие имена — по общему началу.
            || (name_like && common_prefix(&normalized_fact, token) >= if fact_len.min(tok_len) <= 4 { 3 } else { 4 })
    }) {
        return true;
    }
    if normalized_fact.chars().all(|c| c.is_ascii_digit()) {
        let nums = word_nums.get_or_insert_with(|| {
            let mut set = HashSet::new();
            collect_word_numbers(normalized_support, &mut set);
            set
        });
        return nums.contains(&normalized_fact);
    }
    false
}

fn stem_slice(token: &str) -> &str {
    let Some(first) = token.chars().next() else {
        return "";
    };
    let take = if first.is_ascii_alphabetic() {
        4
    } else if first.is_alphabetic() {
        5
    } else {
        return token;
    };
    match token.char_indices().nth(take) {
        Some((byte_idx, _)) => &token[..byte_idx],
        None => token,
    }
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

pub(super) use crate::cues::decision_rejected;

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
                "договорились",
                "решено",
                "принято",
                "давай сделаем",
                "давайте сделаем",
                "делаем так",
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
                | "да согласна"
                | "согласовано"
                | "договорились"
                | "принято"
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
