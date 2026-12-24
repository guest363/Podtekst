use super::*;

/// Тело экспорта больше лимита не должно сохраняться усечённым с `ok: true`.
#[test]
fn oversized_export_body_is_rejected() {
    let srv = TestServer::start("export", "");
    let oversized = vec![b'x'; 16 * 1024 * 1024 + 1];
    let (st, v) = srv.json(
        "POST",
        "/api/export/save_dialog?name=big.docx",
        &[("Content-Type", "application/octet-stream")],
        &oversized,
    );
    assert_eq!(
        (st, v["ok"].as_bool()),
        (413, Some(false)),
        "усечённый экспорт недопустим: {v}"
    );
}
