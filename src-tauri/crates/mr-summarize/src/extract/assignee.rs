use crate::cues;
use crate::text;

use super::{
    infinitive, is_placeholder_name, known_name, person_matches, person_token_matches,
    person_tokens, TaskKind, FIRST_PERSON,
};

pub(crate) fn assignee_for(
    task_text: &str,
    support: Option<&str>,
    speaker: Option<&str>,
    known: &[String],
    kind: TaskKind,
) -> Option<String> {
    let support_norm = support.map(text::normalize).unwrap_or_default();
    let task_norm = text::normalize(task_text);
    let speaker = speaker.map(str::trim).filter(|s| !s.is_empty());

    if kind == TaskKind::Need {
        // «Надо/нужно» само исполнителя не назначает: только явная метка
        // «Кто:» или имя рядом с действием в тексте задачи.
        return label_assignee(task_text).or_else(|| extract_assignee_name(task_text, known));
    }

    let first_person = FIRST_PERSON.iter().any(|marker| {
        text::contains_phrase_normalized(&support_norm, marker)
            || text::contains_phrase_normalized(&task_norm, marker)
    });
    if first_person {
        if let Some(speaker) = speaker.filter(|s| !is_placeholder_name(s)) {
            return Some(speaker.to_owned());
        }
    }
    if let Some(name) = speaker_name_in_text(speaker, &support_norm, &task_norm) {
        return Some(name);
    }
    if let Some(name) = label_assignee(task_text) {
        return Some(name);
    }
    extract_assignee_name(task_text, known)
}

fn speaker_name_in_text(speaker: Option<&str>, support: &str, task_text: &str) -> Option<String> {
    let speaker = speaker?;
    if is_placeholder_name(speaker) {
        return None;
    }
    let appears = support
        .split_whitespace()
        .chain(task_text.split_whitespace())
        .any(|word| person_matches(word, speaker));
    appears.then(|| speaker.to_owned())
}

fn label_assignee(text: &str) -> Option<String> {
    for part in text.split(';') {
        let Some((label, value)) = part.split_once(':') else {
            continue;
        };
        let normalized = text::normalize(label);
        if matches!(
            normalized.as_str(),
            "кто" | "ответственный" | "who" | "assignee" | "owner"
        ) {
            let value = value.trim().trim_matches('*').trim();
            let val_norm = text::normalize(value);
            if !value.is_empty()
                && !is_placeholder_name(value)
                && !is_collective_or_generic(&val_norm)
                && !matches!(
                    val_norm.as_str(),
                    "не назначен"
                        | "не назван"
                        | "нет"
                        | "not assigned"
                        | "unassigned"
                        | "no assignee"
                        | "none"
                )
            {
                return Some(value.to_owned());
            }
        }
    }
    None
}

pub(crate) fn extract_assignee_name(text: &str, known: &[String]) -> Option<String> {
    if known.is_empty() {
        return None;
    }
    let words: Vec<&str> = text.split_whitespace().collect();
    for (index, word) in words.iter().enumerate() {
        let Some(name) = known_name(word, known) else {
            continue;
        };
        // Предлоги снятия нагрузки («с Ивана», «вместо Бориса») маркируют прежнего владельца, а не нового.
        if index > 0 {
            let prev_prep =
                text::normalize(words[index - 1].trim_matches(|c: char| !c.is_alphanumeric()));
            if matches!(
                prev_prep.as_str(),
                "с" | "со" | "от" | "вместо" | "без" | "кроме"
            ) {
                continue;
            }
        }
        let prev_verb = index
            .checked_sub(1)
            .and_then(|i| words.get(i))
            .map(|w| cues::action_verb(w))
            .unwrap_or(false);
        let next_verb = words
            .iter()
            .skip(index + 1)
            .take(2)
            .any(|w| cues::action_verb(w));
        if prev_verb || next_verb {
            return Some(name);
        }
    }
    None
}

pub(crate) fn has_self_takeover(raw: &str) -> bool {
    let norm = text::normalize(raw);
    if norm.is_empty() || cues::task_negated(raw) {
        return false;
    }
    if norm.split_whitespace().any(|w| {
        matches!(
            w,
            "допустим" | "предположим" | "представим" | "условно" | "например"
        )
    }) {
        return false;
    }
    (text::contains_phrase_normalized(&norm, "на меня")
        && !text::contains_phrase_normalized(&norm, "не на меня"))
        || [
            "возьму на себя",
            "беру на себя",
            "отвечаю я",
            "assign to me",
        ]
        .iter()
        .any(|m| text::contains_phrase_normalized(&norm, m))
}

pub(crate) fn has_first_person_commitment(raw: &str) -> bool {
    let norm = text::normalize(raw);
    if norm.is_empty() || cues::task_negated(raw) {
        return false;
    }
    let words: Vec<&str> = norm.split_whitespace().collect();
    if words.iter().any(|&w| {
        matches!(
            w,
            "допустим" | "предположим" | "представим" | "условно" | "например"
        )
    }) {
        return false;
    }
    if has_self_takeover(raw)
        || (!text::contains_phrase_normalized(&norm, "не на меня")
            && FIRST_PERSON
                .iter()
                .any(|marker| text::contains_phrase_normalized(&norm, marker)))
    {
        return true;
    }
    let is_cognitive = |w: &str| {
        matches!(
            w,
            "думаю"
                | "знаю"
                | "вижу"
                | "слышу"
                | "помню"
                | "понимаю"
                | "считаю"
                | "надеюсь"
                | "предлагаю"
                | "советую"
                | "прошу"
                | "боюсь"
                | "хочу"
                | "имею"
                | "чувствую"
                | "полагаю"
                | "ожидаю"
                | "могу"
                | "будучи"
                | "узнаю"
                | "подумаю"
                | "спрошу"
                | "уточню"
        )
    };
    let is_filler = |w: &str| {
        matches!(
            w,
            "тогда"
                | "сам"
                | "сама"
                | "тоже"
                | "пока"
                | "потом"
                | "сейчас"
                | "сначала"
                | "быстро"
                | "уже"
                | "еще"
                | "обязательно"
        )
    };
    for (idx, &w) in words.iter().enumerate() {
        if w != "я" {
            continue;
        }
        for offset in 1..=2 {
            let Some(&next) = words.get(idx + offset) else {
                break;
            };
            if offset == 1 && is_filler(next) {
                continue;
            }
            if matches!(next, "буду" | "смогу" | "готов" | "готова") {
                return true;
            }
            if next.chars().count() >= 4
                && (next.ends_with('у') || next.ends_with('ю'))
                && !text::is_stopword(next)
                && !is_cognitive(next)
            {
                return true;
            }
            break;
        }
    }
    false
}

pub(crate) fn is_singular_addressed_party(norm: &str) -> bool {
    matches!(
        norm,
        "истец"
            | "истца"
            | "истцу"
            | "истица"
            | "ответчик"
            | "ответчика"
            | "ответчику"
            | "ответчица"
            | "заявитель"
            | "заявителя"
            | "заявителю"
            | "plaintiff"
            | "defendant"
            | "applicant"
    )
}

fn has_mid_sentence_capitalized_match(target: &str, text: &str) -> bool {
    let mut after_boundary = true;
    for raw in text.split_whitespace() {
        let trimmed = raw.trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
        let starts_upper = trimmed.chars().next().is_some_and(char::is_uppercase);
        let at_vocative_comma = raw.trim_matches(['«', '»', '"']).ends_with(',')
            && trimmed == raw.trim_end_matches(',');
        if starts_upper
            && (!after_boundary || at_vocative_comma)
            && !trimmed.is_empty()
            && person_matches(trimmed, target)
        {
            return true;
        }
        after_boundary = raw.ends_with(['.', '!', '?']);
    }
    false
}

fn vocative_display_name(raw: &str, known: &[String]) -> String {
    let clean = raw.trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
    if let Some(exact) = known
        .iter()
        .filter(|k| !is_placeholder_name(k))
        .find(|k| person_matches(clean, k))
    {
        return exact.clone();
    }
    clean.to_owned()
}

fn has_directive_cue_tail(tail: &[&str]) -> bool {
    let first_imp = tail.first().is_some_and(|raw| {
        let w = text::normalize(raw.trim_matches(|c: char| !c.is_alphanumeric()));
        w.chars().count() >= 5
            && !text::is_stopword(&w)
            && !w.ends_with("сть")
            && !w.ends_with("знь")
            && !matches!(
                w.as_str(),
                "цель"
                    | "роль"
                    | "связь"
                    | "запись"
                    | "степень"
                    | "очередь"
                    | "вещь"
                    | "почти"
            )
            && (w.ends_with('й') || w.ends_with('ь') || w.ends_with('и'))
    });
    first_imp
        || tail.iter().take(6).any(|raw| {
            let w = text::normalize(raw.trim_matches(|c: char| !c.is_alphanumeric()));
            matches!(
                w.as_str(),
                "ты" | "тебе"
                    | "тебя"
                    | "твой"
                    | "твоя"
                    | "надо"
                    | "нужно"
                    | "можешь"
                    | "сможешь"
                    | "давай"
            ) || cues::action_verb(raw)
                || w.ends_with("ешь")
                || w.ends_with("ишь")
                || w.ends_with("йте")
                || w.ends_with("ите")
                || w.ends_with("ься")
                || (w.chars().count() >= 5 && w.ends_with('й'))
        })
}

pub(crate) fn vocative_assignee_in_turns(
    turns: &[usize],
    utterances: &[crate::text::Utterance],
    known: &[String],
) -> Option<String> {
    let mut found: Vec<String> = Vec::new();
    for &idx in turns {
        let Some(u) = utterances.get(idx) else {
            continue;
        };
        let words: Vec<&str> = u.text.split_whitespace().collect();
        if words.is_empty() {
            continue;
        }
        let check_token = |tok: &str, pos: usize| -> Option<String> {
            let clean = tok.trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
            if clean.chars().count() < 2
                || !clean.chars().next().is_some_and(char::is_uppercase)
                || is_placeholder_name(clean)
            {
                return None;
            }
            let norm = text::normalize(clean);
            if norm.is_empty()
                || matches!(norm.as_str(), "я" | "me" | "i")
                || text::is_stopword(&norm)
                || is_collective_or_generic(&norm)
                || cues::action_verb(clean)
                || infinitive(&norm)
                || matches!(
                    norm.as_str(),
                    "привет"
                        | "здравствуйте"
                        | "добрый"
                        | "коллеги"
                        | "ребята"
                        | "друзья"
                        | "ладно"
                        | "короче"
                        | "кстати"
                        | "значит"
                        | "окей"
                        | "ок"
                        | "хорошо"
                        | "понятно"
                        | "понял"
                        | "спасибо"
                        | "давай"
                        | "давайте"
                        | "слушай"
                        | "смотрите"
                        | "смотри"
                        | "допустим"
                        | "например"
                        | "вообще"
                        | "просто"
                        | "видимо"
                        | "кажется"
                        | "наверное"
                        | "возможно"
                        | "суд"
                )
            {
                return None;
            }
            let has_comma = tok.ends_with(',') || tok.ends_with('!');
            let particle_vocative = pos > 0
                && !words[0].ends_with(['.', '!', '?'])
                && (has_comma
                    || tok.ends_with('.')
                    || tok.ends_with('?')
                    || (pos + 1 == words.len() && words.len() <= 4));
            let known_person = is_singular_addressed_party(&norm)
                || known
                    .iter()
                    .filter(|k| !is_placeholder_name(k))
                    .any(|k| person_matches(clean, k));
            let directive_tail = has_directive_cue_tail(&words[pos + 1..]);
            if (pos > 0 && (known_person || particle_vocative))
                || (pos == 0 && has_comma && (known_person || directive_tail))
            {
                let name = vocative_display_name(clean, known);
                if !person_matches(&name, &u.speaker) {
                    return Some(name);
                }
            }
            None
        };

        let w0 = text::normalize(words[0].trim_matches(|c: char| !c.is_alphanumeric()));
        if matches!(
            w0.as_str(),
            "так"
                | "ну"
                | "слушай"
                | "смотри"
                | "давай"
                | "давайте"
                | "кстати"
                | "значит"
                | "ладно"
                | "окей"
                | "ок"
                | "а"
        ) {
            for pos in 1..=2 {
                if let Some(&w) = words.get(pos) {
                    if let Some(name) = check_token(w, pos) {
                        if !found.iter().any(|prev| person_matches(prev, &name)) {
                            found.push(name);
                        }
                        break;
                    }
                }
            }
        } else if let Some(name) = check_token(words[0], 0) {
            if !found.iter().any(|prev| person_matches(prev, &name)) {
                found.push(name);
            }
        }
    }
    (found.len() == 1).then(|| found.remove(0))
}

fn is_collective_or_generic(norm: &str) -> bool {
    matches!(
        norm,
        "все"
            | "мы"
            | "они"
            | "никто"
            | "кто то"
            | "коллеги"
            | "участники"
            | "команда"
            | "everyone"
            | "everybody"
            | "all"
            | "nobody"
            | "team"
            | "someone"
            | "somebody"
    )
}

pub(crate) fn validate_assignee_in_window(
    clean: &str,
    window_text: &str,
    window_speakers: &[&str],
    known: &[String],
) -> Option<String> {
    if clean.is_empty()
        || !clean.chars().next().is_some_and(char::is_alphabetic)
        || is_placeholder_name(clean)
    {
        return None;
    }
    let norm = text::normalize(clean);
    if norm.is_empty() || is_collective_or_generic(&norm) {
        return None;
    }
    if matches!(norm.as_str(), "я" | "me" | "i") {
        let self_label = if norm == "я" { "Я" } else { "Me" };
        return (window_speakers
            .iter()
            .any(|s| matches!(text::normalize(s).as_str(), "я" | "me" | "i"))
            && has_first_person_commitment(window_text))
        .then(|| self_label.to_owned());
    }
    let cand_tokens = person_tokens(clean);
    if cand_tokens.is_empty()
        || cand_tokens
            .iter()
            .any(|t| is_collective_or_generic(t) || text::is_stopword(t))
    {
        return None;
    }

    let speaker_tokens: Vec<(&str, Vec<String>)> = window_speakers
        .iter()
        .copied()
        .filter(|s| !is_placeholder_name(s))
        .map(|s| (s, person_tokens(s)))
        .filter(|(_, t)| !t.is_empty())
        .collect();

    let mut cap_tokens: Vec<String> = Vec::new();
    let mut all_tokens: Vec<String> = Vec::new();
    for (_, toks) in &speaker_tokens {
        cap_tokens.extend(toks.iter().cloned());
        all_tokens.extend(toks.iter().cloned());
    }
    for word in window_text.split_whitespace() {
        let trimmed = word.trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
        let toks = person_tokens(trimmed);
        if trimmed.chars().next().is_some_and(char::is_uppercase) {
            cap_tokens.extend(toks.iter().cloned());
        }
        all_tokens.extend(toks);
    }

    let all_supported = |tokens: &[String], pool: &[String]| {
        !tokens.is_empty()
            && tokens
                .iter()
                .all(|ct| pool.iter().any(|at| person_token_matches(ct, at)))
    };
    if cand_tokens.len() >= 2 {
        if !clean.chars().next().is_some_and(char::is_uppercase)
            || !all_supported(&cand_tokens, &cap_tokens)
        {
            return None;
        }
    } else if !all_supported(&cand_tokens, &all_tokens) {
        return None;
    }

    if let Some(exact) = known.iter().find(|k| text::normalize(k) == norm) {
        if all_supported(&person_tokens(exact), &cap_tokens) {
            return Some(exact.clone());
        }
    }
    if let Some(&(spk, _)) = speaker_tokens.iter().find(|(_, spk_toks)| {
        cand_tokens
            .iter()
            .all(|ct| spk_toks.iter().any(|st| person_token_matches(ct, st)))
    }) {
        return Some(spk.to_owned());
    }
    Some(clean.to_owned())
}

pub(crate) fn assignee_from_task_text(
    task_text: &str,
    turns_text: &str,
    turns_speakers: &[&str],
    known: &[String],
) -> Option<String> {
    let norm = text::normalize(task_text);
    if norm.starts_with("я ") {
        if let Some(valid) = validate_assignee_in_window("Я", turns_text, turns_speakers, known) {
            return Some(valid);
        }
    } else if norm.starts_with("i ") || norm.starts_with("me ") {
        if let Some(valid) = validate_assignee_in_window("Me", turns_text, turns_speakers, known) {
            return Some(valid);
        }
    }
    let words: Vec<&str> = task_text.split_whitespace().collect();
    if let Some(first_raw) = words.first() {
        let first = first_raw.trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
        let first_norm = text::normalize(first);
        if first.chars().next().is_some_and(char::is_uppercase)
            && !first_norm.is_empty()
            && !text::is_stopword(&first_norm)
            && !cues::action_verb(first)
            && !infinitive(&first_norm)
            && !matches!(
                first_norm.as_str(),
                "надо"
                    | "нужно"
                    | "необходимо"
                    | "следует"
                    | "можно"
                    | "стоит"
                    | "требуется"
                    | "просьба"
                    | "важно"
                    | "готов"
                    | "готова"
            )
        {
            let two_words = words.get(1).and_then(|second_raw| {
                let second = second_raw.trim_matches(|c: char| !c.is_alphanumeric() && c != '-');
                second
                    .chars()
                    .next()
                    .is_some_and(char::is_uppercase)
                    .then(|| format!("{first} {second}"))
            });
            if let Some(pair) = two_words {
                if let Some(valid) =
                    validate_assignee_in_window(&pair, turns_text, turns_speakers, known)
                {
                    return Some(valid);
                }
            }
            let next_verb = words
                .get(1)
                .map(|w| text::normalize(w.trim_matches(|c: char| !c.is_alphanumeric())))
                .unwrap_or_default();
            let finite_or_modal = matches!(
                next_verb.as_str(),
                "должен" | "должна" | "должны" | "готов" | "готова"
            ) || (matches!(next_verb.as_str(), "нужно" | "надо")
                && (first_norm.ends_with('у')
                    || first_norm.ends_with('ю')
                    || first_norm.ends_with('е')))
                || next_verb.ends_with("ет")
                || next_verb.ends_with("ит")
                || next_verb.ends_with("ут")
                || next_verb.ends_with("ют")
                || (infinitive(&next_verb)
                    && (first_norm.ends_with('у') || first_norm.ends_with('ю')));
            let matches_person_signal = turns_speakers
                .iter()
                .filter(|s| !is_placeholder_name(s))
                .any(|s| person_matches(first, s))
                || is_singular_addressed_party(&first_norm)
                || has_mid_sentence_capitalized_match(first, turns_text)
                || finite_or_modal;
            if matches_person_signal {
                if let Some(valid) =
                    validate_assignee_in_window(first, turns_text, turns_speakers, known)
                {
                    return Some(valid);
                }
            }
        }
    }
    extract_assignee_name(task_text, known)
        .and_then(|name| validate_assignee_in_window(&name, turns_text, turns_speakers, known))
}

pub(crate) fn is_degenerate_task_text(
    action: &str,
    assignee: Option<&str>,
    speakers: &[&str],
) -> bool {
    let meaningful: Vec<String> = action
        .split(|c: char| !c.is_alphanumeric() && c != '-')
        .map(text::normalize)
        .filter(|w| !w.is_empty() && !text::is_stopword(w) && w.chars().count() >= 2)
        .collect();
    if meaningful.len() < 2 {
        return true;
    }
    let norm_action = text::normalize(action);
    let has_verb = action.split_whitespace().any(|w| {
        let wn = text::normalize(w.trim_matches(|c: char| !c.is_alphanumeric()));
        cues::action_verb(w)
            || infinitive(&wn)
            || wn.ends_with("ет")
            || wn.ends_with("ит")
            || wn.ends_with("ут")
            || wn.ends_with("ют")
    });
    if assignee.is_none() && norm_action.starts_with("оценка ") && !has_verb {
        return true;
    }
    let assignee_toks: Vec<String> = assignee.map(person_tokens).unwrap_or_default();
    let speaker_toks: Vec<String> = speakers
        .iter()
        .filter(|&&s| {
            !is_placeholder_name(s) && !matches!(text::normalize(s).as_str(), "я" | "me" | "i")
        })
        .flat_map(|s| person_tokens(s))
        .collect();
    let non_name_meaningful = meaningful
        .iter()
        .filter(|w| {
            !assignee_toks.iter().any(|at| person_token_matches(w, at))
                && !speaker_toks.iter().any(|st| person_token_matches(w, st))
        })
        .count();
    non_name_meaningful == 0 && !action.split_whitespace().any(cues::action_verb)
}
