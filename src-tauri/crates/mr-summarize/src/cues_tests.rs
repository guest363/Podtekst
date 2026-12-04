use super::*;

#[test]
fn morphology_and_questions() {
    assert!(decision_cue("Решили перенести запуск."));
    assert!(task_cue("Борис доделает отчёт."));
    assert!(task_cue("Обновить документацию."));
    assert!(action_verb("доделает"));
    assert!(question_line("Когда запускаем?"));
    assert!(question_line("Какой срок?"));
    assert!(!question_line("Обсудили срок."));
    assert!(!question_line("Если у меня будут вопросы, я их задам."));
}

#[test]
fn negated_decisions_are_not_decisions() {
    for text in [
        "Пока не решили, когда запуск.",
        "Не согласовали бюджет.",
        "Не утвердили план.",
        "Не приняли финальную версию.",
    ] {
        assert!(!decision_cue(text), "{text}");
    }
}

#[test]
fn recap_decisions_are_not_decisions() {
    for text in [
        "Итоги: запуск, подсказки, журнал.",
        "Тогда договорились. Итоги: запуск и подсказки.",
        "Тогда договорились; журнал и подсказки.",
    ] {
        assert!(!decision_cue(text), "{text}");
        assert!(decision_recap(text));
    }
    assert!(decision_cue("Тогда договорились перенести запуск."));
}

#[test]
fn questions_without_trailing_mark_are_questions() {
    assert!(question_line("Ещё вопрос: нужен ли новый сервер"));
    assert!(question_line("Нужен ли отдельный стенд"));
    assert!(question_line("Стоит ли переносить встречу"));
    assert!(question_line("Вопрос по бюджету"));
}

#[test]
fn beru_does_not_match_naberu() {
    assert!(!task_cue("Я тебе наберу."));
    assert!(!task_cue("Я тебя наберу."));
    assert!(task_cue("Беру на себя проверку."));
    assert!(!action_verb("наберу"));
    assert!(action_verb("позвонить"));
}

#[test]
fn requirement_and_risk_lines_are_rejected() {
    for text in [
        "Убедиться, что если модель не скачана, пользователь видит кнопку.",
        "Требование: кнопка должна быть доступна.",
        "Риск: пользователь не увидит кнопку.",
        "Нужно увидеть кнопку на экране.",
    ] {
        assert!(task_rejected(text), "{text}");
    }
    assert!(!task_rejected("Борис обновит экран до вторника."));
    assert!(!task_rejected("Подготовить требования к релизу."));
}
