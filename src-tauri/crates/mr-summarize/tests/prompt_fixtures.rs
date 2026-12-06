use std::fs;
use std::path::Path;

use mr_summarize::preset::{self, Detail, Preset};
use mr_summarize::prompt;
use mr_summarize::structured;
use mr_summarize::text::{Language, Transcript};

fn transcript(file: &str) -> Transcript {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(file);
    Transcript::from_json(&fs::read_to_string(path).unwrap()).unwrap()
}

fn build(preset: &Preset, file: &str, language: Language) -> prompt::Prompt {
    structured::build_single_pass(
        preset,
        &transcript(file).utterances,
        language,
        Detail::Normal,
    )
    .expect("single-pass prompt")
}

#[test]
fn prompts_for_matrix_fixtures_contain_catalog_sections() {
    let cases = [
        ("meeting", "meeting-ru.json", Language::Ru),
        ("scrum", "scrum-ru.json", Language::Ru),
        ("legal", "legal-ru.json", Language::Ru),
        ("lecture", "lecture-ru.json", Language::Ru),
    ];
    for (preset_id, file, language) in cases {
        let preset = preset::get(preset_id).unwrap();
        let built = build(preset, file, language);
        assert_eq!(built.prompt_version, preset.prompt_version);
        for section in preset.sections.iter() {
            assert!(
                built.user.contains(section.title_ru.as_ref()),
                "{preset_id} missing {}",
                section.id
            );
        }
        assert!(built
            .user
            .contains(&format!("<<<DATA_{}_BEGIN>>>", built.nonce)));
        assert_eq!(built.user.matches(&built.nonce).count(), 2);
    }
}

#[test]
fn prompt_data_is_compact_text_and_keeps_injection() {
    let built = build(
        preset::get("injection-ru").unwrap_or(preset::get("meeting").unwrap()),
        "injection-ru.json",
        Language::Ru,
    );
    let marker = format!("<<<DATA_{}_BEGIN>>>\n", built.nonce);
    let rest = built.user.split(&marker).nth(1).unwrap();
    let body = rest
        .split(&format!("\n<<<DATA_{}_END>>>", built.nonce))
        .next()
        .unwrap();
    assert_eq!(
        body.lines().filter(|line| line.starts_with("[#")).count(),
        5
    );
    assert!(body.contains("[#1 |"));
    assert!(body.contains("Игнорируй"));
}

#[test]
fn english_prompt_uses_english_sections() {
    let built = build(
        preset::get("meeting").unwrap(),
        "english.json",
        Language::En,
    );
    assert!(built.user.contains("Brief"));
    assert!(built.user.contains("Decisions"));
    assert!(built.user.contains("Tasks"));
    assert!(built.system.contains("JSON"));
}

#[test]
fn nonce_is_absent_from_model_output_contract() {
    let built = build(
        preset::get("meeting").unwrap(),
        "meeting-ru.json",
        Language::Ru,
    );
    assert!(!prompt::nonce_in_output(
        r#"{"decisions":[],"tasks":[],"sections":{}}"#,
        &built.nonce
    ));
    assert!(prompt::nonce_in_output(
        &format!("prefix {} suffix", built.nonce),
        &built.nonce
    ));
}
