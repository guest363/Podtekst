use super::*;

#[test]
fn seven_builtins_universal_last_plus_methodologies() {
    let builtins: Vec<_> = all()
        .iter()
        .filter(|p| p.kind == PresetKind::Builtin)
        .collect();
    assert_eq!(builtins.len(), 7);
    assert_eq!(builtins[6].id, "universal");
    assert_eq!(all().len(), 10);
    let mut ids: Vec<_> = all().iter().map(|p| p.id.as_ref()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 10);
}

#[test]
fn sensitive_only_legal_psychology_and_soap() {
    for p in all() {
        assert_eq!(
            p.sensitive,
            matches!(p.id.as_ref(), "legal" | "psychology" | "soap"),
            "{}",
            p.id
        );
    }
}

#[test]
fn sections_and_roles_follow_catalog() {
    let legal = get("legal").unwrap();
    assert_eq!(legal.sections[0].id, "substance");
    assert_eq!(legal.sections[0].role, SectionRole::Plain);
    assert_eq!(legal.sections[5].id, "next_steps");
    assert_eq!(legal.sections[5].role, SectionRole::Task);
    let lecture = get("lecture").unwrap();
    assert!(lecture
        .sections
        .iter()
        .all(|s| s.role == SectionRole::Plain));
    let scrum = get("scrum").unwrap();
    assert_eq!(scrum.sections[0].role, SectionRole::Status);
    assert_eq!(scrum.sections[3].role, SectionRole::Decision);
    assert_eq!(scrum.sections[4].role, SectionRole::Task);
    let star = get("star").unwrap();
    assert_eq!(star.kind, PresetKind::Methodology);
    assert!(star.sections.iter().all(|s| s.role == SectionRole::Plain));
}

#[test]
fn prompt_versions_are_pinned() {
    for p in all() {
        assert!(p.prompt_version.starts_with(&format!("{}-v", p.id)));
        assert!(get(&p.id).is_some());
    }
    assert_eq!(get("meeting").unwrap().prompt_version, "meeting-v10");
    assert_eq!(get("universal").unwrap().prompt_version, "universal-v10");
    assert_eq!(get("legal").unwrap().prompt_version, "legal-v10");
    assert_eq!(get("spin").unwrap().prompt_version, "spin-v4");
    assert!(require("other").is_err());
}

#[test]
fn detail_overrides_duration() {
    assert_eq!(Detail::Short.max_tokens(), 768);
    assert_eq!(Detail::Normal.max_tokens(), 1280);
    assert_eq!(Detail::Long.max_tokens(), 1792);
    assert!(matches!(Detail::parse("long"), Ok(Detail::Long)));
}
