use crate::text::{self, normalize};

pub const DECISION_CUES: &[&str] = &[
    "решили",
    "решение",
    "договорились",
    "зафиксировали",
    "фиксируем",
    "утвердили",
    "согласовали",
    "приняли",
    "постановили",
    "decided",
    "decision",
    "agreed",
    "approved",
];

/// Формы обязательства: первое лицо, третье лицо, инфинитив и явные метки
/// задачи. Расширены под живую русскую морфологию 4B-модели.
pub const TASK_CUES: &[&str] = &[
    "сделаю",
    "сделает",
    "сделать",
    "сделаем",
    "подготовлю",
    "подготовит",
    "подготовить",
    "подготовим",
    "беру",
    "берет",
    "взял",
    "отвечаю",
    "ответит",
    "нужно",
    "надо",
    "проверю",
    "проверит",
    "проверить",
    "отправлю",
    "отправит",
    "отправить",
    "обновлю",
    "обновит",
    "обновить",
    "доделаю",
    "доделает",
    "доделать",
    "проведу",
    "проведет",
    "провести",
    "добавлю",
    "добавит",
    "добавить",
    "назначу",
    "назначит",
    "назначить",
    "выдам",
    "выдаст",
    "выдать",
    "позвоню",
    "позвонит",
    "позвонить",
    "напишу",
    "напишет",
    "написать",
    "согласую",
    "согласует",
    "согласовать",
    "задача",
    "это моя задача",
    "will update",
    "task",
    "deadline",
    "to do",
    "todo",
];

pub const ACTION_VERBS: &[&str] = &[
    "сделает",
    "сделаю",
    "сделать",
    "возьму",
    "возьмет",
    "взять",
    "подготовит",
    "подготовлю",
    "подготовить",
    "проверит",
    "проверю",
    "проверить",
    "отправит",
    "отправлю",
    "отправить",
    "обновит",
    "обновлю",
    "обновить",
    "доделает",
    "доделаю",
    "доделать",
    "доработает",
    "доработаю",
    "доработать",
    "проведет",
    "проведу",
    "провести",
    "добавит",
    "добавлю",
    "добавить",
    "назначит",
    "назначу",
    "назначить",
    "выдаст",
    "выдам",
    "выдать",
    "позвонит",
    "позвоню",
    "позвонить",
    "напишет",
    "напишу",
    "написать",
    "согласует",
    "согласую",
    "согласовать",
    "заполнит",
    "заполню",
    "заполнить",
    "перенесет",
    "перенесу",
    "перенести",
    "уточнит",
    "уточню",
    "уточнить",
    "соберет",
    "соберу",
    "собрать",
    "оформит",
    "оформлю",
    "оформить",
    "загрузит",
    "загружу",
    "загрузить",
    "настроит",
    "настрою",
    "настроить",
    "протестирует",
    "протестирую",
    "протестировать",
    "пришлет",
    "пришлю",
    "прислать",
    "сверит",
    "сверю",
    "сверить",
    "update",
    "prepare",
    "check",
    "send",
    "write",
    "call",
    "add",
    "assign",
    "fix",
    "test",
    "finish",
    "make",
    "do",
];

pub const TASK_REJECT: &[&str] = &[
    "я считаю",
    "можно",
    "цель",
    "коллеги",
    "начинаем",
    "давайте обсудим",
    "обсудим",
    "обсудить",
    "обсуждение",
    "обсуждения",
    "обсуждать",
    "предлагаю",
    "если пользователь",
    "нужно увидеть",
    "убедиться",
    "не нужно",
    "не надо",
    "не буду",
    "не будет",
    "не сможет",
    "не готов",
];

const SOFT_TASK_REJECT_PREFIXES: &[&str] = &["требован", "риск", "должн"];

pub fn task_rejected(text: &str) -> bool {
    let normalized = normalize(text);
    if TASK_REJECT
        .iter()
        .any(|marker| text::contains_phrase_normalized(&normalized, marker))
    {
        return true;
    }
    let soft_hit = normalized.split_whitespace().any(|word| {
        SOFT_TASK_REJECT_PREFIXES
            .iter()
            .any(|prefix| word.starts_with(prefix))
    });
    soft_hit && !action_verb(&normalized)
}

/// Отрицание в реплике-источнике отменяет задачу, даже если модель её
/// сформулировала; остальные стоп-слова источника — контекст, не отмена.
pub fn task_negated(text: &str) -> bool {
    let normalized = normalize(text);
    [
        "не нужно",
        "не надо",
        "не буду",
        "не будет",
        "не сможет",
        "не готов",
        "не беру",
        "не возьму",
        "не отвечаю",
        "will not",
        "won t",
    ]
    .iter()
    .any(|marker| text::contains_phrase_normalized(&normalized, marker))
}

const QUESTION_STARTS: &[&str] = &[
    "кто",
    "что",
    "когда",
    "где",
    "почему",
    "зачем",
    "как",
    "какой",
    "какая",
    "какие",
    "сколько",
    "вопрос",
    "нужен ли",
    "стоит ли",
    "надо ли",
    "можем ли",
    "можно ли",
    "будет ли",
];

fn has_any(text: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| text.contains(needle))
}

pub fn decision_rejected(text: &str) -> bool {
    let normalized = normalize(text);
    decision_cancelled_hard_norm(&normalized)
        || ["не будем", "не делаем", "не принимаем"]
            .iter()
            .any(|phrase| text::contains_phrase_normalized(&normalized, phrase))
}

pub fn decision_cancelled_hard(text: &str) -> bool {
    decision_cancelled_hard_norm(&normalize(text))
}

fn decision_cancelled_hard_norm(normalized: &str) -> bool {
    [
        "отменили",
        "отменяем",
        "отменено",
        "отменяется",
        "не приняли",
        "не принято",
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
    .any(|phrase| text::contains_phrase_normalized(normalized, phrase))
}

pub fn decision_cue(text: &str) -> bool {
    let normalized = normalize(text);
    if decision_recap(text) {
        return false;
    }
    if [
        "не решили",
        "не согласовали",
        "не утвердили",
        "не приняли",
        "не договорились",
        "пока не решили",
        "not agreed",
        "not decided",
        "not approved",
    ]
    .iter()
    .any(|phrase| text::contains_phrase_normalized(&normalized, phrase))
    {
        return false;
    }
    DECISION_CUES
        .iter()
        .any(|phrase| text::contains_phrase_normalized(&normalized, phrase))
}

/// «Итоги: …» и «Тогда договорились. …» — пересказ, а не новое решение.
pub fn decision_recap(text: &str) -> bool {
    let lower = text.trim().to_lowercase();
    if lower.starts_with("итоги:") || lower.contains("итоги:") {
        return true;
    }
    lower.starts_with("тогда договорились")
        && (lower.contains("итоги") || lower.contains(". ") || lower.contains(';'))
}

pub fn task_cue(text: &str) -> bool {
    let normalized = normalize(text);
    TASK_CUES
        .iter()
        .any(|marker| text::contains_phrase_normalized(&normalized, marker))
}

pub fn action_verb(text: &str) -> bool {
    let normalized = normalize(text);
    normalized
        .split_whitespace()
        .any(|token| ACTION_VERBS.contains(&token))
}

/// Finite-форма глагола без словаря: нужна, чтобы не терять живые задачи
/// («Борис сверстает макет»), которых нет в `ACTION_VERBS`.
pub fn finite_action(word: &str) -> bool {
    let word = normalize(word);
    let word = word.trim();
    if word.chars().count() < 3 {
        return false;
    }
    if word.is_ascii() {
        return english_finite(word);
    }
    [
        "ет", "ит", "ют", "ут", "ат", "ят", "ла", "ли", "л", "ло", "ся", "сь", "ю",
    ]
    .iter()
    .any(|ending| word.ends_with(ending))
}

fn english_finite(word: &str) -> bool {
    if ACTION_VERBS.contains(&word) {
        return true;
    }
    let Some(stem) = word
        .strip_suffix("ed")
        .or_else(|| word.strip_suffix("es"))
        .or_else(|| word.strip_suffix('s'))
    else {
        return false;
    };
    let with_e = format!("{stem}e");
    ACTION_VERBS.contains(&stem) || ACTION_VERBS.contains(&with_e.as_str())
}

pub fn question_line(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.contains('?') {
        return true;
    }
    let normalized = normalize(trimmed);
    if normalized == "вопросы" || normalized.starts_with("вопросы ") {
        return true;
    }
    if has_any(
        &normalized,
        &["нужен ли", "стоит ли", "надо ли", "можно ли"],
    ) {
        return true;
    }
    QUESTION_STARTS
        .iter()
        .any(|start| normalized == *start || normalized.starts_with(&format!("{start} ")))
}

#[cfg(test)]
#[path = "cues_tests.rs"]
mod tests;
