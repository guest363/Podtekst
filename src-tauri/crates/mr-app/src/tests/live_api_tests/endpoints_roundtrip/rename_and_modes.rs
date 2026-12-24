use super::*;

pub(super) fn rename_and_modes(srv: &TestServer, rec: &Path, item: &Value, saved_name: &str) {
    let (st, v) = srv.post(
        "/api/recordings/rename",
        json!({"path": item["path"], "name": "Совещание с командой"}),
    );
    assert_eq!((st, v["ok"].as_bool()), (200, Some(true)));
    assert!(rec.join("Совещание с командой.wav").exists() && !rec.join(saved_name).exists());

    assert_eq!(srv.post("/api/record/mode", json!({"mode": "mix"})).0, 200);
    let (_, v) = srv.get("/api/record/mode");
    assert_eq!(
        (v["mode"].as_str(), v["explicit"].as_bool()),
        (Some("mix"), Some(true))
    );

    let (st, v) = srv.get("/api/record/auto_detect");
    assert_eq!(
        (st, v["ok"].as_bool(), v["mode"].as_str()),
        (200, Some(true), Some("off"))
    );
    assert!(v["supported"].is_boolean() && v["capability"].is_string());
    assert_eq!(
        srv.post("/api/record/auto_detect", json!({"mode": "invalid"}))
            .0,
        400
    );
    let (st, v) = srv.post("/api/record/auto_detect", json!({"mode": "notify"}));
    assert_eq!(
        (st, v["ok"].as_bool(), v["mode"].as_str()),
        (200, Some(true), Some("notify"))
    );
    assert_eq!(
        srv.post("/api/record/auto_detect/dismiss", json!({})).0,
        200
    );
    let (_, v) = srv.get("/api/status");
    assert_eq!(v["auto_detect"]["mode"], "notify");
    assert_eq!(v["auto_detect"]["auto_recording"], false);
    assert!(v["auto_detect"]["prompt"].is_null());
    assert_eq!(
        srv.post("/api/record/auto_detect", json!({"mode": "off"}))
            .0,
        200
    );

    assert_eq!(srv.get("/api/transcribe/auto").1["enabled"], true);
    assert_eq!(
        srv.post("/api/transcribe/auto", json!({"enabled": false}))
            .0,
        200
    );
    assert_eq!(srv.get("/api/transcribe/auto").1["enabled"], false);

    let (_, v) = srv.get("/api/status");
    assert_eq!(v["transcribing"], false);
    assert_eq!(v["version"], env!("CARGO_PKG_VERSION"));
    assert!(v["arch"].is_string() && v["self_update"].is_boolean());
    assert_eq!(
        (
            v["features"]["summary"].as_bool(),
            v["summarizing"].as_bool()
        ),
        (Some(true), Some(false))
    );
    assert!(v["summary_supported"].is_boolean());
}
