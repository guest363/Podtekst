use std::sync::OnceLock;

use regex::Regex;

use crate::text::Utterance;
use crate::{cues, text};
use std::collections::{BTreeSet, HashSet};

/// Факт из соседней реплики — не выдумка: сводка законно склеивает контекст.
/// `support` уже нормализован вызывающим: нормализация всего транскрипта на
/// каждый пункт была квадратичной по размеру встречи.
#[cfg(test)]
pub(super) fn hard_facts_supported(
    item: &str,
    known: &[String],
    raw_support: &str,
    support: &str,
) -> bool {
    hard_facts_supported_with_speakers(item, known, raw_support, support, &[])
}

/// Проверяет факты по тексту реплик, допуская имя спикера только в позиции
/// подлежащего в начале предложения (но не как выдуманного бенефициара в середине).
pub(super) fn hard_facts_supported_with_speakers(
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

fn scrub_internal_markers(text: &str) -> String {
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

pub(super) fn russian_ordinal_ge2(token: &str) -> Option<u32> {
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
        _ => russian_ordinal_by_stem(token),
    }
}

/// Порядковые от 11 и пропущенные падежи младших: в речи так называют дни месяцев («на двадцатое
/// ноября»), и без них верная дата цифрой отбраковывается как выдуманное число. Множественное
/// («во-вторых», «в-третьих») остаётся вне разбора - это вводные слова, а не числа.
fn russian_ordinal_by_stem(token: &str) -> Option<u32> {
    const STEMS: &[(&str, u32)] = &[
        ("втор", 2),
        ("треть", 3),
        ("трет", 3),
        ("четверт", 4),
        ("пят", 5),
        ("шест", 6),
        ("седьм", 7),
        ("восьм", 8),
        ("девят", 9),
        ("десят", 10),
        ("одиннадцат", 11),
        ("двенадцат", 12),
        ("тринадцат", 13),
        ("четырнадцат", 14),
        ("пятнадцат", 15),
        ("шестнадцат", 16),
        ("семнадцат", 17),
        ("восемнадцат", 18),
        ("девятнадцат", 19),
        ("двадцат", 20),
        ("тридцат", 30),
        ("сороков", 40),
        ("пятидесят", 50),
        ("шестидесят", 60),
        ("семидесят", 70),
        ("восьмидесят", 80),
        ("девяност", 90),
    ];
    const ENDINGS: &[&str] = &[
        "ый", "ая", "яя", "ое", "ее", "ую", "юю", "ого", "его", "ому", "ему", "ым", "им", "ом",
        "ем", "ой", "ою", "ею",
    ];
    STEMS.iter().find_map(|(stem, value)| {
        token
            .strip_prefix(*stem)
            .filter(|ending| ENDINGS.contains(ending))
            .map(|_| *value)
    })
}

fn russian_word_number(token: &str) -> Option<u64> {
    if let Some(ord) = russian_ordinal_ge2(token) {
        return Some(u64::from(ord));
    }
    match token {
        "один" | "одна" | "одно" | "одну" | "одним" | "одного" | "одной" | "первый" | "первая"
        | "первое" | "первую" | "первого" | "первому" | "первым" | "первой" | "one" | "first" => {
            Some(1)
        }
        "два" | "две" | "двух" | "двумя" | "дважды" | "two" | "second" | "twice" => {
            Some(2)
        }
        "три" | "трех" | "трижды" | "three" | "third" => Some(3),
        "четыре" | "четырех" | "four" | "fourth" => Some(4),
        "пять" | "пяти" | "five" | "fifth" => Some(5),
        "шесть" | "шести" | "six" | "sixth" => Some(6),
        "семь" | "семи" | "seven" | "seventh" => Some(7),
        "восемь" | "восьми" | "eight" | "eighth" => Some(8),
        "девять" | "девяти" | "nine" | "ninth" => Some(9),
        "десять" | "десяти" | "ten" | "tenth" => Some(10),
        "одиннадцать" | "одиннадцати" | "eleven" => Some(11),
        "двенадцать" | "двенадцати" | "twelve" => Some(12),
        "тринадцать" | "тринадцати" | "thirteen" => Some(13),
        "четырнадцать" | "четырнадцати" | "fourteen" => Some(14),
        "пятнадцать" | "пятнадцати" | "fifteen" => Some(15),
        "шестнадцать" | "шестнадцати" | "sixteen" => Some(16),
        "семнадцать" | "семнадцати" | "seventeen" => Some(17),
        "восемнадцать" | "восемнадцати" | "eighteen" => Some(18),
        "девятнадцать" | "девятнадцати" | "nineteen" => Some(19),
        "двадцать" | "двадцати" | "twenty" => Some(20),
        "тридцать" | "тридцати" | "thirty" => Some(30),
        "сорок" | "сорока" | "forty" => Some(40),
        "пятьдесят" | "пятидесяти" | "fifty" => Some(50),
        "шестьдесят" | "шестидесяти" | "sixty" => Some(60),
        "семьдесят" | "семидесяти" | "seventy" => Some(70),
        "восемьдесят" | "восьмидесяти" | "eighty" => Some(80),
        "девяносто" | "девяноста" | "ninety" => Some(90),
        "сто" | "ста" | "сотня" | "сотни" | "hundred" => Some(100),
        "двести" | "двухсот" => Some(200),
        "триста" | "трехсот" => Some(300),
        "четыреста" | "четырехсот" => Some(400),
        "пятьсот" | "пятисот" => Some(500),
        "шестьсот" | "шестисот" => Some(600),
        "семьсот" | "семисот" => Some(700),
        "восемьсот" | "восьмисот" => Some(800),
        "девятьсот" | "девятисот" => Some(900),
        "тысяча" | "тысячи" | "тысяч" | "тысячу" | "тысяче" | "тысячью" | "тыс" | "thousand" => {
            Some(1_000)
        }
        "миллион" | "миллиона" | "миллионов" | "миллиону" | "миллионом" | "млн" | "million" => {
            Some(1_000_000)
        }
        "миллиард"
        | "миллиарда"
        | "миллиардов"
        | "миллиарду"
        | "миллиардом"
        | "млрд"
        | "billion" => Some(1_000_000_000),
        _ => None,
    }
}

fn is_half_word(token: &str) -> bool {
    matches!(token, "полтора" | "полторы" | "полутора")
}

fn magnitude_rank(val: u64) -> u8 {
    match val {
        1_000_000_000 => 3,
        1_000_000 => 2,
        1_000 => 1,
        _ => 0,
    }
}

fn collect_word_numbers(norm: &str, out: &mut HashSet<String>) {
    let mut group: u64 = 0;
    let mut total: u64 = 0;
    let mut last_rank: u8 = u8::MAX;
    let mut last_mag: u8 = u8::MAX;
    let mut prev_digits: Option<u64> = None;
    let mut prev_decimal = false;
    let mut half_pending = false;
    let flush = |total: &mut u64,
                 group: &mut u64,
                 last_rank: &mut u8,
                 last_mag: &mut u8,
                 half_pending: &mut bool,
                 out: &mut HashSet<String>| {
        if *half_pending {
            out.insert("1.5".to_owned());
            *half_pending = false;
        }
        let sum = total.saturating_add(*group);
        if sum > 0 {
            out.insert(sum.to_string());
        }
        *total = 0;
        *group = 0;
        *last_rank = u8::MAX;
        *last_mag = u8::MAX;
    };
    for raw_chunk in norm.split(|c: char| c.is_whitespace() || matches!(c, '-' | '–' | '—' | '/'))
    {
        if raw_chunk.is_empty() {
            continue;
        }
        let raw_token = raw_chunk;
        let trimmed = raw_token.trim_matches(|c: char| !c.is_alphanumeric());
        let is_decimal = trimmed.find(['.', ',']).is_some_and(|i| {
            trimmed[..i].chars().all(|c| c.is_ascii_digit())
                && !trimmed[..i].is_empty()
                && trimmed[i + 1..].chars().all(|c| c.is_ascii_digit())
                && !trimmed[i + 1..].is_empty()
        });
        if is_decimal {
            flush(
                &mut total,
                &mut group,
                &mut last_rank,
                &mut last_mag,
                &mut half_pending,
                out,
            );
            prev_digits = None;
            prev_decimal = true;
            continue;
        }
        let ends_punct = raw_token
            .trim_end_matches(['"', '»', ')', ']'])
            .ends_with(['.', '!', '?', ';', ':', ',']);
        let token_owned = text::normalize(trimmed);
        let token = token_owned.as_str();
        if is_half_word(token) {
            flush(
                &mut total,
                &mut group,
                &mut last_rank,
                &mut last_mag,
                &mut half_pending,
                out,
            );
            prev_digits = None;
            prev_decimal = false;
            half_pending = true;
            continue;
        }
        let Some(val) = russian_word_number(token) else {
            flush(
                &mut total,
                &mut group,
                &mut last_rank,
                &mut last_mag,
                &mut half_pending,
                out,
            );
            prev_decimal = false;
            prev_digits =
                (!ends_punct && !token.is_empty() && token.chars().all(|c| c.is_ascii_digit()))
                    .then(|| token.parse::<u64>().ok())
                    .flatten();
            continue;
        };
        if token == "hundred" && group > 0 && group < 10 {
            group = group.saturating_mul(100);
            last_rank = 2;
            prev_digits = None;
            prev_decimal = false;
            continue;
        }
        // Вставляем только итоговое собранное число на flush, чтобы «сто пятьдесят тысяч»
        // не подтверждало выдуманные «50» или «100».
        if val >= 1_000 {
            if prev_decimal && group == 0 && !half_pending {
                prev_decimal = false;
                prev_digits = None;
                continue;
            }
            let mag = magnitude_rank(val);
            if mag >= last_mag {
                flush(
                    &mut total,
                    &mut group,
                    &mut last_rank,
                    &mut last_mag,
                    &mut half_pending,
                    out,
                );
            }
            if half_pending {
                total = total.saturating_add(val + val / 2);
                half_pending = false;
            } else {
                let mult = if group > 0 {
                    group
                } else {
                    prev_digits.unwrap_or(1)
                };
                total = total.saturating_add(mult.saturating_mul(val));
                group = 0;
            }
            last_rank = 3;
            last_mag = mag;
            prev_digits = None;
            prev_decimal = false;
            if ends_punct {
                flush(
                    &mut total,
                    &mut group,
                    &mut last_rank,
                    &mut last_mag,
                    &mut half_pending,
                    out,
                );
            }
            continue;
        }
        if half_pending {
            flush(
                &mut total,
                &mut group,
                &mut last_rank,
                &mut last_mag,
                &mut half_pending,
                out,
            );
        }
        prev_digits = None;
        prev_decimal = false;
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
            flush(
                &mut total,
                &mut group,
                &mut last_rank,
                &mut last_mag,
                &mut half_pending,
                out,
            );
            group = val;
            last_rank = rank;
        }
        if ends_punct {
            flush(
                &mut total,
                &mut group,
                &mut last_rank,
                &mut last_mag,
                &mut half_pending,
                out,
            );
        }
    }
    flush(
        &mut total,
        &mut group,
        &mut last_rank,
        &mut last_mag,
        &mut half_pending,
        out,
    );
}

fn number_regex() -> &'static Regex {
    static NUMBERS: OnceLock<Regex> = OnceLock::new();
    NUMBERS.get_or_init(|| Regex::new(r"[+-]?\d+(?:[.,:/-]\d+)*").expect("number regex"))
}

fn scaled_magnitude_regex() -> &'static Regex {
    static SCALED: OnceLock<Regex> = OnceLock::new();
    SCALED.get_or_init(|| {
        Regex::new(
            r"(?i)\b(\d+(?:[.,]\d+)?)\s*(тыс\.?|тысяч[аи]?|млн|миллион(?:а|ов)?|млрд|миллиард(?:а|ов)?|thousand|million|billion)\b",
        )
        .expect("scaled magnitude regex")
    })
}

fn magnitude_multiplier(unit: &str) -> Option<f64> {
    let low = unit.trim().trim_end_matches('.').to_lowercase();
    if low.starts_with("тыс") || low == "thousand" {
        Some(1_000.0)
    } else if low == "млн" || low.starts_with("миллион") || low == "million" {
        Some(1_000_000.0)
    } else if low == "млрд" || low.starts_with("миллиард") || low == "billion" {
        Some(1_000_000_000.0)
    } else {
        None
    }
}

fn parse_scaled_value(num_str: &str, unit: &str) -> Option<String> {
    let mult = magnitude_multiplier(unit)?;
    let num: f64 = num_str.replace(',', ".").parse().ok()?;
    let val = (num * mult).round();
    if val.is_finite() && val >= 0.0 && val <= u64::MAX as f64 {
        Some((val as u64).to_string())
    } else {
        None
    }
}

fn normalize_digit_dashes(text: &str) -> String {
    static DASHES: OnceLock<Regex> = OnceLock::new();
    let re = DASHES.get_or_init(|| Regex::new(r"(\d)\s*[–—]\s*(\d)").expect("digit dash regex"));
    re.replace_all(text, "$1-$2").into_owned()
}

fn insert_range_parts(token: &str, numbers: &mut HashSet<String>) {
    for sep in ['-', '/'] {
        if let Some((a, b)) = token.split_once(sep) {
            if !b.contains(sep) && !a.is_empty() && !b.is_empty() {
                numbers.insert(a.to_owned());
                numbers.insert(b.to_owned());
            }
        }
    }
}

fn range_parts_supported(token: &str, numbers: &HashSet<String>) -> bool {
    for sep in ['-', '/'] {
        if let Some((a, b)) = token.split_once(sep) {
            if !b.contains(sep) && !a.is_empty() && !b.is_empty() {
                return numbers.contains(a) && numbers.contains(b);
            }
        }
    }
    false
}

pub(crate) fn numeric_tokens(text: &str) -> HashSet<String> {
    let clean = normalize_digit_dashes(&scrub_internal_markers(text));
    number_regex()
        .find_iter(&clean)
        .map(|m| m.as_str().trim().replace(',', "."))
        .collect()
}

pub(crate) fn numbers_supported_with_speakers(item: &str, source: &str, speakers: &[&str]) -> bool {
    static GROUPED: OnceLock<Regex> = OnceLock::new();
    static CLOCK_MIN: OnceLock<Regex> = OnceLock::new();
    static CLOCK_HOUR: OnceLock<Regex> = OnceLock::new();
    let re = number_regex();
    let re_scaled = scaled_magnitude_regex();
    let re_grouped =
        GROUPED.get_or_init(|| Regex::new(r"\b\d{1,3}(?:\s+\d{3})+\b").expect("grouped regex"));
    let re_clock_min = CLOCK_MIN.get_or_init(|| {
        Regex::new(r"(?i)\b(\d{1,2})\s*час(?:а|ов)?\s+(\d{1,2})\s*минут\b")
            .expect("clock min regex")
    });
    let re_clock_hour = CLOCK_HOUR
        .get_or_init(|| Regex::new(r"(?i)\b(\d{1,2})\s*час(?:а|ов)?\b").expect("clock hour regex"));

    let clean_item = normalize_digit_dashes(&scrub_internal_markers(item));
    let combined_source = if speakers.is_empty() {
        source.to_owned()
    } else {
        format!("{source} {}", speakers.join(" "))
    };
    let clean_source = normalize_digit_dashes(&scrub_internal_markers(&combined_source));

    let mut numbers: HashSet<String> = HashSet::new();
    for m in re.find_iter(&clean_source) {
        let tok = m.as_str().trim().replace(',', ".");
        insert_range_parts(&tok, &mut numbers);
        if tok.contains('.') {
            for part in tok.split('.') {
                if !part.is_empty() {
                    numbers.insert(part.to_owned());
                }
            }
        }
        numbers.insert(tok);
    }
    for cap in re_scaled.captures_iter(&clean_source) {
        if let Some(scaled) = parse_scaled_value(&cap[1], &cap[2]) {
            numbers.insert(scaled);
        }
    }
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
    collect_word_numbers(&clean_source, &mut numbers);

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

    let mut scaled_ranges: Vec<(usize, usize)> = Vec::new();
    for cap in re_scaled.captures_iter(&clean_item) {
        let m = cap.get(0).expect("full match");
        let num_m = cap.get(1).expect("num match");
        if let Some(scaled) = parse_scaled_value(num_m.as_str(), &cap[2]) {
            if !numbers.contains(&scaled) {
                return false;
            }
            scaled_ranges.push((m.start(), m.end()));
        }
    }

    let digits_ok = re.find_iter(&clean_item).all(|m| {
        if grouped_ranges
            .iter()
            .any(|&(s, e)| m.start() >= s && m.end() <= e)
            || scaled_ranges
                .iter()
                .any(|&(s, e)| m.start() >= s && m.end() <= e)
        {
            return true;
        }
        let token = m.as_str().trim().replace(',', ".");
        numbers.contains(&token)
            || range_parts_supported(&token, &numbers)
            || date_token_supported(&token, &numbers, &norm_source)
            || time_token_supported_as_words(&token, &norm_source)
    });
    if !digits_ok {
        return false;
    }
    let norm_item = text::normalize(&clean_item);
    let item_words: Vec<&str> = norm_item.split_whitespace().collect();
    item_words.iter().enumerate().all(|(i, tok)| {
        if tok.starts_with("втор")
            && item_words
                .get(i + 1)
                .is_some_and(|next| next.starts_with("половин"))
        {
            return true;
        }
        russian_ordinal_ge2(tok).is_none_or(|n| numbers.contains(&n.to_string()))
    })
}

fn date_token_supported(token: &str, numbers: &HashSet<String>, norm_source: &str) -> bool {
    const MONTHS: [&[&str]; 12] = [
        &["январ", "january"],
        &["феврал", "february"],
        &["март", "march"],
        &["апрел", "april"],
        &["мая", "мае", "май", "маю", "may"],
        &["июн", "june"],
        &["июл", "july"],
        &["август", "august"],
        &["сентябр", "september"],
        &["октябр", "october"],
        &["ноябр", "november"],
        &["декабр", "december"],
    ];
    let parts: Vec<&str> = token.split('.').collect();
    if !(parts.len() == 2 || parts.len() == 3) {
        return false;
    }
    let (Ok(day), Ok(month)) = (parts[0].parse::<u8>(), parts[1].parse::<u8>()) else {
        return false;
    };
    if !(1..=31).contains(&day) || !(1..=12).contains(&month) {
        return false;
    }
    let day_ok = numbers.contains(parts[0]) || numbers.contains(&day.to_string());
    let month_ok = numbers.contains(parts[1])
        || numbers.contains(&month.to_string())
        || MONTHS[(month - 1) as usize]
            .iter()
            .any(|stem| text::contains_prefix_phrase_normalized(norm_source, stem));
    let year_ok = parts.get(2).is_none_or(|y| {
        y.len() == 4 && y.chars().all(|c| c.is_ascii_digit()) && numbers.contains(*y)
    });
    day_ok && month_ok && year_ok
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
    // В речи время называют словами: «на одиннадцать часов», «в десять тридцать», «до восьми вечера».
    let tokens: Vec<&str> = norm_source.split_whitespace().collect();
    let number = |i: usize| -> Option<u32> {
        tokens.get(i).and_then(|token| {
            token
                .parse()
                .ok()
                .or_else(|| russian_word_number(token).and_then(|value| u32::try_from(value).ok()))
        })
    };
    let at = |i: usize, value: u8| number(i) == Some(u32::from(value));
    if (1..tokens.len()).any(|i| {
        tokens[i].starts_with("час")
            && at(i - 1, h)
            && (m == 0 || (at(i + 1, m) && tokens.get(i + 2).is_some_and(|t| t.starts_with("мин"))))
    }) {
        return true;
    }
    // «В десять тридцать» различаем от счёта («двадцать тридцать стульев») по предлогу времени.
    const PREPS: &[&str] = &["в", "во", "на", "к", "ко", "до", "с", "со", "после"];
    if (1..tokens.len().saturating_sub(1))
        .any(|i| PREPS.contains(&tokens[i - 1]) && at(i, h) && at(i + 1, m))
    {
        return true;
    }
    m == 0
        && (0..tokens.len().saturating_sub(1)).any(|i| {
            let Some(spoken) = number(i) else {
                return false;
            };
            let part = tokens[i + 1];
            let same = spoken == u32::from(h);
            let evening = spoken + 12 == u32::from(h);
            (EVENING.contains(&part) && (same || evening))
                || (MORNING.contains(&part) && same)
                || (NIGHT.contains(&part) && (same || evening))
        })
}

const EVENING: &[&str] = &["вечера", "вечер", "вечеру", "вечером"];
const MORNING: &[&str] = &["утра", "утро", "утру", "утром"];
const NIGHT: &[&str] = &["ночи", "ночь", "ночью"];

fn utterance_has_time_cue(text: &str) -> bool {
    static TIME_CUE: OnceLock<Regex> = OnceLock::new();
    let re = TIME_CUE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:\b\d{1,2}:\d{2}\b|\b(?:в|во|на|к|ко|до)\s+\d{1,2}\.\d{2}\b|\bчас(?:а|ов|у)?\b|\bминут|\b(?:утра|утру|утром|вечера|вечером|ночи)\b)",
        )
        .expect("utterance time cue regex")
    });
    if re.is_match(text) {
        return true;
    }
    let norm = text::normalize(text);
    let tokens: Vec<&str> = norm.split_whitespace().collect();
    const PREPS: &[&str] = &["в", "во", "на", "к", "ко", "до", "с", "со", "после"];
    let is_num = |t: &str| {
        t.parse::<u8>().is_ok_and(|v| v <= 59) || russian_word_number(t).is_some_and(|v| v <= 59)
    };
    (1..tokens.len().saturating_sub(1))
        .any(|i| PREPS.contains(&tokens[i - 1]) && is_num(tokens[i]) && is_num(tokens[i + 1]))
}

/// Приоритет реплики с полным совпадением даты и времени не даёт раннему обсуждению вытеснить финальное назначение.
pub(crate) fn find_date_time_turn(item_text: &str, utterances: &[Utterance]) -> Option<usize> {
    static DATE_RE: OnceLock<Regex> = OnceLock::new();
    static TIME_RE: OnceLock<Regex> = OnceLock::new();
    let date_re = DATE_RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:\b(?:\d{1,2}\s+)?(?:январ[ьяюе]|феврал[ьяюе]|март[ауе]?|апрел[ьяюе]|ма[йяюе]|июн[ьяюе]|июл[ьяюе]|август[ауе]?|сентябр[ьяюе]|октябр[ьяюе]|ноябр[ьяюе]|декабр[ьяюе]|january|february|march|april|may|june|july|august|september|october|november|december)(?:\s+\d{4})?\b|\b(?:0?[1-9]|[12]\d|3[01])[./-](?:0?[1-9]|1[0-2])(?:[./-](?:\d{2}|\d{4}))?\b|\b(?:понедельник[ауом]?|вторник[ауом]?|сред[ауыеой]+|четверг[ауом]?|пятниц[ауыеей]+|суббот[ауыеой]+|воскресень[еяюем]+|monday|tuesday|wednesday|thursday|friday|saturday|sunday)\b)",
        )
        .expect("date span regex")
    });
    let time_re = TIME_RE.get_or_init(|| {
        Regex::new(
            r"(?i)(?:\b\d{1,2}:\d{2}\b|\b(?:в|во|на|к|ко|до)\s+\d{1,2}\.\d{2}\b|\b(?:в|во|на|к|ко|до)\s+(?:\d{1,2}|один\w*|дв\w+|тр\w+|четыр\w+|пят\w+|шест\w+|сем\w+|восем\w+|девят\w+|десят\w+)\s*(?:час\w*|утр\w*|вечер\w*|дня|ночи)\b)",
        )
        .expect("time span regex")
    });
    let clean = scrub_internal_markers(item_text);
    let dm = date_re.find(&clean)?;
    let tm = time_re
        .find_iter(&clean)
        .find(|m| m.end() <= dm.start() || m.start() >= dm.end())?;
    let date_slice = &clean[dm.start()..dm.end()];
    let time_slice = &clean[tm.start()..tm.end()];
    let probe = format!("{date_slice} {time_slice}");
    let date_stems: HashSet<String> = text::stem_set(date_slice)
        .into_iter()
        .filter(|s| s.chars().any(char::is_alphabetic))
        .collect();

    utterances
        .iter()
        .enumerate()
        .filter(|(_, u)| {
            let txt = u.text.trim();
            !txt.is_empty()
                && !decision_rejected(txt)
                && !reversal_signal(txt)
                && utterance_has_time_cue(txt)
                && (date_stems.is_empty() || !date_stems.is_disjoint(&text::stem_set(txt)))
                && numbers_supported_with_speakers(&probe, txt, &[])
        })
        .map(|(idx, _)| idx)
        .next_back()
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

pub(crate) fn status_quo_revert(source: &str) -> bool {
    let norm = text::normalize(source);
    [
        "как раньше",
        "по старому",
        "как обычно",
        "по прежнему",
        "ничего не убираем",
        "keep as before",
        "as usual",
    ]
    .iter()
    .any(|p| text::contains_phrase_normalized(&norm, p))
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
            && !super::evidence::cancelled_after(i, context, topic, "", utterances)
    })
}

pub(super) fn has_explicit_condition_cue(clean: &str) -> bool {
    let norm = text::normalize(clean);
    if norm.is_empty() || norm.starts_with("если что") {
        return false;
    }
    let words: Vec<&str> = norm.split_whitespace().collect();
    if [
        "при условии",
        "пока не",
        "до тех пор",
        "в обмен",
        "при наличии",
        "при подтверждении",
        "если",
        "кроме",
        "только",
        "после",
        "без",
        "if",
        "unless",
        "except",
        "until",
        "provided",
        "closed",
        "limit",
    ]
    .iter()
    .any(|cue| text::contains_phrase_normalized(&norm, cue))
    {
        return true;
    }
    let has_pri_clause = words.windows(2).any(|w| {
        w[0] == "при" && !matches!(w[1], "чем" | "том" | "этом") && w[1].chars().count() >= 3
    });
    has_pri_clause
        || words
            .iter()
            .any(|w| w.starts_with("закрыт") || w.starts_with("лимит") || w.starts_with("огранич"))
}

pub(crate) fn condition_supported(cond: &str, source_text: &str, speakers: &[&str]) -> bool {
    let clean = cond.trim();
    if clean.is_empty()
        || clean.contains('?')
        || clean.chars().count() > 100
        || clean.split_whitespace().count() > 15
        || !has_explicit_condition_cue(clean)
        || !numbers_supported_with_speakers(clean, source_text, speakers)
    {
        return false;
    }
    let cond_stems = text::stem_set(clean);
    if cond_stems.is_empty() {
        return false;
    }
    let src_stems = text::stem_set(source_text);
    let hits = cond_stems.intersection(&src_stems).count();
    if cond_stems.len() <= 2 {
        hits == cond_stems.len()
    } else {
        hits * 3 >= cond_stems.len() * 2
    }
}

pub(crate) fn strip_ungrounded_condition(
    text: &str,
    window_text: &str,
    window_speakers: &[&str],
) -> String {
    let trimmed = text.trim();
    for tag in [" (условие: ", " (condition: "] {
        if let Some(pos) = trimmed.rfind(tag) {
            if let Some(cond) = trimmed[pos + tag.len()..].strip_suffix(')') {
                if !condition_supported(cond, window_text, window_speakers) {
                    return trimmed[..pos].trim_end().to_owned();
                }
            }
        }
    }
    text.to_owned()
}

#[cfg(test)]
#[path = "rules_tests.rs"]
mod tests;
