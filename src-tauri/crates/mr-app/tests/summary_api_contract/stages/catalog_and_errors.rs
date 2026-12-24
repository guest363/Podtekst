use super::*;

pub(crate) fn catalog_and_errors(c: &Contract, file: &str, rev: &str) {
    let (st, v) = c.get("/api/summary/presets");
    assert_eq!((st, v["catalog_version"].as_u64()), (200, Some(2)));
    let presets = v["presets"].as_array().unwrap();
    assert_eq!(
        (
            presets.len(),
            presets[6]["id"].as_str(),
            presets[7]["id"].as_str(),
            presets[7]["kind"].as_str()
        ),
        (10, Some("universal"), Some("spin"), Some("methodology"))
    );

    let (st, v) = c.summary(file);
    assert_eq!((st, v["state"].as_str()), (200, Some("missing")));
    assert_eq!(rev.len(), 64);
    assert!(v["classification"].is_object());
    assert_eq!(
        (
            v["settings"]["auto_suggest"].as_bool(),
            v["settings"]["gpu"].as_str(),
            v["capabilities"]["classifier"].as_str()
        ),
        (Some(true), Some("auto"), Some("heuristic"))
    );
    assert!(matches!(
        v["model"]["context_tokens"].as_u64(),
        Some(16_384 | 32_768)
    ));
    assert_eq!(
        v["limits"]["min_free_ram_mb"],
        v["model"]["required_free_mb"]
    );
    assert!(v["limits"]["min_free_ram_mb"].as_u64().unwrap() >= 6_656);

    let (st, v) = c.get("/api/summary/gpu");
    assert_eq!((st, v["installing"].as_bool()), (200, Some(false)));
    assert!(v["supported"].is_boolean());

    let (st, v) = c.post(
        "/api/summary/classify",
        json!({"file": file, "force": true}),
    );
    assert_eq!(
        (st, v["source_rev"].as_str(), v["cache_hit"].as_bool()),
        (200, Some(rev), Some(false))
    );
    assert!(v["classification"]["spec_version"].is_string());

    for (body, exp_st, exp_code) in [
        (
            json!({"file": file, "preset_id": "meeting", "detail": "normal", "source_rev": "0".repeat(64)}),
            409,
            "stale_source",
        ),
        (
            json!({"file": file, "preset_id": "meeting", "detail": "normal"}),
            400,
            "source_rev_required",
        ),
        (
            json!({"file": file, "preset_id": "nope", "detail": "normal", "source_rev": rev}),
            400,
            "invalid_preset",
        ),
        (
            json!({"file": file, "preset_id": "meeting", "detail": "huge", "source_rev": rev}),
            400,
            "invalid_detail",
        ),
    ] {
        let (st, v) = c.post("/api/summary/generate", body);
        assert_eq!((st, v["code"].as_str()), (exp_st, Some(exp_code)));
    }
}
