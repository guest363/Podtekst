use super::*;

pub(crate) fn errors_and_routes(c: &Contract) {
    let big = vec![b'{'; 70 * 1024];
    let (st, _, raw) = http(
        c.port,
        "POST",
        "/api/summary/classify",
        &[("Content-Type", "application/json")],
        &big,
    );
    assert_eq!(
        (
            st,
            serde_json::from_slice::<Value>(&raw).unwrap()["code"].as_str()
        ),
        (413, Some("body_too_large"))
    );

    // Удалённые маршруты — 404, а не новые эндпоинты под старыми именами.
    for (method, path) in [
        ("GET", "/api/summary/status"),
        ("GET", "/api/summary_stream"),
        ("POST", "/api/summary/edit"),
    ] {
        assert_eq!(
            http(c.port, method, path, &[], b"{}").0,
            404,
            "{method} {path}"
        );
    }
}
