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
        "Сводка по этапам Q1–Q4 и событию E03 выполнена на 100%.",
        "Сводка выполнена на 100 процентов."
    ));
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
