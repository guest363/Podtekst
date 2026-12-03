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
