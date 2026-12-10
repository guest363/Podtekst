use std::collections::HashSet;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};
use unicode_normalization::UnicodeNormalization;

use crate::error::SummaryError;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Utterance {
    #[serde(default)]
    pub start: f64,
    #[serde(default)]
    pub end: f64,
    #[serde(default)]
    pub speaker: String,
    #[serde(default)]
    pub text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Transcript {
    #[serde(default)]
    pub utterances: Vec<Utterance>,
}

impl Transcript {
    pub fn from_json(json: &str) -> Result<Self, SummaryError> {
        Ok(serde_json::from_str(json)?)
    }

    pub fn non_empty_texts(&self) -> impl Iterator<Item = &str> {
        self.utterances
            .iter()
            .map(|u| u.text.trim())
            .filter(|t| !t.is_empty())
    }

    pub fn full_text(&self) -> String {
        self.non_empty_texts().collect::<Vec<_>>().join("\n")
    }

    pub fn total_chars(&self) -> usize {
        self.non_empty_texts().map(|t| t.chars().count()).sum()
    }
}

pub fn lexical_window(full: &str, max: usize, head: usize, middle: usize, tail: usize) -> String {
    let chars: Vec<char> = full.chars().collect();
    if chars.len() <= max {
        return full.to_owned();
    }
    let mid_start = (chars.len() / 2).saturating_sub(middle / 2);
    let mid_end = mid_start + middle;
    let head_s: String = chars[..head.min(chars.len())].iter().collect();
    let middle_s: String = chars[mid_start..mid_end.min(chars.len())].iter().collect();
    let tail_s: String = chars[chars.len().saturating_sub(tail)..].iter().collect();
    [head_s, middle_s, tail_s].join("\n")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    Ru,
    En,
    Other,
}

impl Language {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ru => "ru",
            Self::En => "en",
            Self::Other => "other",
        }
    }
}

pub fn normalize(input: &str) -> String {
    let composed: String = input.nfc().collect();
    let lowered = composed.to_lowercase();
    let mut out = String::with_capacity(lowered.len());
    let mut pending_space = false;
    for ch in lowered.chars() {
        let ch = if ch == 'ё' { 'е' } else { ch };
        let keep = if ch.is_ascii() {
            ch.is_ascii_alphanumeric()
        } else if ('\u{0400}'..='\u{052F}').contains(&ch) {
            true
        } else {
            ch.is_alphanumeric()
        };
        if keep {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            out.push(ch);
            pending_space = false;
        } else {
            pending_space = true;
        }
    }
    out
}

fn stopwords() -> &'static HashSet<&'static str> {
    static STOP: OnceLock<HashSet<&'static str>> = OnceLock::new();
    STOP.get_or_init(|| {
        include_str!("../stopwords-v1.txt")
            .lines()
            .map(str::trim)
            .filter(|w| !w.is_empty())
            .collect()
    })
}

pub fn is_stopword(norm: &str) -> bool {
    stopwords().contains(norm)
}

pub fn tokens(input: &str) -> Vec<String> {
    normalize(input)
        .split_whitespace()
        .filter(|t| t.chars().count() >= 3 && !stopwords().contains(*t))
        .map(str::to_owned)
        .collect()
}

pub fn token_set(input: &str) -> HashSet<String> {
    tokens(input).into_iter().collect()
}

/// Грубый стем для русской морфологии: первые 5 кириллических / 4 латинских
/// символа. Достаточно для «обновить»/«обновлю», не ломает числа и даты.
pub fn stem_token(token: &str) -> String {
    let mut chars = token.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let take = if first.is_ascii_alphabetic() {
        4
    } else if first.is_alphabetic() {
        5
    } else {
        return token.to_owned();
    };
    token.chars().take(take).collect()
}

pub fn stem_set(input: &str) -> HashSet<String> {
    token_set(input)
        .into_iter()
        .map(|token| stem_token(&token))
        .collect()
}

/// Стем-матч группы: токен начинается со стема, фраза — точная с пробелами.
pub fn stem_hit(normalized: &str, stem: &str) -> bool {
    let tokens: Vec<&str> = normalized.split_whitespace().collect();
    stem_hit_tokens(normalized, &tokens, stem)
}

pub fn stem_hit_tokens(normalized: &str, tokens: &[&str], stem: &str) -> bool {
    if stem.contains(' ') {
        phrase_in(normalized, stem)
    } else {
        tokens.iter().any(|token| token.starts_with(stem))
    }
}

fn phrase_in(haystack: &str, needle: &str) -> bool {
    for (start, _) in haystack.match_indices(needle) {
        let end = start + needle.len();
        let before = start == 0 || haystack.as_bytes()[start - 1] == b' ';
        let after = end == haystack.len() || haystack.as_bytes()[end] == b' ';
        if before && after {
            return true;
        }
    }
    false
}

fn edit_distance_is_one(a: &str, b: &str) -> bool {
    let ac: Vec<char> = a.chars().collect();
    let bc: Vec<char> = b.chars().collect();
    let diff = ac.len().abs_diff(bc.len());
    if diff > 1 || ac.is_empty() || bc.is_empty() {
        return false;
    }
    // Падежные окончания русских имён («Сергея»/«Сергей», «Олега»/«Олег») отличаются в конце:
    // исправляем только внутренние опечатки корня с общим хвостом >= 2 символов.
    let suffix_match = ac
        .iter()
        .rev()
        .zip(bc.iter().rev())
        .take_while(|(x, y)| x == y)
        .count();
    if suffix_match < 2 {
        return false;
    }
    if diff == 0 {
        return ac.iter().zip(&bc).filter(|(x, y)| x != y).count() == 1;
    }
    let (short, long) = if ac.len() < bc.len() {
        (&ac[..], &bc[..])
    } else {
        (&bc[..], &ac[..])
    };
    let (mut i, mut j, mut skipped) = (0usize, 0usize, false);
    while i < short.len() && j < long.len() {
        if short[i] == long[j] {
            i += 1;
            j += 1;
        } else if skipped {
            return false;
        } else {
            skipped = true;
            j += 1;
        }
    }
    true
}

fn preserve_initial_case(template: &str, replacement: &str) -> String {
    let first_upper = template.chars().next().is_some_and(char::is_uppercase);
    if !first_upper {
        return replacement.to_owned();
    }
    let mut out = String::with_capacity(replacement.len());
    for (idx, ch) in replacement.chars().enumerate() {
        if idx == 0 {
            out.extend(ch.to_uppercase());
        } else {
            out.push(ch);
        }
    }
    out
}

fn respell_word(
    core: &str,
    speaker_vocab: &[(String, String)],
    aliases: &[(String, String)],
) -> Option<String> {
    const PREFIX_FIXES: &[(&str, &str)] = &[
        ("постгрис", "постгрес"),
        ("кубирнет", "кубернет"),
        ("кабернет", "кубернет"),
    ];
    let lower = core.to_lowercase();
    for (wrong, right) in PREFIX_FIXES {
        if let Some(suffix) = lower.strip_prefix(wrong) {
            return Some(preserve_initial_case(core, &format!("{right}{suffix}")));
        }
    }
    let norm = normalize(core);
    for (alias_norm, canon) in aliases {
        if &norm == alias_norm {
            return Some(canon.clone());
        }
    }
    // Сопоставляем только слова с заглавной буквы длиной >= 5, чтобы не трогать обычную лексику.
    let first_upper = core.chars().next().is_some_and(char::is_uppercase);
    if !first_upper || core.chars().count() < 5 || speaker_vocab.is_empty() {
        return None;
    }
    let first = norm.chars().next()?;
    let mut matched: Option<&str> = None;
    for (canon, canon_norm) in speaker_vocab {
        if canon_norm == &norm {
            return None;
        }
        if !canon_norm.starts_with(first) {
            continue;
        }
        if edit_distance_is_one(&norm, canon_norm) {
            if matched.is_some() {
                return None;
            }
            matched = Some(canon.as_str());
        }
    }
    matched.map(ToOwned::to_owned)
}

/// Мягко нормализует частые ASR-опечатки имён спикеров и ИТ-терминов в копии стенограммы,
/// не изменяя исходные реплики на диске.
pub fn respell_transcript(transcript: &Transcript) -> Transcript {
    respell_transcript_with_hotwords(transcript, &[])
}

/// Дополняет словарь нормализации персональными и пресетными hotwords вида `алиас => Термин`
/// или каноничными терминами.
pub fn respell_transcript_with_hotwords(
    transcript: &Transcript,
    hotwords: &[String],
) -> Transcript {
    let mut seen_norm = HashSet::new();
    let mut vocab: Vec<(String, String)> = Vec::new();
    let mut push_canon = |raw: &str| {
        for raw_word in raw.split_whitespace() {
            let trimmed = raw_word.trim_matches(|c: char| !c.is_alphabetic());
            if trimmed.chars().count() < 4
                || !trimmed.chars().next().is_some_and(char::is_uppercase)
            {
                continue;
            }
            let norm = normalize(trimmed);
            if !norm.is_empty() && seen_norm.insert(norm.clone()) {
                vocab.push((trimmed.to_owned(), norm));
            }
        }
    };
    for u in &transcript.utterances {
        push_canon(&u.speaker);
    }
    let mut aliases: Vec<(String, String)> = Vec::new();
    for entry in hotwords {
        if let Some((alias, canon)) = entry.split_once("=>") {
            let alias_norm = normalize(alias);
            let canon = canon.trim();
            if !alias_norm.is_empty() && !alias_norm.contains(' ') && !canon.is_empty() {
                aliases.push((alias_norm, canon.to_owned()));
            }
            push_canon(canon);
        } else {
            push_canon(entry);
        }
    }

    let utterances = transcript
        .utterances
        .iter()
        .map(|u| {
            let mut out = String::with_capacity(u.text.len());
            let mut pos = 0usize;
            for (idx, ch) in u.text.char_indices() {
                if !ch.is_whitespace() {
                    continue;
                }
                if pos < idx {
                    push_respelled_token(&u.text[pos..idx], &vocab, &aliases, &mut out);
                }
                out.push(ch);
                pos = idx + ch.len_utf8();
            }
            if pos < u.text.len() {
                push_respelled_token(&u.text[pos..], &vocab, &aliases, &mut out);
            }
            Utterance {
                start: u.start,
                end: u.end,
                speaker: u.speaker.clone(),
                text: out,
            }
        })
        .collect();
    Transcript { utterances }
}

fn push_respelled_token(
    token: &str,
    vocab: &[(String, String)],
    aliases: &[(String, String)],
    out: &mut String,
) {
    let start_byte = token
        .char_indices()
        .find(|(_, c)| c.is_alphabetic())
        .map(|(i, _)| i);
    let Some(start) = start_byte else {
        out.push_str(token);
        return;
    };
    let end = token
        .char_indices()
        .rev()
        .find(|(_, c)| c.is_alphabetic())
        .map(|(i, c)| i + c.len_utf8())
        .unwrap_or(token.len());
    out.push_str(&token[..start]);
    let core = &token[start..end];
    if let Some(fixed) = respell_word(core, vocab, aliases) {
        out.push_str(&fixed);
    } else {
        out.push_str(core);
    }
    out.push_str(&token[end..]);
}

fn is_normalized(input: &str) -> bool {
    let mut prev_space = true;
    for ch in input.chars() {
        if ch == ' ' {
            if prev_space {
                return false;
            }
            prev_space = true;
            continue;
        }
        let ok = if ch.is_ascii() {
            ch.is_ascii_lowercase() || ch.is_ascii_digit()
        } else {
            ch != 'ё' && ch.is_lowercase() && ch.is_alphanumeric()
        };
        if !ok {
            return false;
        }
        prev_space = false;
    }
    !prev_space
}

pub fn contains_phrase_normalized(normalized: &str, phrase: &str) -> bool {
    if is_normalized(phrase) {
        return phrase_in(normalized, phrase);
    }
    let phrase = normalize(phrase);
    !phrase.is_empty() && phrase_in(normalized, &phrase)
}

pub fn contains_prefix_phrase_normalized(normalized: &str, prefix_phrase: &str) -> bool {
    let owned;
    let needle = if is_normalized(prefix_phrase) {
        prefix_phrase
    } else {
        owned = normalize(prefix_phrase);
        &owned
    };
    if needle.is_empty() {
        return false;
    }
    normalized
        .match_indices(needle)
        .any(|(start, _)| start == 0 || normalized.as_bytes()[start - 1] == b' ')
}

pub fn language_of(text: &str) -> Language {
    language_with(text, 0.60, 0.80, 0.10)
}

pub fn language_with(text: &str, ru_cyrillic: f64, en_latin: f64, en_cyrillic: f64) -> Language {
    let mut cyrillic = 0usize;
    let mut latin = 0usize;
    let mut letters = 0usize;
    for ch in text.chars() {
        if ('\u{0400}'..='\u{052F}').contains(&ch) {
            letters += 1;
            cyrillic += 1;
        } else if ch.is_ascii() {
            if ch.is_ascii_alphabetic() {
                letters += 1;
                latin += 1;
            }
        } else if ch.is_alphabetic() {
            letters += 1;
        }
    }
    if letters == 0 {
        return Language::Other;
    }
    let cyr = cyrillic as f64 / letters as f64;
    let lat = latin as f64 / letters as f64;
    if cyr >= ru_cyrillic {
        Language::Ru
    } else if lat >= en_latin && cyr < en_cyrillic {
        Language::En
    } else {
        Language::Other
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Style {
    #[serde(rename = "monologue")]
    Monologue,
    #[serde(rename = "dialogue")]
    Dialogue,
    #[serde(rename = "multi-party")]
    MultiParty,
}

impl Style {
    pub fn from_speakers(n_speakers: usize) -> Self {
        match n_speakers {
            0 | 1 => Self::Monologue,
            2 => Self::Dialogue,
            _ => Self::MultiParty,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Monologue => "monologue",
            Self::Dialogue => "dialogue",
            Self::MultiParty => "multi-party",
        }
    }
}

pub(crate) fn prune_far_turn_cluster<F>(
    mut turns: Vec<usize>,
    item_text: &str,
    text_for: F,
) -> Vec<usize>
where
    F: Fn(usize) -> String,
{
    turns.sort_unstable();
    turns.dedup();
    if turns.len() <= 1 || turns[turns.len() - 1] - turns[0] <= 40 {
        return turns;
    }
    let item_stems: std::collections::HashSet<String> = stem_set(item_text)
        .into_iter()
        .filter(|s| s.chars().count() >= 4)
        .collect();
    let item_nums = crate::grounding::numeric_tokens(item_text);
    let turn_data: Vec<(
        std::collections::HashSet<String>,
        std::collections::HashSet<String>,
    )> = turns
        .iter()
        .map(|&t| {
            let txt = text_for(t);
            let st = stem_set(&txt);
            let nm = crate::grounding::numeric_tokens(&txt);
            (st, nm)
        })
        .collect();
    // Приоритет — кластер с точными числами и темой пункта, а размер кластера лишь тай-брейкер,
    // чтобы длинное раннее обсуждение без нужных дат не вытесняло позднюю реплику-источник.
    let mut best = (0usize, 0usize, 0usize, turns[0]);
    for (i, &start) in turns.iter().enumerate() {
        let end = start + 40;
        let mut count = 0usize;
        let mut overlap = 0usize;
        let mut hit_nums: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for (offset, &t) in turns[i..].iter().enumerate() {
            if t > end {
                break;
            }
            let (st, nm) = &turn_data[i + offset];
            count += 1;
            overlap += st.intersection(&item_stems).count();
            for n in &item_nums {
                if nm.contains(n) {
                    hit_nums.insert(n.as_str());
                }
            }
        }
        let num_hits = hit_nums.len();
        let cand = (num_hits * 3 + overlap, count, usize::MAX - i, start);
        if cand > best {
            best = cand;
        }
    }
    let w_start = best.3;
    let w_end = w_start + 40;
    let mut core_stems = item_stems;
    let mut core_nums: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for (idx, &t) in turns.iter().enumerate() {
        if (w_start..=w_end).contains(&t) {
            core_stems.extend(
                turn_data[idx]
                    .0
                    .iter()
                    .filter(|s| s.chars().count() >= 4)
                    .cloned(),
            );
            for n in &turn_data[idx].1 {
                core_nums.insert(n.as_str());
            }
        }
    }
    let missing_nums: std::collections::HashSet<&str> = item_nums
        .iter()
        .map(String::as_str)
        .filter(|n| !core_nums.contains(*n))
        .collect();
    turns
        .into_iter()
        .enumerate()
        .filter(|&(idx, t)| {
            if (w_start..=w_end).contains(&t) {
                return true;
            }
            let t_nums = &turn_data[idx].1;
            if !missing_nums.is_empty() && t_nums.iter().any(|n| missing_nums.contains(n.as_str()))
            {
                return true;
            }
            // Если ядро уже покрывает все числа тезиса, далёкие реплики с чужими датами/числами не склеиваем.
            let has_item_num =
                !item_nums.is_empty() && t_nums.iter().any(|n| item_nums.contains(n));
            let conflicting_nums = !item_nums.is_empty()
                && missing_nums.is_empty()
                && !has_item_num
                && !t_nums.is_empty();
            !conflicting_nums
                && turn_data[idx]
                    .0
                    .iter()
                    .filter(|s| s.chars().count() >= 4 && core_stems.contains(*s))
                    .count()
                    >= 2
        })
        .map(|(_, t)| t)
        .collect()
}

pub(crate) fn top_relevant_turns(
    turns: &mut Vec<usize>,
    item_text: &str,
    utterances: &[Utterance],
    cap: usize,
) {
    turns.sort_unstable();
    turns.dedup();
    if turns.len() <= cap {
        return;
    }
    let dt_turn = crate::grounding::find_date_time_turn(item_text, utterances);
    let item_nums = crate::grounding::numeric_tokens(item_text);
    let item_stems = stem_set(item_text);
    let mut scored: Vec<(usize, usize)> = turns
        .iter()
        .map(|&t| {
            let txt = utterances
                .get(t)
                .map(|u| u.text.as_str())
                .unwrap_or_default();
            let t_nums = crate::grounding::numeric_tokens(txt);
            let num_hits = item_nums.iter().filter(|n| t_nums.contains(*n)).count();
            let stem_hits = item_stems.intersection(&stem_set(txt)).count();
            let dt_bonus = if dt_turn == Some(t) { 100 } else { 0 };
            let takeover_bonus = if crate::extract::has_self_takeover(txt) {
                50
            } else {
                0
            };
            (dt_bonus + takeover_bonus + num_hits * 3 + stem_hits, t)
        })
        .collect();
    scored.sort_unstable_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    *turns = scored.into_iter().take(cap).map(|(_, t)| t).collect();
    turns.sort_unstable();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_folds_case_yo_punctuation_and_decomposed_cyrillic() {
        assert_eq!(normalize("  ЁЖИК, «тест»!  "), "ежик тест");
        assert_eq!(normalize("И\u{0306} е\u{0308}"), "й е");
    }

    #[test]
    fn tokens_drop_short_and_stopwords() {
        assert_eq!(tokens("Я и ты решили задачу"), vec!["решили", "задачу"]);
    }

    #[test]
    fn stems_match_russian_and_latin_inflections() {
        let a = stem_set("обновить доделать документацию");
        let b = stem_set("обновлю доделаю документацию");
        assert!(a.intersection(&b).count() >= 2, "{a:?} != {b:?}");
        assert_eq!(stem_token("updated"), stem_token("update"));
    }

    #[test]
    fn language_thresholds() {
        assert_eq!(language_of("Привет, коллеги"), Language::Ru);
        assert_eq!(language_of("Hello colleagues"), Language::En);
        assert_eq!(language_of("Hello коллеги"), Language::Other);
        assert_eq!(language_of("123 !"), Language::Other);
    }

    #[test]
    fn window_keeps_head_middle_tail() {
        let text: String = ('а'..='я').cycle().take(30_000).collect();
        let window = lexical_window(&text, 24_000, 10_000, 8_000, 6_000);
        assert_eq!(window.chars().count(), 24_002);
        assert!(window.contains('\n'));
    }

    #[test]
    fn prune_far_turn_cluster_and_top_relevant_prefer_matching_numbers() {
        let mut utterances: Vec<Utterance> = (0..=90)
            .map(|i| Utterance {
                start: i as f64,
                end: i as f64 + 1.0,
                speaker: "Анна".into(),
                text: "Очередная рабочая реплика по плану.".into(),
            })
            .collect();
        utterances[5].text = "Проверили договор от 10.04.2025 на встрече.".into();
        utterances[6].text = "Обсудили перенос раздела и регламент.".into();
        utterances[7].text = "Отложили выбор формата документа.".into();
        utterances[80].text = "Следующая сессия назначена на 15 мая 2026 года в 14:00.".into();

        let item = "Назначить следующую сессию на 15 мая 2026 года в 14:00";
        assert_eq!(
            prune_far_turn_cluster(vec![5, 6, 7, 80], item, |t| utterances[t].text.clone()),
            vec![80]
        );
        let kept = prune_far_turn_cluster(
            vec![5, 6, 7, 80],
            "Сопоставить регламент 10.04.2025 и дату 15 мая 2026",
            |t| utterances[t].text.clone(),
        );
        assert!(kept.contains(&80), "{kept:?}");

        let mut ranked = vec![5, 6, 7, 80];
        top_relevant_turns(&mut ranked, item, &utterances, 3);
        assert!(ranked.contains(&80), "{ranked:?}");
    }

    #[test]
    fn respell_fixes_capitalized_speaker_typos_and_tech_terms() {
        let src = Transcript {
            utterances: vec![
                Utterance {
                    start: 0.0,
                    end: 1.0,
                    speaker: "Борис".into(),
                    text: "Барис проверил баг и миграцию Постгриса.".into(),
                },
                Utterance {
                    start: 1.0,
                    end: 2.0,
                    speaker: "Кирилл".into(),
                    text: "Керилл даст доступ к Кубирнетису, а борис внизу не трогаем.".into(),
                },
            ],
        };
        let fixed = respell_transcript(&src);
        assert_eq!(
            fixed.utterances[0].text,
            "Борис проверил баг и миграцию Постгреса."
        );
        assert_eq!(
            fixed.utterances[1].text,
            "Кирилл даст доступ к Кубернетису, а борис внизу не трогаем."
        );
    }

    #[test]
    fn respell_applies_hotword_aliases_and_canonical_terms() {
        let src = Transcript {
            utterances: vec![Utterance {
                start: 0.0,
                end: 1.0,
                speaker: "Анна".into(),
                text: "Проверяем кликхаус и разворот Подтикст.".into(),
            }],
        };
        let hotwords = vec!["кликхаус => ClickHouse".to_string(), "Подтекст".to_string()];
        let fixed = respell_transcript_with_hotwords(&src, &hotwords);
        assert_eq!(
            fixed.utterances[0].text,
            "Проверяем ClickHouse и разворот Подтекст."
        );
    }

    #[test]
    fn respell_never_clobbers_russian_name_inflections() {
        let speakers = [
            "Сергей",
            "Иван",
            "Олег",
            "Михаил",
            "Екатерина",
            "Мария",
            "Артём",
            "Денис",
        ];
        let utterances = speakers
            .iter()
            .enumerate()
            .map(|(i, s)| Utterance {
                start: i as f64,
                end: i as f64 + 1.0,
                speaker: (*s).into(),
                text: String::new(),
            })
            .chain(std::iter::once(Utterance {
                start: 10.0,
                end: 11.0,
                speaker: "Олег".into(),
                text: "Закрыли претензии к Сергею, у Сергея отпуск; передали Ивану, спрашивали Михаила и Артёма про задачи для Екатерины, Марии и Дениса.".into(),
            }))
            .collect();
        let src = Transcript { utterances };
        let fixed = respell_transcript(&src);
        assert_eq!(
            fixed.utterances.last().unwrap().text,
            src.utterances.last().unwrap().text
        );
    }
}
