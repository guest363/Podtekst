use super::*;

pub(super) fn recordings_delete(srv: &TestServer, rec: &Path) {
    // Удаление внешнего файла: из списка уходит, на диске остаётся; собственный удаляется.
    let external = rec.join("важное-внешнее.wav");
    std::fs::write(&external, b"external file").unwrap();
    let ext_item = srv.get("/api/recordings").1["recordings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "важное-внешнее.wav")
        .expect("внешний файл должен быть в списке")
        .clone();
    assert_eq!(ext_item["owned"], false);
    let (st, v) = srv.post("/api/recordings/delete", json!({"path": external}));
    assert_eq!((st, v["kept"].as_bool()), (200, Some(true)));
    assert!(external.exists(), "внешний файл нельзя удалять");
    assert!(!srv.get("/api/recordings").1["recordings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["name"] == "важное-внешнее.wav"));

    let owned = rec.join("own.wav");
    std::fs::write(&owned, b"own file").unwrap();
    crate::media_registry::mark_owned(&owned);
    let (st, v) = srv.post("/api/recordings/delete", json!({"path": owned}));
    assert_eq!((st, v.get("kept").and_then(Value::as_bool)), (200, None));
    assert!(!owned.exists(), "свою запись удаляем");
}
