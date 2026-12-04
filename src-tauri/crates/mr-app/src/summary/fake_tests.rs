use super::*;

#[test]
fn extracts_first_two_non_empty_utterances() {
    let prompt = "## Кратко\n<<<DATA_abc_BEGIN>>>\n[#0 | S]: Обсудили срок запуска.\n[#1 | S]: Проверили отчёт.\n<<<DATA_abc_END>>>\n";
    assert_eq!(
        utterance_texts(prompt),
        vec!["Обсудили срок запуска.", "Проверили отчёт."]
    );
    assert!(utterance_texts("no data").is_empty());
}
