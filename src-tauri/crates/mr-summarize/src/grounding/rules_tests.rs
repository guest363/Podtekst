use super::*;

fn numbers_supported(item: &str, source: &str) -> bool {
    numbers_supported_with_speakers(item, source, &[])
}

#[test]
fn numbers_support_grouped_clock_and_russian_words() {
    assert!(numbers_supported(
        "Оплатить 150 000 рублей.",
        "Оплатим 150 тысяч рублей."
    ));
    assert!(numbers_supported(
        "Скидка 25% к 14:30.",
        "Скидка двадцать пять процентов к 14 часам 30 минутам."
    ));
    assert!(numbers_supported(
        "Бюджет 150000.",
        "Бюджет сто пятьдесят тысяч."
    ));
    assert!(!numbers_supported(
        "Скидка 50%.",
        "Бюджет сто пятьдесят тысяч."
    ));
    assert!(!numbers_supported("Срок 3 дня.", "Выделили треть бюджета."));
    assert!(!numbers_supported("Срок 5 дней.", "На два три дня."));
    assert!(numbers_supported(
        "Сводка для события E03 от SPEAKER_01 выполнена на 100%.",
        "Сводка выполнена на 100 процентов."
    ));
    assert!(!numbers_supported(
        "План на Q3 выполнен на 100%.",
        "План на Q2 выполнен на 100 процентов."
    ));
    assert!(numbers_supported(
        "План на Q2 выполнен на 100%.",
        "План на Q2 выполнен на 100 процентов."
    ));
    assert!(numbers_supported(
        "Занять 3-4 часа на три задачи и 1,5 недели.",
        "Потратим три-четыре часа, 3 задачи, полторы недели."
    ));
    assert!(numbers_supported(
        "Лимит 2 млн рублей (2 000 000) и оценка 1,5 млн.",
        "Два миллиона рублей и полтора миллиона сверху."
    ));
    assert!(numbers_supported(
        "Оценка 1,5 млн и five tasks.",
        "Оценка полтора миллиона и 5 tasks."
    ));
    assert!(!numbers_supported("Лимит 2 млн.", "Лимит 2 рубля."));
    assert!(numbers_supported_with_speakers(
        "Спикер 2 предложил перенос.",
        "Предлагаю перенести релиз.",
        &["Спикер 2"],
    ));
}

#[test]
fn spoken_clock_times_are_supported() {
    for (item, source) in [
        (
            "Разбор переносится на понедельник в 11:00.",
            "Переносим с пятницы на понедельник на одиннадцать часов.",
        ),
        (
            "Заседание в 10:30.",
            "Назначается на двадцатое ноября в десять тридцать утра.",
        ),
        (
            "Дежурим до 20:00 по будням.",
            "Дежурим по очереди до восьми вечера, только по будням.",
        ),
        ("Созвон в 9:00.", "Созвонимся в девять утра."),
        ("Созвон в 21:00.", "Созвонимся в девять вечера."),
    ] {
        assert!(numbers_supported(item, source), "{item} <- {source}");
    }
    for (item, source) in [
        ("Встреча в 10:30.", "В зале двадцать тридцать стульев."),
        ("Разбор в 11:30.", "Переносим на одиннадцать часов."),
        ("Созвон в 9:15.", "Созвонимся в девять сорок пять."),
    ] {
        assert!(!numbers_supported(item, source), "{item} <- {source}");
    }
}

#[test]
fn spoken_dates_and_oblique_thousands_are_supported() {
    for (item, source) in [
        (
            "Сбор по 1500 рублей с семьи.",
            "Решено: собираем по тысяче пятьсот рублей с семьи.",
        ),
        (
            "Сбор 1250 рублей.",
            "Соберу тысячу двести пятьдесят рублей.",
        ),
        ("Экскурсия 18 октября.", "Проводим восемнадцатого октября."),
        (
            "Субботник 12 октября.",
            "Переносим субботник на двенадцатое октября.",
        ),
        ("Заседание 20 ноября.", "Назначается на двадцатое ноября."),
        ("Встреча 30 декабря.", "Назначаем на тридцатое декабря."),
        ("Переезд 26 января.", "Переезд двадцать шестого января."),
        ("Срок к 1 декабря.", "Освобожу к первому декабря."),
        (
            "К 18 декабря подготовить отчёт.",
            "Подготовь к восемнадцатому декабря.",
        ),
    ] {
        assert!(numbers_supported(item, source), "{item} <- {source}");
    }
    assert!(!numbers_supported(
        "Экскурсия 19 октября.",
        "Проводим восемнадцатого октября."
    ));
    assert!(!numbers_supported(
        "Сбор по 1600 рублей.",
        "Собираем по тысяче пятьсот рублей."
    ));
    assert!(!numbers_supported(
        "Запустить второй этап.",
        "Согласовали первый этап и пока остановились на нём."
    ));
    assert!(numbers_supported(
        "Сначала закрыть первый этап, затем остальное.",
        "Согласовали первый этап и пока остановились на нём."
    ));
    assert_eq!(russian_ordinal_ge2("двадцатого"), Some(20));
    assert_eq!(russian_ordinal_ge2("пятом"), Some(5));
    for word in ["вторых", "третьих", "вторник", "десяток"] {
        assert_eq!(russian_ordinal_ge2(word), None, "{word}");
    }
}

#[test]
fn ordinals_and_idioms_are_checked_accurately() {
    assert!(!numbers_supported(
        "Нанять третьего инженера.",
        "Нужен ещё один инженер, чтобы было 2 стабильных."
    ));
    assert!(numbers_supported(
        "Нанять второго инженера.",
        "Нужен ещё один инженер, чтобы было 2 стабильных."
    ));
    assert!(numbers_supported(
        "В первую очередь закрыть технический долг.",
        "Закрыть технический долг."
    ));
    assert!(numbers_supported(
        "Объединить два сервиса в один контур.",
        "Объединить сервис А и сервис Б."
    ));
}

#[test]
fn condition_supported_requires_explicit_caveat_and_rejects_questions() {
    assert!(!condition_supported(
        "Что здесь произошло?",
        "Что здесь произошло?",
        &[]
    ));
    assert!(!condition_supported(
        "Если что, выделить Бориса в резерв",
        "Если что, выделить Бориса в резерв",
        &[]
    ));
    assert!(!condition_supported(
        "Так, аналитический шлюз готов к проверке",
        "Так, аналитический шлюз готов к проверке",
        &[]
    ));
    assert!(condition_supported(
        "если успеем до пятницы",
        "Перенесём релиз, если успеем до пятницы",
        &[]
    ));
    assert!(condition_supported(
        "закрытое заседание",
        "Назначено закрытое заседание на вторник",
        &[]
    ));
}

#[test]
fn find_date_time_turn_picks_latest_turn_matching_both_date_and_time() {
    let mut utterances: Vec<Utterance> = (0..214)
        .map(|i| Utterance {
            start: i as f64,
            end: i as f64 + 1.0,
            speaker: "Собеседник 1".into(),
            text: format!("Обсудили документы по этапу {i}."),
        })
        .collect();
    utterances[205].text = "Предварительно смотрим двадцатое ноября.".into();
    utterances[210].text = "Может быть двадцатого ноября утром?".into();
    utterances[213].text =
        "Следующее заседание назначается на двадцатое ноября в десять тридцать.".into();
    assert_eq!(
        find_date_time_turn(
            "Следующее заседание назначено на 20 ноября в 10:30.",
            &utterances
        ),
        Some(213)
    );
    assert_eq!(
        find_date_time_turn("Подготовить отчёт 14.11.2026.", &utterances),
        None
    );
}

#[test]
fn numbers_and_hard_facts_guard_decimals_sentences_clock_and_symbols() {
    assert!(numbers_supported(
        "Бюджет 1,5 млн.",
        "Утвердили бюджет 1,5 млн."
    ));
    assert!(!numbers_supported(
        "Бюджет 5 млн.",
        "Утвердили бюджет 1,5 млн."
    ));
    assert!(numbers_supported(
        "Оплата 1000 рублей.",
        "Пункт 3. Тысяча рублей."
    ));
    assert!(!numbers_supported(
        "Оплата 3000 рублей.",
        "Пункт 3. Тысяча рублей."
    ));
    assert!(!numbers_supported(
        "Встреча в 2:05.",
        "Начали в 12 часов 25 минут."
    ));
    assert!(!numbers_supported("Встреча в 2:00.", "Начали в 12 часов."));
    assert!(hard_facts_supported(
        "Скидка 25%.",
        &[],
        "Скидка 25%.",
        &crate::text::normalize("Скидка 25%.")
    ));
    assert!(!hard_facts_supported(
        "Сумма $100.",
        &[],
        "Сумма 100 рублей.",
        &crate::text::normalize("Сумма 100 рублей.")
    ));
    assert!(numbers_supported(
        "Срок 14.11.2026.",
        "Встреча назначена на 14 ноября 2026 года."
    ));
    assert!(numbers_supported(
        "Перезвоним во второй половине дня.",
        "Перезвоним после обеда."
    ));
    assert!(hard_facts_supported(
        "Prepare the quarterly review by Friday.",
        &[],
        "Draft the quarterly summary before Friday.",
        &crate::text::normalize("Draft the quarterly summary before Friday.")
    ));
    assert!(!hard_facts_supported(
        "Перенести базу на Postgres.",
        &[],
        "Настроить почту в Postfix.",
        &crate::text::normalize("Настроить почту в Postfix.")
    ));
}
