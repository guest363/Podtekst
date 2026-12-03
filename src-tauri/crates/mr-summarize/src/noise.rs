use crate::{cues, text};

const SUBSTANTIVE_HINTS: &[&str] = &[
    "решил",
    "решен",
    "договорил",
    "задач",
    "срок",
    "дедлайн",
    "баг",
    "ошибк",
    "тест",
    "автотест",
    "дизайн",
    "макет",
    "утечк",
    "память",
    "памят",
    "нагруз",
    "производительн",
    "сервис",
    "лог",
    "релиз",
    "деплой",
    "прод",
    "стейдж",
    "ревью",
    "аналитик",
    "тикет",
    "спринт",
    "блокер",
    "инцидент",
    "контракт",
    "миграц",
    "эндпоинт",
    "сборк",
    "модул",
    "стенд",
    "отчёт",
    "отчет",
    "api",
    "pr",
    "mr",
];

const CHATTER_MARKERS: &[&str] = &[
    "привет, коллег",
    "приветствую",
    "доброе утро",
    "добрый день",
    "как слышно",
    "меня слышно",
    "слышно ли",
    "тебя слышно",
    "да слышно",
    "слышно хорошо",
    "проверка звук",
    "проверка связ",
    "проверил микрофон",
    "проверила микрофон",
    "проверил динамик",
    "микрофон работ",
    "фонит",
    "слышно эхо",
    "подключиться к пачк",
    "подключиться к звонк",
    "подключиться к совещ",
    "подключиться к встреч",
    "новая ссылка",
    "ошибка в ссылк",
    "ссылка не работ",
    "все подключил",
    "все собрал",
    "ждём всех",
    "ждем всех",
    "подождём минут",
    "подождем минут",
];

const PURE_BACKCHANNELS: &[&str] = &[
    "алло",
    "привет",
    "угу",
    "ага",
    "хм",
    "мгм",
    "ого",
    "да да",
    "ну да",
    "ясно",
    "секунду",
    "минуту",
    "спасибо",
    "пока",
    "слышно",
    "вижу",
    "раз два три",
    "oh",
    "ohh",
    "aha",
    "mhm",
    "uh huh",
    "hm",
    "hmm",
];

// Короткие реплики согласия на смене спикера фиксируют принятие договорённости;
// отбрасывать их можно только в продолжении речи того же участника.
const SPEAKER_CHANGE_ASSENTS: &[&str] = &[
    "да",
    "давай",
    "давайте",
    "ок",
    "окей",
    "ладно",
    "понял",
    "поняла",
    "понятно",
    "хорошо",
    "согласен",
    "согласна",
    "договорились",
    "принято",
    "верно",
    "точно",
    "yes",
    "ok",
    "okay",
    "agreed",
    "sure",
    "got it",
];

pub(crate) fn is_assent(raw: &str) -> bool {
    let norm = text::normalize(raw);
    !norm.is_empty() && SPEAKER_CHANGE_ASSENTS.iter().any(|a| norm == *a)
}

pub(crate) fn is_pure_backchannel(raw: &str) -> bool {
    let norm = text::normalize(raw);
    !norm.is_empty() && PURE_BACKCHANNELS.iter().any(|b| norm == *b)
}

/// Вариант с учётом смены говорящего: реплика согласия после другого спикера остаётся в диалоге.
pub(crate) fn skip_utterance_in_prompt_turn(
    raw: &str,
    total_non_empty: usize,
    same_speaker: bool,
) -> bool {
    if total_non_empty <= 5 {
        return false;
    }
    let norm = text::normalize(raw);
    if norm.is_empty() {
        return true;
    }
    if has_work_substance(raw, &norm) {
        return false;
    }
    if SPEAKER_CHANGE_ASSENTS.iter().any(|a| norm == *a) {
        return same_speaker;
    }
    if PURE_BACKCHANNELS.iter().any(|b| norm == *b) {
        return true;
    }
    let words = norm.split_whitespace().count();
    if words <= 2 && matches_any(&norm, &["микрофон", "динамик", "ссылк", "подключ", "слыш"])
    {
        return true;
    }
    words <= 8 && norm.chars().count() <= 60 && matches_any(&norm, CHATTER_MARKERS)
}

/// Отсеивание технических оргпунктов созвона (звук, перекличка, закрытый доступ, ссылка на звонок).
pub(crate) fn is_housekeeping_item(raw: &str) -> bool {
    let norm = text::normalize(raw);
    if norm.is_empty() {
        return true;
    }

    let resolved_access_no_op = !cues::decision_cue(raw)
        && (matches_any(&norm, &["доступ уже есть", "доступ уже открыт"])
            || (matches_any(&norm, &["доступ"])
                && matches_any(&norm, &["уточнен", "проверк", "запрос"])
                && matches_any(&norm, &["не требует", "не нужн"])
                && !matches_any(
                    &norm,
                    &[
                        "выдать",
                        "открыть",
                        "добавить",
                        "создать",
                        "изменить",
                        "передать",
                    ],
                )));
    if resolved_access_no_op || is_only_meeting_link_trouble(&norm) {
        return true;
    }

    if has_work_substance(raw, &norm) {
        return false;
    }

    matches_any(
        &norm,
        &[
            "проверил микрофон",
            "проверила микрофон",
            "проверка микрофона",
            "подключил микрофон",
            "проверил динамик",
            "проверила динамик",
            "подтвердил присутств",
            "подтвердила присутств",
            "подтвердил готовност",
            "подтвердила готовност",
            "готовность к работе",
            "готов к работе",
            "собрал участник",
            "собрала участник",
            "подтвердил связь",
            "принял участие в обсужден",
            "приняла участие в обсужден",
            "все подключились",
            "проверил звук",
            "слышно хорошо",
        ],
    )
}

fn is_only_meeting_link_trouble(norm: &str) -> bool {
    let call_platform = matches_any(
        norm,
        &[
            "подключиться к звонк",
            "подключиться к совещ",
            "подключиться к встреч",
            "подключиться к конверенц",
            "не работает подключен",
            "ошибка подключен",
            "проблем с ссылк",
            "проблемы с ссылк",
            "добавление буквы",
            "добавления буквы",
            "ошибка в ссылк",
            "новая ссылка для участ",
            "ссылка для участия",
            "ссылка на совещ",
            "ссылка на звонок",
            "для участия в совещан",
        ],
    );
    if !call_platform {
        return false;
    }
    !matches_any(
        norm,
        &[
            "дизайн",
            "автотест",
            "нагруз",
            "утечк",
            "памят",
            "релиз",
            "деплой",
            "модул",
            "сервис",
        ],
    )
}

fn has_work_substance(raw: &str, norm: &str) -> bool {
    cues::decision_cue(raw)
        || (cues::task_cue(raw) && !cues::task_rejected(raw))
        || matches_any(norm, SUBSTANTIVE_HINTS)
}

fn matches_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

#[cfg(test)]
#[path = "noise_tests.rs"]
mod tests;
