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
    "да",
    "да да",
    "ок",
    "окей",
    "ладно",
    "понял",
    "понятно",
    "ясно",
    "секунду",
    "минуту",
    "спасибо",
    "пока",
    "слышно",
    "вижу",
    "раз два три",
];

/// Отсеивание оргшума созвона: сохраняет короткие тестовые стенограммы (<= 5 реплик).
pub(crate) fn skip_utterance_in_prompt(raw: &str, total_non_empty: usize) -> bool {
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
    if PURE_BACKCHANNELS.iter().any(|b| norm == *b) {
        return true;
    }
    let words = norm.split_whitespace().count();
    if words <= 2 && matches_any(&norm, &["микрофон", "динамик", "ссылк", "подключ", "слыш"])
    {
        return true;
    }
    matches_any(&norm, CHATTER_MARKERS)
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
mod tests {
    use super::{is_housekeeping_item, skip_utterance_in_prompt};

    #[test]
    fn filters_housekeeping_items_and_keeps_project_risks() {
        assert!(is_housekeeping_item(
            "Спикер 1 проверил микрофон и динамики, принял участие в обсуждении"
        ));
        assert!(is_housekeeping_item(
            "Спикер 2 подтвердил присутствие и готовность к работе"
        ));
        assert!(is_housekeeping_item(
            "Спикер 1 собрал участников и подтвердил связь на созвоне"
        ));
        assert!(is_housekeeping_item(
            "Не работает подключение, требуется новая ссылка для участия в совещании"
        ));
        assert!(is_housekeeping_item(
            "Уточнение доступа к стенду для участника не требуется, доступ уже есть"
        ));

        assert!(!is_housekeeping_item(
            "Борис не успевает завершить нагрузочные тесты из-за регрессии модуля"
        ));
        assert!(!is_housekeeping_item(
            "Анна ведёт правки по дизайну и сверяет макеты со стендом"
        ));
        assert!(!is_housekeeping_item(
            "Вера разрабатывает автотесты для нового API"
        ));
    }

    #[test]
    fn keeps_short_transcripts_untouched_and_drops_call_setup_on_larger_ones() {
        assert!(!skip_utterance_in_prompt("Привет, коллеги!", 5));
        assert!(skip_utterance_in_prompt("Привет, коллеги, как слышно?", 12));
        assert!(skip_utterance_in_prompt("Угу", 12));
        assert!(!skip_utterance_in_prompt(
            "Решили перенести релиз на пятницу из-за ошибки сервиса",
            12
        ));
    }
}
