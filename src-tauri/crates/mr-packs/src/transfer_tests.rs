use super::import::read_entry_limited;
use super::merge::{prepare_people, prepare_voiceprints};
use super::*;
use crate::testutil::tmp_app;

fn write_zip(path: &Path, entries: &[(&str, &[u8])]) {
    let file = std::fs::File::create(path).unwrap();
    let mut writer = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    for (name, data) in entries {
        writer.start_file(*name, options).unwrap();
        std::io::Write::write_all(&mut writer, data).unwrap();
    }
    writer.finish().unwrap();
}

#[test]
fn merge_voiceprints_rejects_mismatched_spaces() {
    let (_g, app) = tmp_app("vp-space-mismatch");
    let target = crate::packs_root_dir(&app).join("default");
    std::fs::create_dir_all(&target).unwrap();
    let existing = r#"{"version": 3, "embedding_space": "space-a", "profiles": []}"#;
    std::fs::write(target.join("voiceprints.json"), existing).unwrap();
    let new_vp = json!({
        "version": 3,
        "embedding_space": "space-b",
        "profiles": [{"name": "Голос"}],
    });
    assert!(prepare_voiceprints(&target, &new_vp, "space-b").is_err());
    assert_eq!(
        std::fs::read_to_string(target.join("voiceprints.json")).unwrap(),
        existing
    );
}

#[test]
fn import_json_preserves_manifest_metadata() {
    let (_g, app) = tmp_app("json-meta");
    let pack = crate::create_pack(&app, "Пакет", "Описание пакета").unwrap();
    crate::set_pack_enabled(&app, &pack.id, false).unwrap();
    let out = app.join("pack.voicepack.json");
    export_pack(&app, &pack.id, &out, false).unwrap();
    let imported = import_pack(&app, &out, false).unwrap();
    assert_eq!(imported.description, "Описание пакета");
    assert_eq!(imported.version, 2);
    assert!(!imported.enabled);
}

#[test]
fn export_import_roundtrip() {
    let (_g, app) = tmp_app("roundtrip");
    let pack = crate::create_pack(&app, "Тестовая команда", "roundtrip").unwrap();
    assert!(!pack.id.is_empty());
    crate::ensure_default_pack(&app).unwrap();
    std::fs::write(
        app.join("packs").join("default").join("people.json"),
        r#"[{"name": "Тестовый Голос", "role": "Роль"}]"#,
    )
    .unwrap();
    std::fs::write(
            app.join("packs").join("default").join("voiceprints.json"),
            r#"{"version": 3, "embedding_space": "test-space-192d", "profiles": [{"name": "Тестовый Голос"}]}"#,
        )
        .unwrap();
    let out = app.join("export.voicepack.zip");
    export_pack(&app, "default", &out, false).unwrap();
    assert!(out.exists());
    let imported = import_pack(&app, &out, false).unwrap();
    assert_ne!(imported.id, "default");
    assert_eq!((imported.people_count, imported.voiceprints_count), (1, 1));
    assert_eq!(
        imported.description,
        "Локальная база участников и голосовых отпечатков"
    );
}

#[test]
fn import_rejects_file_without_pack_data() {
    let (_g, app) = tmp_app("import-no-data");
    let src = app.join("src");
    fs::create_dir_all(&src).unwrap();
    write_zip(
        &src.join("wrapped.voicepack.zip"),
        &[
            ("default.voicepack.zip", &b"PK\x05\x06"[..]),
            ("readme.txt", &b"not a pack"[..]),
        ],
    );
    write_zip(
        &src.join("empty-manifest.voicepack.zip"),
        &[("manifest.json", &b"{}"[..])],
    );
    for (name, text) in [
        ("foreign.json", r#"{"manifest": {}}"#),
        ("people.json", r#"[{"name": "Спикер 1"}]"#),
        (
            "voiceprints.json",
            r#"{"version": 3, "profiles": [{"name": "Спикер 1"}]}"#,
        ),
        (
            "manifest.json",
            r#"{"id": "default", "name": "Профиль", "version": 2, "enabled": true}"#,
        ),
    ] {
        fs::write(src.join(name), text).unwrap();
    }
    let mut files: Vec<PathBuf> = fs::read_dir(&src)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    assert_eq!(files.len(), 6);
    for path in files {
        for merge in [false, true] {
            let error = import_pack(&app, &path, merge).unwrap_err();
            assert!(
                error.to_string().contains("нет данных"),
                "{path:?}: {error}"
            );
        }
    }

    let packs = crate::list_packs(&app).unwrap();
    assert_eq!(packs.len(), 1);
    assert_eq!(packs[0].id, "default");
    assert_eq!(packs[0].people_count, 0);

    let entries: Vec<String> = fs::read_dir(packs_root_dir(&app))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(entries, vec!["default".to_string()]);
}

#[test]
fn merge_people_keeps_existing_on_bad_import() {
    let (_g, app) = tmp_app("merge");
    let target = crate::packs_root_dir(&app).join("default");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("people.json"), r#"[{"name": "Анна"}]"#).unwrap();
    let new = json!([{"name": "Борис"}]);
    let merged = prepare_people(&target, &new).unwrap();
    write_json_atomic(&target.join("people.json"), &merged).unwrap();
    let text = std::fs::read_to_string(target.join("people.json")).unwrap();
    assert!(text.contains("Анна") && text.contains("Борис"));
}

#[test]
fn merge_voiceprints_survives_non_object_existing() {
    let (_g, app) = tmp_app("vp");
    let target = crate::packs_root_dir(&app).join("default");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("voiceprints.json"), r#"[1,2]"#).unwrap();
    let new_vp = json!({"version": 2, "profiles": [{"name": "Голос"}]});
    let merged = prepare_voiceprints(&target, &new_vp, "space-a").unwrap();
    write_json_atomic(&target.join("voiceprints.json"), &merged).unwrap();
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(target.join("voiceprints.json")).unwrap())
            .unwrap();
    assert_eq!(v["version"], 3);
    assert_eq!(v["embedding_space"], "space-a");
    assert_eq!(v["profiles"].as_array().unwrap().len(), 1);
}

#[test]
fn merge_voiceprints_keeps_existing_profile_on_collision() {
    let (_g, app) = tmp_app("vp-merge");
    let target = crate::packs_root_dir(&app).join("default");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(
            target.join("voiceprints.json"),
            r#"{"version": 3, "embedding_space": "s", "profiles": [{"name": "Профиль A", "embedding": [1.0]}]}"#,
        )
        .unwrap();
    let new_vp = json!({
        "version": 3,
        "embedding_space": "s",
        "profiles": [
            {"name": "профиль a", "embedding": [2.0]},
            {"name": "Профиль B", "embedding": [3.0]},
        ],
    });
    let merged = prepare_voiceprints(&target, &new_vp, "s").unwrap();
    write_json_atomic(&target.join("voiceprints.json"), &merged).unwrap();
    let v: Value =
        serde_json::from_str(&std::fs::read_to_string(target.join("voiceprints.json")).unwrap())
            .unwrap();
    let profiles = v["profiles"].as_array().unwrap();
    assert_eq!(profiles.len(), 2);
    let kept = profiles.iter().find(|p| p["name"] == "Профиль A").unwrap();
    assert_eq!(kept["embedding"][0].as_f64(), Some(1.0));
}

#[test]
fn merge_voiceprints_errors_on_corrupted_existing() {
    let (_g, app) = tmp_app("corrupt-vp");
    let target = crate::packs_root_dir(&app).join("default");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join("voiceprints.json"), "не json").unwrap();
    assert!(prepare_voiceprints(&target, &json!({}), "s").is_err());
    assert_eq!(
        std::fs::read_to_string(target.join("voiceprints.json")).unwrap(),
        "не json"
    );
}

#[test]
fn merge_writes_snippets_only_for_surviving_profiles() {
    let (_g, app) = tmp_app("merge-snippets");
    crate::ensure_default_pack(&app).unwrap();
    let target = crate::packs_root_dir(&app).join("default");
    fs::create_dir_all(target.join("snippets")).unwrap();
    fs::write(
        target.join("voiceprints.json"),
        r#"{"version": 3, "embedding_space": "s", "profiles": [{"name": "Анна"}]}"#,
    )
    .unwrap();
    let src = app.join("in.voicepack.zip");
    write_zip(
        &src,
        &[
            (
                "voiceprints.json",
                r#"{"version": 3, "embedding_space": "s", "profiles": [
                        {"name": "Анна", "prototypes": [{"snippet_relpath": "snippets/anna.wav"}]},
                        {"name": "Борис", "prototypes": [{"snippet_relpath": "snippets/boris.wav"}]}
                    ]}"#
                .as_bytes(),
            ),
            ("snippets/anna.wav", b"anna"),
            ("snippets/boris.wav", b"boris"),
        ],
    );
    import_pack(&app, &src, true).unwrap();
    assert!(!target.join("snippets/anna.wav").exists());
    assert!(target.join("snippets/boris.wav").is_file());
    let vp: Value =
        serde_json::from_str(&fs::read_to_string(target.join("voiceprints.json")).unwrap())
            .unwrap();
    assert_eq!(vp["profiles"].as_array().unwrap().len(), 2);
}

#[test]
fn duplicate_snippet_names_in_archive_are_rejected() {
    let (_g, app) = tmp_app("dup-snippets");
    let src = app.join("dup.voicepack.zip");
    write_zip(
        &src,
        &[
            ("people.json", r#"[{"name": "Спикер 1"}]"#.as_bytes()),
            ("snippets/a.wav", b"one"),
            ("snippets/./a.wav", b"two"),
        ],
    );
    let error = import_pack(&app, &src, false).unwrap_err();
    assert!(error.to_string().contains("несколько раз"), "{error}");
    assert_eq!(crate::list_packs(&app).unwrap().len(), 1);
}

#[test]
fn export_errors_on_corrupted_people_json() {
    let (_g, app) = tmp_app("export-corrupt");
    crate::ensure_default_pack(&app).unwrap();
    let dir = crate::packs_root_dir(&app).join("default");
    std::fs::write(dir.join("people.json"), "не json").unwrap();
    let out = app.join("bad.voicepack.json");
    assert!(export_pack(&app, "default", &out, false).is_err());
}

#[test]
fn corrupted_people_json_in_archive_blocks_import() {
    let (_g, app) = tmp_app("import-corrupt-people");
    let src = app.join("bad.voicepack.zip");
    write_zip(&src, &[("people.json", b"{ broken")]);
    let error = import_pack(&app, &src, false).unwrap_err();
    assert!(error.to_string().contains("повреждён"), "{error}");
}

#[test]
fn zip_slip_entries_never_escape_target() {
    let (_g, app) = tmp_app("zip-slip");
    let src = app.join("evil.voicepack.zip");
    write_zip(
        &src,
        &[
            // Данные пакета - иначе импорт отвергается до записи сниппетов.
            ("people.json", r#"[{"name": "Спикер 1"}]"#.as_bytes()),
            ("snippets/../../escaped.wav", &b"RIFF"[..]),
            ("snippets/C:\\Users\\Public\\escaped.wav", &b"RIFF"[..]),
            ("../escaped.wav", &b"RIFF"[..]),
        ],
    );
    let imported = import_pack(&app, &src, false).unwrap();
    for path in [
        app.join("escaped.wav"),
        app.join("packs").join("escaped.wav"),
        app.parent().unwrap().join("escaped.wav"),
    ] {
        assert!(!path.exists(), "архив записал {path:?}");
    }
    let snippets = crate::packs_root_dir(&app)
        .join(&imported.id)
        .join("snippets");
    assert_eq!(std::fs::read_dir(snippets).unwrap().count(), 0);
}

#[test]
fn oversized_zip_entry_is_rejected() {
    let (_g, app) = tmp_app("zip-bomb");
    let src = app.join("bomb.zip");
    let zeros = [0u8; 32];
    write_zip(&src, &[("snippets/a.wav", &zeros[..])]);

    let mut archive = zip::ZipArchive::new(std::fs::File::open(&src).unwrap()).unwrap();
    let mut entry = archive.by_index(0).unwrap();
    let mut consumed = 0;
    assert!(read_entry_limited(&mut entry, &mut consumed, 16, 1024).is_err());

    let mut archive = zip::ZipArchive::new(std::fs::File::open(&src).unwrap()).unwrap();
    let mut entry = archive.by_index(0).unwrap();
    let mut consumed = 0;
    assert!(read_entry_limited(&mut entry, &mut consumed, 1024, 24).is_err());
}

#[test]
fn import_preserves_incoming_embedding_space() {
    let (_g, app) = tmp_app("import-space");
    let src = app.join("pack.json");
    std::fs::write(
            &src,
            r#"{"manifest":{"id":"x"},"people":[],"voiceprints":{"version":2,"embedding_space":"space-a","profiles":[{"name":"A"}]}}"#,
        )
        .unwrap();
    let pack = import_pack(&app, &src, false).unwrap();
    let v: Value = serde_json::from_str(
        &std::fs::read_to_string(
            crate::packs_root_dir(&app)
                .join(&pack.id)
                .join("voiceprints.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(v["version"], 3);
    assert_eq!(v["embedding_space"], "space-a");
    assert_eq!(v["profiles"].as_array().unwrap().len(), 1);

    let src2 = app.join(".import-123-tmp.json");
    std::fs::write(
        &src2,
        r#"{"voiceprints":{"version":2,"profiles":[{"name":"A"}]}}"#,
    )
    .unwrap();
    let pack2 = import_pack_with_space(&app, &src2, false, "space-b").unwrap();
    assert_eq!(pack2.id, "imported-pack");
    let v2: Value = serde_json::from_str(
        &std::fs::read_to_string(
            crate::packs_root_dir(&app)
                .join(&pack2.id)
                .join("voiceprints.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(v2["version"], 3);
    assert_eq!(v2["embedding_space"], "space-b");
    assert_eq!(v2["profiles"].as_array().unwrap().len(), 1);
}

#[test]
fn failed_import_leaves_no_visible_pack_or_staging() {
    let (_g, app) = tmp_app("import-atomic-fail");
    let src = app.join("broken.voicepack.zip");
    write_zip(
        &src,
        &[
            ("people.json", r#"[{"name": "Спикер 1"}]"#.as_bytes()),
            ("manifest.json", br#"{"id": "broken", "name": 123}"#),
        ],
    );
    assert!(import_pack(&app, &src, false).is_err());

    let packs = crate::list_packs(&app).unwrap();
    assert_eq!(packs.len(), 1);
    assert_eq!(packs[0].id, "default");

    let entries: Vec<String> = fs::read_dir(packs_root_dir(&app))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    assert_eq!(entries, vec!["default".to_string()]);
}

#[test]
fn zip_export_is_atomic_and_cleans_up_tmp() {
    let (_g, app) = tmp_app("zip-atomic-export");
    ensure_default_pack(&app).unwrap();

    let out_dir = app.join("exports");
    let ok_path = out_dir.join("ok.voicepack.zip");
    export_pack(&app, "default", &ok_path, false).unwrap();
    assert!(ok_path.is_file());

    let missing_path = out_dir.join("missing.voicepack.zip");
    assert!(matches!(
        export_pack(&app, "no-such-pack", &missing_path, false),
        Err(PacksError::NotFound(_))
    ));
    assert!(!missing_path.exists());

    fs::create_dir_all(packs_root_dir(&app).join("default/snippets/bad.wav")).unwrap();
    let fail_path = out_dir.join("fail.voicepack.zip");
    assert!(export_pack(&app, "default", &fail_path, true).is_err());
    assert!(!fail_path.exists());

    let dir_target = out_dir.join("existing-dir.voicepack.zip");
    fs::create_dir_all(&dir_target).unwrap();
    assert!(export_pack(&app, "default", &dir_target, false).is_err());

    let has_tmp = fs::read_dir(&out_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .any(|e| e.file_name().to_string_lossy().ends_with(".tmp"));
    assert!(!has_tmp, "после экспорта не должно оставаться .tmp");
}

#[test]
fn merge_dropped_duplicate_does_not_fill_missing_slot() {
    let (_g, app) = tmp_app("merge-missing-slot");
    crate::ensure_default_pack(&app).unwrap();
    let target = crate::packs_root_dir(&app).join("default");
    fs::create_dir_all(target.join("snippets")).unwrap();
    fs::write(
            target.join("voiceprints.json"),
            r#"{"version": 3, "embedding_space": "s", "profiles": [{"name": "Спикер 1", "prototypes": [{"snippet_relpath": "snippets/s1.wav"}]}]}"#,
        )
        .unwrap();
    let src = app.join("in.voicepack.zip");
    write_zip(
            &src,
            &[
                (
                    "voiceprints.json",
                    r#"{"version": 3, "embedding_space": "s", "profiles": [
                        {"name": "Спикер 1", "prototypes": [{"snippet_relpath": "snippets/s1.wav"}]},
                        {"name": "Спикер 2", "prototypes": [{"snippet_relpath": "snippets/s2.wav"}]}
                    ]}"#
                    .as_bytes(),
                ),
                ("snippets/s1.wav", b"foreign"),
                ("snippets/s2.wav", b"accepted"),
            ],
        );
    import_pack(&app, &src, true).unwrap();
    assert!(!target.join("snippets/s1.wav").exists());
    assert_eq!(
        fs::read(target.join("snippets/s2.wav")).unwrap(),
        b"accepted"
    );
}

#[test]
fn temp_guard_removes_file_on_drop_and_keeps_on_disarm() {
    let (_g, app) = tmp_app("temp-guard");
    let drop_path = app.join("drop.wav");
    {
        let guard = TempGuard::file(drop_path.clone());
        fs::write(guard.path(), b"tmp").unwrap();
    }
    assert!(!drop_path.exists());

    let keep_path = app.join("keep.wav");
    {
        let mut guard = TempGuard::file(keep_path.clone());
        fs::write(guard.path(), b"ok").unwrap();
        guard.disarm();
    }
    assert!(keep_path.is_file());
}
