use super::*;

fn u(text: &str) -> Utterance {
    Utterance {
        start: 0.0,
        end: 1.0,
        speaker: "A".into(),
        text: text.into(),
    }
}

#[test]
fn recall_english_relative_and_absolute() {
    let utterances = [
        u("I will send the report by Friday."),
        u("We will check it tomorrow."),
        u("Prepare the deck by the end of the week."),
        u("Ship it on November 14."),
    ];
    let phrases: Vec<_> = (0..4)
        .map(|i| find(&utterances, &[i]).unwrap().phrase)
        .collect();
    assert_eq!(
        phrases,
        [
            "by Friday",
            "tomorrow",
            "by the end of the week",
            "November 14"
        ]
    );
}

#[test]
fn english_placeholder_is_not_an_invented_deadline() {
    let outcome = reconcile(Some("no deadline"), None);
    assert!(outcome.deadline.is_none());
    assert!(outcome.warning.is_none());
}

#[test]
fn recall_three_relative_and_one_absolute() {
    let utterances = [
        u("Сделаю отчёт до среды."),
        u("Позвоню завтра."),
        u("Проверю к концу недели."),
        u("Отправлю 14.11.2026."),
    ];
    let phrases: Vec<_> = (0..4)
        .map(|i| find(&utterances, &[i]).unwrap().phrase)
        .collect();
    assert_eq!(
        phrases,
        ["до среды", "завтра", "к концу недели", "14.11.2026"]
    );
}

#[test]
fn decimal_numbers_and_versions_are_not_deadlines() {
    for text in [
        "Обновлю до версии 1.5.",
        "Сократим до 2.5 млн.",
        "Проверю на 0.5 с.",
    ] {
        assert!(find_in_text(text).is_none(), "{text}");
    }
    assert_eq!(
        find_in_text("Отправлю 14.11.2026.")
            .map(|found| found.phrase)
            .as_deref(),
        Some("14.11.2026")
    );
}

#[test]
fn negative_task_stays_null() {
    let utterances = [u("Проверю журнал ошибок.")];
    assert!(find(&utterances, &[0]).is_none());
    let outcome = reconcile(None, None);
    assert!(outcome.deadline.is_none());
    assert!(outcome.warning.is_none());
}

#[test]
fn model_invented_deadline_is_removed() {
    let outcome = reconcile(Some("до пятницы"), None);
    assert!(outcome.deadline.is_none());
    assert_eq!(outcome.warning, Some(Warning::DeadlineNotStated));
}

#[test]
fn extracted_phrase_overrides_model() {
    let utterances = [u("Сделаю до среды.")];
    let found = find(&utterances, &[0]).unwrap();
    let outcome = reconcile(Some("до четверга"), Some(&found));
    assert_eq!(outcome.deadline.as_deref(), Some("до среды"));
    assert_eq!(outcome.warning, Some(Warning::DeadlineRecovered));
}

#[test]
fn leftmost_longest_prefers_earlier_phrase() {
    let utterances = [u("Сделаю до среды или 14.11.2026.")];
    assert_eq!(find(&utterances, &[0]).unwrap().phrase, "до среды");
}

#[test]
fn supplied_ref_order_wins_over_utterance_index() {
    let utterances = [u("Сделаю до среды."), u("Позвоню в пятницу.")];
    let found = find(&utterances, &[1, 0]).unwrap();
    assert_eq!(found.utterance_index, 1);
    assert_eq!(found.phrase, "в пятницу");
}

#[test]
fn deadline_counted_back_from_an_event() {
    for (text, phrase) in [
        ("Давай за неделю до переезда.", "за неделю до"),
        ("Закажем за 3 дня до события.", "за 3 дня до"),
        ("Напомни за пару дней до дедлайна.", "за пару дней до"),
    ] {
        assert_eq!(
            find_in_text(text).map(|found| found.phrase).as_deref(),
            Some(phrase),
            "{text}"
        );
    }
    assert!(find_in_text("За неделю мы справились.").is_none());
}

#[test]
fn spoken_ordinal_dates_are_deadlines() {
    for (text, phrase) in [
        (
            "Жанна, собери деньги до первого октября.",
            "до первого октября",
        ),
        ("Освобожу кладовку к первому декабря.", "к первому декабря"),
        (
            "Заседание назначается на двадцатое ноября в десять тридцать.",
            "на двадцатое ноября",
        ),
        (
            "Переезд двадцать шестого января.",
            "двадцать шестого января",
        ),
        (
            "Следующая встреча тридцатого декабря в десять утра.",
            "тридцатого декабря",
        ),
    ] {
        assert_eq!(
            find_in_text(text).map(|found| found.phrase).as_deref(),
            Some(phrase),
            "{text}"
        );
    }
    for text in [
        "О партии от третьего сентября.",
        "Вторая половина ноября занята.",
        "В двадцатых числах января.",
        "Сделаю в третьей декаде ноября.",
    ] {
        assert!(find_in_text(text).is_none(), "{text}");
    }
}

#[test]
fn document_dates_and_compound_ids_are_not_deadlines() {
    assert!(find_in_text("Проверить договор от 12.05.2025.").is_none());
    assert!(find_in_text("Сверить акт №14-05/2026.").is_none());
    assert!(is_document_date_in_text(
        "Проверить договор от 12.05.2025.",
        "12.05.2025"
    ));
    assert!(!is_document_date_in_text(
        "Отправить отчёт 12.05.2025.",
        "12.05.2025"
    ));
    assert_eq!(
        find_in_text("Подготовить отчёт к следующему заседанию.")
            .map(|m| m.phrase)
            .as_deref(),
        Some("к следующему заседанию")
    );
    assert_eq!(
        find_in_text("Прогнать тесты к вечеру среды.")
            .map(|m| m.phrase)
            .as_deref(),
        Some("к вечеру среды")
    );
    assert!(find_in_text("Сейчас проверим журнал.").is_none());
    assert!(is_filler_deadline("сейчас"));
    assert!(is_filler_deadline("прямо сейчас"));
    assert!(is_filler_deadline("later"));
    assert!(!is_filler_deadline("до пятницы"));
    assert!(find_in_text("Сделать отчёт за Q2.").is_none());
    assert!(find_in_text("Закрыть этап Q2.").is_none());
    assert_eq!(
        find_in_text("Перенести запуск к Q3.")
            .map(|m| m.phrase)
            .as_deref(),
        Some("к Q3")
    );
    assert_eq!(
        find_in_text("Созвонимся в первой половине дня завтра.")
            .map(|m| m.phrase)
            .as_deref(),
        Some("в первой половине дня завтра")
    );
    assert_eq!(
        find_in_text("Отправлю ближе к вечеру.")
            .map(|m| m.phrase)
            .as_deref(),
        Some("ближе к вечеру")
    );
}

#[test]
fn reconcile_in_window_keeps_model_deadline_confirmed_in_neighbor_turns() {
    let utterances = [
        Utterance {
            start: 0.0,
            end: 1.0,
            speaker: "Борис".into(),
            text: "Я могу заказать машину, только скажите за сколько дней.".into(),
        },
        Utterance {
            start: 1.0,
            end: 2.0,
            speaker: "Анна".into(),
            text: "Давай за неделю до переезда.".into(),
        },
        Utterance {
            start: 2.0,
            end: 3.0,
            speaker: "Борис".into(),
            text: "Принято, заказ машины на мне.".into(),
        },
    ];
    let (out, turn) = reconcile_in_window(
        &[None],
        "Заказать машину на переезд за неделю до переезда",
        &utterances,
        &[2],
        &[2],
    );
    assert_eq!(out.deadline.as_deref(), Some("за неделю до"));
    assert_eq!(turn, Some(1));

    let mut long_dialogue: Vec<Utterance> = (0..122)
        .map(|i| u(&format!("Обсудили рабочий вопрос {i}.")))
        .collect();
    long_dialogue[118].text = "Тогда беру обновление стенда в работу.".into();
    long_dialogue[120].text = "Финальное обновление стенда ждём в пятницу.".into();
    let (out2, turn2) = reconcile_in_window(
        &[Some("до пятницы")],
        "Обновить стенд",
        &long_dialogue,
        &[108, 117, 118],
        &[108, 117, 118, 119],
    );
    assert_eq!(out2.deadline.as_deref(), Some("в пятницу"));
    assert_eq!(turn2, Some(120));

    let (ungrounded, turn3) = reconcile_in_window(
        &[Some("до среды")],
        "Обновить стенд",
        &long_dialogue,
        &[108, 117, 118],
        &[108, 117, 118, 119],
    );
    assert!(ungrounded.deadline.is_none());
    assert_eq!(ungrounded.warning, Some(Warning::DeadlineNotStated));
    assert!(turn3.is_none());
}

#[test]
fn deadline_handles_yo_less_quarter_short_day_and_preserved_context_stems() {
    assert_eq!(
        find_in_text("Запуск в четвертом квартале.").map(|d| d.phrase),
        Some("в четвертом квартале".to_string())
    );
    assert_eq!(
        find_in_text("Сдать отчёт до 5.10.").map(|d| d.phrase),
        Some("до 5.10".to_string())
    );
    assert!(find_in_text("Код 39.12 не дата.").is_none());
}
