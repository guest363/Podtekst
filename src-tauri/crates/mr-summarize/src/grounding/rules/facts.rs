use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;

use crate::text;

use super::datetime::time_token_supported_as_words;
use super::numbers::collect_word_numbers;

/// Проверяет факты по тексту реплик, допуская имя спикера только в позиции
/// подлежащего в начале предложения (но не как выдуманного бенефициара в середине).
pub(crate) fn hard_facts_supported_with_speakers(
    item: &str,
    known: &[String],
    raw_support: &str,
    text_support: &str,
    speakers: &[&str],
) -> bool {
    let mut word_nums: Option<HashSet<String>> = None;
    hard_facts(item, known).iter().all(|(fact, at_start)| {
        fact_supported(fact, raw_support, text_support, &mut word_nums)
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

pub(super) fn scrub_internal_markers(text: &str) -> String {
    static MARKERS: OnceLock<Regex> = OnceLock::new();
    // Внутренние теги карты и сегментации не звучат в речи, поэтому не должны
    // восприниматься сверкой как выдуманные числа или имена.
    let re = MARKERS
        .get_or_init(|| Regex::new(r"(?i)\b(?:E\d{2}|SPEAKER_\d+)\b").expect("marker scrub regex"));
    re.replace_all(text, " ").into_owned()
}

fn hard_facts(text: &str, known: &[String]) -> Vec<(String, bool)> {
    let scrubbed = scrub_internal_markers(text);
    let has_cyrillic = scrubbed
        .chars()
        .any(|c| ('\u{0400}'..='\u{04FF}').contains(&c));
    let mut facts = Vec::new();
    let patterns = fact_patterns();
    let last_idx = patterns.len() - 1;
    for (idx, pattern) in patterns.iter().enumerate() {
        for m in pattern.find_iter(&scrubbed) {
            let s = m.as_str();
            // В чисто английском тексте обычные слова не бренды: проверяем только коды, аббревиатуры и имена.
            if idx == last_idx
                && !has_cyrillic
                && !s
                    .chars()
                    .any(|c| c.is_ascii_digit() || c == '_' || c == '-')
                && s.chars().filter(|c| c.is_ascii_uppercase()).count() < 2
            {
                continue;
            }
            facts.push((s.to_owned(), false));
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

fn fact_supported(
    fact: &str,
    raw_support: &str,
    normalized_support: &str,
    word_nums: &mut Option<HashSet<String>>,
) -> bool {
    match fact.trim() {
        "%" => {
            return raw_support.contains('%')
                || normalized_support.contains("процент")
                || normalized_support.contains("percent");
        }
        "₽" => {
            return raw_support.contains('₽')
                || normalized_support.contains("рубл")
                || text::contains_phrase_normalized(normalized_support, "руб");
        }
        "$" => {
            return raw_support.contains('$')
                || normalized_support.contains("доллар")
                || normalized_support.contains("dollar")
                || text::contains_phrase_normalized(normalized_support, "usd");
        }
        "€" => {
            return raw_support.contains('€')
                || normalized_support.contains("евро")
                || normalized_support.contains("euro")
                || text::contains_phrase_normalized(normalized_support, "eur");
        }
        _ => {}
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
            || (name_like && crate::extract::person_token_matches(&normalized_fact, token))
    }) {
        return true;
    }
    if normalized_fact.chars().all(|c| c.is_ascii_digit()) {
        let nums = word_nums.get_or_insert_with(|| {
            let mut set = HashSet::new();
            collect_word_numbers(raw_support, &mut set);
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
    if first.is_ascii_alphabetic() {
        // Латинские бренды («Postgres» vs «Postfix») нельзя резать до 4 символов: допускаем только множественное -s.
        return token
            .strip_suffix('s')
            .filter(|s| s.len() >= 4)
            .unwrap_or(token);
    }
    if !first.is_alphabetic() {
        return token;
    }
    match token.char_indices().nth(5) {
        Some((byte_idx, _)) => &token[..byte_idx],
        None => token,
    }
}
