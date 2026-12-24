use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;

use crate::text;

use super::facts::scrub_internal_markers;
use super::word_numbers::{is_half_word, magnitude_rank, russian_word_number};

pub(super) fn collect_word_numbers(norm: &str, out: &mut HashSet<String>) {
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

pub(super) fn number_regex() -> &'static Regex {
    static NUMBERS: OnceLock<Regex> = OnceLock::new();
    NUMBERS.get_or_init(|| Regex::new(r"[+-]?\d+(?:[.,:/-]\d+)*").expect("number regex"))
}

pub(super) fn scaled_magnitude_regex() -> &'static Regex {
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

pub(super) fn parse_scaled_value(num_str: &str, unit: &str) -> Option<String> {
    let mult = magnitude_multiplier(unit)?;
    let num: f64 = num_str.replace(',', ".").parse().ok()?;
    let val = (num * mult).round();
    if val.is_finite() && val >= 0.0 && val <= u64::MAX as f64 {
        Some((val as u64).to_string())
    } else {
        None
    }
}

pub(super) fn normalize_digit_dashes(text: &str) -> String {
    static DASHES: OnceLock<Regex> = OnceLock::new();
    let re = DASHES.get_or_init(|| Regex::new(r"(\d)\s*[–—]\s*(\d)").expect("digit dash regex"));
    re.replace_all(text, "$1-$2").into_owned()
}

pub(super) fn insert_range_parts(token: &str, numbers: &mut HashSet<String>) {
    for sep in ['-', '/'] {
        if let Some((a, b)) = token.split_once(sep) {
            if !b.contains(sep) && !a.is_empty() && !b.is_empty() {
                numbers.insert(a.to_owned());
                numbers.insert(b.to_owned());
            }
        }
    }
}

pub(super) fn range_parts_supported(token: &str, numbers: &HashSet<String>) -> bool {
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
