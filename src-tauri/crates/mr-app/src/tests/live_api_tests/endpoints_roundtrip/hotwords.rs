use super::*;

pub(super) fn hotwords(srv: &TestServer) {
    let (st, v) = srv.get("/api/hotwords");
    assert_eq!(
        (
            st,
            v["limit"].as_u64(),
            v["presets"].as_array().map(Vec::len)
        ),
        (200, Some(500), Some(4))
    );
    assert_eq!(v["active_presets"].as_array().map(Vec::len), Some(0));
    let (st, v) = srv.post(
        "/api/hotwords",
        json!({"hotwords": ["докер => Docker"], "active_presets": ["it", "unknown"]}),
    );
    assert_eq!((st, v["ok"].as_bool()), (200, Some(true)));
    assert_eq!(
        (&v["active_presets"], &v["hotwords"]),
        (&json!(["it"]), &json!(["докер => Docker"]))
    );
}
