use super::*;

#[test]
fn catalog_layout_sensitivity_and_version_prefixes_hold() {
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
    for p in all() {
        assert_eq!(
            p.sensitive,
            matches!(p.id.as_ref(), "legal" | "psychology" | "soap"),
            "{}",
            p.id
        );
        assert!(p.prompt_version.starts_with(&format!("{}-v", p.id)));
        assert!(get(&p.id).is_some());
    }
    assert!(require("other").is_err());
}
