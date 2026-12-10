use super::*;

fn u(text: &str) -> Utterance {
    Utterance {
        start: 0.0,
        end: 1.0,
        speaker: "A".into(),
        text: text.into(),
    }
}

fn phrase(text: &str) -> Option<String> {
    find_in_text(text).map(|found| found.phrase)
}

#[test]
fn recall_russian_and_english_deadlines() {
    let cases = [
        ("Сделаю отчёт до среды.", "до среды"),
        ("Позвоню завтра.", "завтра"),
        ("Проверю к концу недели.", "к концу недели"),
        ("Отправлю 14.11.2026.", "14.11.2026"),
        ("I will send the report by Friday.", "by Friday"),
        ("We will check it tomorrow.", "tomorrow"),
        (
            "Prepare the deck by the end of the week.",
            "by the end of the week",
        ),
        ("Ship it on November 14.", "November 14"),
    ];
    let utterances: Vec<_> = cases.iter().map(|(text, _)| u(text)).collect();
    for (idx, (text, expected)) in cases.iter().enumerate() {
        assert_eq!(
            find(&utterances, &[idx]).map(|f| f.phrase).as_deref(),
            Some(*expected),
            "{text}"
        );
    }
}

#[test]
fn reconcile_handles_placeholders_inventions_and_overrides() {
    for input in [None, Some("no deadline")] {
        let outcome = reconcile(input, None);
        assert!(
            outcome.deadline.is_none() && outcome.warning.is_none(),
            "{input:?}"
        );
    }

    let invented = reconcile(Some("до пятницы"), None);
    assert!(invented.deadline.is_none());
    assert_eq!(invented.warning, Some(Warning::DeadlineNotStated));

    let found = find(&[u("Сделаю до среды.")], &[0]).unwrap();
    let overridden = reconcile(Some("до четверга"), Some(&found));
    assert_eq!(overridden.deadline.as_deref(), Some("до среды"));
    assert_eq!(overridden.warning, Some(Warning::DeadlineRecovered));
}

#[test]
fn find_in_text_extracts_valid_deadlines_and_rejects_non_deadlines() {
    for (text, expected) in [
        ("Давай за неделю до переезда.", "за неделю до"),
        ("Закажем за 3 дня до события.", "за 3 дня до"),
        ("Напомни за пару дней до дедлайна.", "за пару дней до"),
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
        (
            "Подготовить отчёт к следующему заседанию.",
            "к следующему заседанию",
        ),
        ("Прогнать тесты к вечеру среды.", "к вечеру среды"),
        ("Перенести запуск к Q3.", "к Q3"),
        (
            "Созвонимся в первой половине дня завтра.",
            "в первой половине дня завтра",
        ),
        ("Отправлю ближе к вечеру.", "ближе к вечеру"),
        ("Запуск в четвертом квартале.", "в четвертом квартале"),
        ("Сдать отчёт до 5.10.", "до 5.10"),
    ] {
        assert_eq!(phrase(text).as_deref(), Some(expected), "{text}");
    }

    for text in [
        "Обновлю до версии 1.5.",
        "Сократим до 2.5 млн.",
        "Проверю на 0.5 с.",
        "Проверю журнал ошибок.",
        "За неделю мы справились.",
        "О партии от третьего сентября.",
        "Вторая половина ноября занята.",
        "В двадцатых числах января.",
        "Сделаю в третьей декаде ноября.",
        "Проверить договор от 12.05.2025.",
        "Сверить акт №14-05/2026.",
        "Сейчас проверим журнал.",
        "Сделать отчёт за Q2.",
        "Закрыть этап Q2.",
        "Код 39.12 не дата.",
    ] {
        assert!(find_in_text(text).is_none(), "{text}");
    }

    assert!(is_document_date_in_text(
        "Проверить договор от 12.05.2025.",
        "12.05.2025"
    ));
    assert!(!is_document_date_in_text(
        "Отправить отчёт 12.05.2025.",
        "12.05.2025"
    ));
    for w in ["сейчас", "прямо сейчас", "later"] {
        assert!(is_filler_deadline(w), "{w}");
    }
    assert!(!is_filler_deadline("до пятницы"));
}

#[test]
fn leftmost_longest_and_supplied_ref_order_hold() {
    let earlier = [u("Сделаю до среды или 14.11.2026.")];
    assert_eq!(find(&earlier, &[0]).unwrap().phrase, "до среды");

    let ordered = [u("Сделаю до среды."), u("Позвоню в пятницу.")];
    let found = find(&ordered, &[1, 0]).unwrap();
    assert_eq!(found.utterance_index, 1);
    assert_eq!(found.phrase, "в пятницу");
}

#[test]
fn reconcile_in_window_keeps_model_deadline_confirmed_in_neighbor_turns() {
    let utterances = [
        Utterance {
            speaker: "Борис".into(),
            ..u("Я могу заказать машину, только скажите за сколько дней.")
        },
        Utterance {
            speaker: "Анна".into(),
            ..u("Давай за неделю до переезда.")
        },
        Utterance {
            speaker: "Борис".into(),
            ..u("Принято, заказ машины на мне.")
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
