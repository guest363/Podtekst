use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;

use crate::cues::decision_rejected;
use crate::text::{self, Utterance};

use super::decisions::reversal_signal;
use super::facts::scrub_internal_markers;
use super::numbers::{
    collect_word_numbers, insert_range_parts, normalize_digit_dashes, number_regex,
    parse_scaled_value, range_parts_supported, scaled_magnitude_regex,
};
use super::word_numbers::{russian_ordinal_ge2, russian_word_number};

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

pub(super) fn time_token_supported_as_words(token: &str, norm_source: &str) -> bool {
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
