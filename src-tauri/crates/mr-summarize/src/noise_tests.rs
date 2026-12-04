use super::{is_housekeeping_item, skip_utterance_in_prompt_turn};

fn skip_same_speaker(raw: &str, total_non_empty: usize) -> bool {
    skip_utterance_in_prompt_turn(raw, total_non_empty, true)
}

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
    assert!(!skip_same_speaker("Привет, коллеги!", 5));
    assert!(skip_same_speaker("Привет, коллеги, как слышно?", 12));
    assert!(skip_same_speaker("Угу", 12));
    assert!(!skip_same_speaker(
        "Решили перенести релиз на пятницу из-за ошибки сервиса",
        12
    ));
    assert!(!skip_same_speaker(
        "Добрый день, мы переходим к обсуждению бюджета и договоров на следующий год",
        12
    ));
    assert!(!skip_same_speaker(
        "Все собрали необходимые справки и выписки по счёту для передачи судье",
        12
    ));
}

#[test]
fn speaker_change_preserves_assent_replies() {
    for assent in [
        "Да",
        "Ок",
        "Хорошо",
        "Понял",
        "Давайте",
        "Согласен",
        "Yes",
        "Ok",
        "Agreed",
    ] {
        assert!(
            !skip_utterance_in_prompt_turn(assent, 20, false),
            "согласие другого спикера должно оставаться: {assent}"
        );
    }
    for filler in ["Да", "Ок", "Хорошо", "Понял", "Давайте", "Yes", "Ok"] {
        assert!(
            skip_utterance_in_prompt_turn(filler, 20, true),
            "повтор одного спикера отсеивается как междометие: {filler}"
        );
    }
    assert!(skip_utterance_in_prompt_turn("Угу", 20, false));
}
