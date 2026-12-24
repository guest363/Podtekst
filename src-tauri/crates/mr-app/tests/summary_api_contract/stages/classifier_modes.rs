use super::*;

pub(crate) fn classifier_modes(c: &Contract, renamed: &str) {
    // manual_only — операторский откат: рекомендации нет.
    std::env::set_var("SUMMARY_CLASSIFIER_MODE", "manual_only");
    assert!(c.summary(renamed).1["classification"].is_null());
    let (st, v) = c.post("/api/summary/classify", json!({"file": renamed}));
    assert_eq!(
        (st, v["code"].as_str()),
        (409, Some("classifier_manual_only"))
    );
    let (st, v) = c.post("/api/summary/settings", json!({"auto_suggest": true}));
    assert_eq!(
        (st, v["code"].as_str()),
        (409, Some("classifier_manual_only"))
    );
    std::env::remove_var("SUMMARY_CLASSIFIER_MODE");

    assert_eq!(
        c.post("/api/summary/settings", json!({"auto_suggest": false}))
            .0,
        200
    );
    assert!(c.summary(renamed).1["classification"].is_null());
    let (st, v) = c.post("/api/summary/settings", json!({"gpu": "cuda"}));
    assert_eq!((st, v["code"].as_str()), (400, Some("invalid_gpu_mode")));
    assert_eq!(
        c.post("/api/summary/settings", json!({"auto_suggest": true}))
            .0,
        200
    );
}
