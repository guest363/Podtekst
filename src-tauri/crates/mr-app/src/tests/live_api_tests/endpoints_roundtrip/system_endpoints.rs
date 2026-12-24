use super::*;

pub(super) fn system_endpoints(srv: &TestServer) {
    assert_eq!(
        srv.get("/api/system")
            .1
            .pointer("/system/version")
            .and_then(Value::as_str),
        Some(env!("CARGO_PKG_VERSION"))
    );
    let (st, v) = srv.post(
        "/api/system/check",
        json!({"probe_audio": false, "include_optional": false}),
    );
    assert_eq!(
        (st, v["ok"].as_bool(), v["checks"].as_array().map(Vec::len)),
        (200, Some(true), Some(10))
    );
    assert!(srv.get("/api/journal").1["sessions"].is_array());
    assert!(srv.get("/api/crashes").1["items"].is_array());
    assert_eq!(
        srv.get("/api/update/state").1["current"],
        env!("CARGO_PKG_VERSION")
    );

    // Защита от CSRF и DNS rebinding: чужой Origin или Host отбиваются 403.
    assert_eq!(
        srv.raw(
            "GET",
            "/api/status",
            &[("Origin", "https://evil.example")],
            &[]
        )
        .0,
        403
    );
    assert_eq!(
        srv.raw("GET", "/api/status", &[("Host", "evil.example:8765")], &[])
            .0,
        403
    );
    let origin = format!("http://127.0.0.1:{}", srv.port);
    assert_eq!(
        srv.raw("GET", "/api/status", &[("Origin", &origin)], &[]).0,
        200
    );
}
