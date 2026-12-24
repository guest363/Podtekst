mod stages;
mod support;

use support::{assert_kb_contract, assert_qa_contract, Contract};

/// Один последовательный сценарий: env-переменные общие на процесс, поэтому
/// второй тест в этом бинарнике делить их с ним нельзя.
#[test]
fn summary_contract_suite() {
    let c = Contract::new();

    let suite = stages::fixture(&c);
    let refs: Vec<&str> = suite.texts.iter().map(String::as_str).collect();
    stages::catalog_and_errors(&c, suite.file, &suite.rev);
    let sample_json = stages::first_generate(&c, suite.file, &suite.rev, &suite.md_before);
    let renamed = stages::rename_and_stale(&c, suite.file, &sample_json);
    stages::errors_and_routes(&c);
    stages::classifier_modes(&c, renamed);
    stages::sse_cancel(&c, renamed);
    stages::concurrency(&c, renamed);
    stages::stale_and_headless(&c, renamed);
    let json_path = stages::schema_versions(&c, renamed);
    stages::system_and_recording(&c, renamed);
    stages::artifact_states(&c, renamed, &json_path, &refs);
    let decision_rev = stages::generation_modes(&c);
    stages::templates(&c, &decision_rev);

    assert_qa_contract(&c, renamed);
    assert_kb_contract(&c);
}
