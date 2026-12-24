use super::*;

pub(super) fn recordings_list(srv: &TestServer, saved_name: &str) -> Value {
    let (st, v) = srv.get("/api/recordings");
    assert_eq!(st, 200);
    let item = v["recordings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == saved_name)
        .expect("записи нет в списке")
        .clone();
    assert_eq!(item["date"].as_str().map(str::len), Some(19));
    assert_eq!(item["has_transcript"], false);
    assert_eq!(item["has_summary"], false);
    assert!(item["duration_sec"].as_f64().unwrap_or(0.0) > 0.5);
    item
}
