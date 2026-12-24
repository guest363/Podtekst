use super::*;

#[test]
fn people_get_syncs_and_deduplicates_external_under_lock() {
    let srv = TestServer::start("people-sync", "");
    std::fs::create_dir_all(srv.env.path().join("packs/default")).unwrap();
    let emb: Vec<f64> = (0..mr_ml::EMBEDDING_DIM).map(|_| 0.1).collect();
    std::fs::write(
        srv.env.path().join("packs/default/voiceprints.json"),
        serde_json::to_vec(&json!({
            "version": 3,
            "embedding_space": crate::voiceprints::EMBEDDING_SPACE,
            "profiles": [
                {"name": "Спикер 1", "embedding": emb},
                {"name": "Спикер 2", "embedding": emb}
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        srv.env.path().join("external_people.json"),
        serde_json::to_vec(
            &json!([{"name": "  спикер 1  ", "role": "Гость", "is_external": true}]),
        )
        .unwrap(),
    )
    .unwrap();

    let port = srv.port;
    let workers: Vec<_> = (0..4)
        .map(|_| {
            std::thread::spawn(move || {
                let mut s = TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
                s.write_all(
                    b"GET /api/people HTTP/1.0\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
                )
                .unwrap();
                let mut raw = Vec::new();
                s.read_to_end(&mut raw).unwrap();
                let text = String::from_utf8_lossy(&raw);
                let bstart = text.find("\r\n\r\n").unwrap() + 4;
                serde_json::from_slice::<Value>(&raw[bstart..]).unwrap()
            })
        })
        .collect();
    for w in workers {
        assert_eq!(w.join().unwrap()["people"].as_array().unwrap().len(), 2);
    }
    let saved: Vec<Value> = serde_json::from_str(
        &std::fs::read_to_string(srv.env.path().join("external_people.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(saved.len(), 2, "{saved:?}");
}
