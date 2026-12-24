use super::*;

pub(super) fn static_ui(srv: &TestServer) {
    // Статика нового UI: Svelte-бандл с тем же контрактом (маркеры в бандле).
    let (st, _, body) = srv.raw("GET", "/", &[], &[]);
    assert_eq!(st, 200);
    assert!(
        String::from_utf8_lossy(&body).contains(r#"id="app""#),
        "index.html не Svelte-шелл"
    );
    let (st, _, css) = srv.raw("GET", "/css/app.css", &[], &[]);
    assert_eq!(st, 200);
    assert!(String::from_utf8_lossy(&css).contains("--bg-canvas"));
    let (st, _, js_bytes) = srv.raw("GET", "/js/app.js", &[], &[]);
    assert_eq!(st, 200);
    let js = String::from_utf8_lossy(&js_bytes);
    // Ищем классы, которые реально попадают в собранный бандл: у picker это `summary-picker`.
    for marker in [
        "transcript-grid",
        "summary-block",
        "summary-picker",
        "summary-result",
        "packsListSettings",
    ] {
        assert!(js.contains(marker), "нет маркера {marker}");
    }
}
