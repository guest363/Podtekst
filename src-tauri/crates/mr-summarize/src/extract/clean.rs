use crate::{cues, text};

const INFINITIVE_MAP: &[(&str, &str)] = &[
    ("доделаю", "доделать"),
    ("обновлю", "обновить"),
    ("проверю", "проверить"),
    ("беру", "взять"),
    ("сделаю", "сделать"),
    ("подготовлю", "подготовить"),
    ("отправлю", "отправить"),
    ("позвоню", "позвонить"),
    ("напишу", "написать"),
    ("добавлю", "добавить"),
    ("назначу", "назначить"),
    ("выдам", "выдать"),
    ("проведу", "провести"),
    ("заполню", "заполнить"),
    ("перенесу", "перенести"),
    ("уточню", "уточнить"),
    ("соберу", "собрать"),
    ("оформлю", "оформить"),
    ("загружу", "загрузить"),
    ("настрою", "настроить"),
    ("пришлю", "прислать"),
    ("согласую", "согласовать"),
];

const LEADING_DISCOURSE: &[&str] = &[
    "это моя задача",
    "а я",
    "тогда",
    "я",
    "а",
    "и",
    "ну",
    "так",
    "вот",
];

const TRAILING_DISCOURSE: &[&str] = &[
    "сделаю вместе с публикацией",
    "сделаем вместе с публикацией",
    "сделаю вместе",
    "сделаем вместе",
    "это задача без срока",
    "это задача без дедлайна",
];

/// Fallback-пункт должен остаться заземлённым: разговорные маркеры убираем,
/// факты не меняем.
pub(crate) fn clean_task_text(source: &str, deadline: Option<&str>) -> String {
    let mut text = source.trim().to_owned();
    loop {
        let lower = text.to_lowercase();
        let mut stripped = false;
        for marker in LEADING_DISCOURSE {
            if let Some(rest) = strip_word_prefix(&text, &lower, marker) {
                text = rest;
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
    let sentence_end = text.trim_end().ends_with(['.', '!', '?', '…']);
    text = strip_trailing_discourse(&text);
    text = map_self_taking(&text);
    if let Some(deadline) = deadline {
        text = strip_trailing_deadline(&text, deadline);
    }
    let mut text = map_first_person(&text);
    if sentence_end && !text.is_empty() && !text.ends_with(['.', '!', '?']) {
        text.push('.');
    }
    text
}

fn lower_char_offsets(text: &str) -> (String, Vec<usize>) {
    let mut lower = String::with_capacity(text.len());
    let mut offsets = Vec::with_capacity(text.len() + 1);
    for (byte_idx, ch) in text.char_indices() {
        for lc in ch.to_lowercase() {
            lower.push(lc);
            offsets.push(byte_idx);
        }
    }
    offsets.push(text.len());
    (lower, offsets)
}

fn strip_trailing_discourse(text: &str) -> String {
    let trimmed =
        text.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '.' | '!' | '?' | '…'));
    let (lower, offsets) = lower_char_offsets(trimmed);
    for suffix in TRAILING_DISCOURSE {
        if let Some(pos) = lower
            .len()
            .checked_sub(suffix.len())
            .filter(|_| lower.ends_with(suffix))
        {
            let cut_byte = offsets[lower[..pos].chars().count()];
            return trimmed[..cut_byte]
                .trim_end_matches(|c: char| {
                    c.is_whitespace() || matches!(c, ',' | ';' | ':' | '-' | '—')
                })
                .to_owned();
        }
    }
    text.to_owned()
}

fn map_self_taking(text: &str) -> String {
    let (lower, offsets) = lower_char_offsets(text);
    for (noun, verb) in [
        ("проверку", "проверить"),
        ("подготовку", "подготовить"),
        ("отправку", "отправить"),
    ] {
        if !lower.starts_with(noun) {
            continue;
        }
        let rest_start = offsets[noun.chars().count()];
        let rest = text[rest_start..].trim_start();
        let (rest_lower, rest_offsets) = lower_char_offsets(rest);
        let Some(position) = rest_lower.find("беру на себя") else {
            continue;
        };
        let before_chars = rest_lower[..position].chars().count();
        let phrase_chars = "беру на себя".chars().count();
        let before_end = rest_offsets[before_chars];
        let after_start = rest_offsets[before_chars + phrase_chars];
        let before = rest[..before_end]
            .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':'));
        let after = rest[after_start..]
            .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':'));
        let mut out = capitalize(verb);
        if !before.is_empty() {
            out.push(' ');
            out.push_str(before);
        }
        if !after.is_empty() {
            out.push(' ');
            out.push_str(after);
        }
        return out;
    }
    text.to_owned()
}

fn strip_trailing_deadline(text: &str, deadline: &str) -> String {
    let Some(deadline_word) = deadline.split_whitespace().last() else {
        return text.to_owned();
    };
    let deadline_key = text::stem_token(&text::normalize(deadline_word));
    if deadline_key.is_empty() {
        return text.to_owned();
    }
    let (lower, offsets) = lower_char_offsets(text);
    let mut occurrence = None;
    let mut search_from = 0usize;
    while let Some(rel) = lower[search_from..].find("срок") {
        let position = search_from + rel;
        let end = position + "срок".len();
        let before_ok = lower[..position]
            .chars()
            .next_back()
            .is_none_or(|c| !c.is_alphanumeric());
        let after_ok = lower[end..]
            .chars()
            .next()
            .is_none_or(|c| !c.is_alphanumeric());
        if before_ok && after_ok {
            occurrence = Some((position, end));
        }
        search_from = end;
    }
    let Some((position, after_pos)) = occurrence else {
        return text.to_owned();
    };
    let pos_chars = lower[..position].chars().count();
    let orig_pos = offsets[pos_chars];
    let after_word = offsets[lower[..after_pos].chars().count()];
    let tail = text[after_word..]
        .trim_matches(|c: char| c.is_whitespace() || matches!(c, '—' | '-' | ':' | '.'));
    let Some(last) = text::normalize(tail)
        .split_whitespace()
        .last()
        .map(str::to_owned)
    else {
        return text.to_owned();
    };
    if text::stem_token(&last) != deadline_key {
        return text.to_owned();
    }
    text[..orig_pos]
        .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | ':' | '-' | '—'))
        .to_owned()
}

fn strip_word_prefix(text: &str, lower: &str, marker: &str) -> Option<String> {
    let rest = lower.strip_prefix(marker)?;
    if !rest.is_empty()
        && !rest
            .chars()
            .next()
            .is_some_and(|c| c.is_whitespace() || matches!(c, ',' | ';' | ':' | '-' | '—'))
    {
        return None;
    }
    let tail = text.get(marker.len()..)?;
    Some(
        tail.trim_start_matches(|c: char| {
            c.is_whitespace() || matches!(c, ',' | ';' | ':' | '-' | '—')
        })
        .to_owned(),
    )
}

fn map_first_person(text: &str) -> String {
    let mut text = text.to_owned();
    if let Some(split) = text.find(char::is_whitespace) {
        let (first, rest) = text.split_at(split);
        let lower = first.to_lowercase();
        if let Some((_, infinitive)) = INFINITIVE_MAP
            .iter()
            .find(|(form, _)| *form == lower.trim_end_matches(','))
        {
            let punctuation = first
                .chars()
                .rev()
                .take_while(|c| matches!(c, ',' | ';' | ':'))
                .collect::<String>()
                .chars()
                .rev()
                .collect::<String>();
            text = format!("{}{}{}", capitalize(infinitive), punctuation, rest);
        }
    } else {
        let lower = text.to_lowercase();
        if let Some((_, infinitive)) = INFINITIVE_MAP
            .iter()
            .find(|(form, _)| *form == lower.trim_end_matches(','))
        {
            text = capitalize(infinitive);
        }
    }
    capitalize(&text)
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let mut out = first.to_uppercase().collect::<String>();
    out.push_str(chars.as_str());
    out
}

/// Нужен для дедупликации «доработать подсказки» / «обновить подсказки».
pub(crate) fn task_object_key(text: &str) -> Option<String> {
    let mut best: Option<String> = None;
    for token in text::tokens(text) {
        if cues::action_verb(&token)
            || token.chars().count() < 4
            || is_time_token(&token)
            || is_discourse_verb(&token)
        {
            continue;
        }
        let better = best
            .as_ref()
            .map(|current| token.chars().count() >= current.chars().count())
            .unwrap_or(true);
        if better {
            best = Some(token);
        }
    }
    best.map(|token| text::stem_token(&token))
}

// Без отсечки «думаю» попадало в объект задачи.
fn is_discourse_verb(token: &str) -> bool {
    matches!(
        token,
        "думаю"
            | "думал"
            | "кажется"
            | "наверное"
            | "вроде"
            | "помню"
            | "знаю"
            | "вижу"
            | "слышу"
            | "понимаю"
            | "говорю"
    )
}

fn is_time_token(token: &str) -> bool {
    [
        "сегодня",
        "завтра",
        "послезавтра",
        "неделя",
        "неделе",
        "недели",
        "недель",
        "месяц",
        "месяца",
        "месяцев",
        "квартал",
        "квартала",
        "год",
        "года",
        "понедельник",
        "вторник",
        "среда",
        "среду",
        "среды",
        "четверг",
        "четверга",
        "пятница",
        "пятницу",
        "пятницы",
        "пятнице",
        "суббота",
        "субботу",
        "субботы",
        "воскресенье",
    ]
    .iter()
    .any(|time| token.starts_with(time))
        || token.starts_with("январ")
        || token.starts_with("феврал")
        || token.starts_with("март")
        || token.starts_with("апрел")
        || token.starts_with("май")
        || token.starts_with("июн")
        || token.starts_with("июл")
        || token.starts_with("август")
        || token.starts_with("сентябр")
        || token.starts_with("октябр")
        || token.starts_with("ноябр")
        || token.starts_with("декабр")
}
