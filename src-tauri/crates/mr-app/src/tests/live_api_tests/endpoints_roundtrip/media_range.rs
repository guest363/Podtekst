use super::*;

pub(super) fn media_range(srv: &TestServer, fname_enc: &str, wav_bytes: &[u8]) {
    // Раздача медиа + HEAD + Range (нужно для сниппетов `#t=` и WebKitGTK/GStreamer).
    let audio_target = format!("/audio/{fname_enc}");
    let (st, hs, body) = srv.raw("GET", &audio_target, &[], &[]);
    assert_eq!(st, 200);
    assert!(hs
        .iter()
        .any(|(k, v)| k == "content-type" && v.starts_with("audio/")));
    assert_eq!(body.len(), wav_bytes.len());
    assert!(hs
        .iter()
        .any(|(k, v)| k == "content-length" && v == &wav_bytes.len().to_string()));
    assert!(!hs
        .iter()
        .any(|(k, v)| k == "transfer-encoding" && v.contains("chunked")));

    let (st, hs, head_body) = srv.raw("HEAD", &audio_target, &[], &[]);
    assert_eq!(st, 200);
    assert!(head_body.is_empty());
    assert!(hs.iter().any(|(k, v)| k == "accept-ranges" && v == "bytes"));
    assert!(hs
        .iter()
        .any(|(k, v)| k == "content-length" && v == &wav_bytes.len().to_string()));

    let (st, hs, part) = srv.raw("GET", &audio_target, &[("Range", "bytes=0-9")], &[]);
    assert_eq!((st, part.len()), (206, 10));
    assert!(hs
        .iter()
        .any(|(k, v)| k == "content-range" && v.starts_with("bytes 0-9/")));

    let (st, hs, tail) = srv.raw("GET", &audio_target, &[("Range", "bytes=-10")], &[]);
    assert_eq!((st, tail.len()), (206, 10));
    assert!(hs.iter().any(|(k, v)| {
        k == "content-range"
            && v == &format!(
                "bytes {}-{}/{}",
                wav_bytes.len() - 10,
                wav_bytes.len() - 1,
                wav_bytes.len()
            )
    }));

    let (st, hs, _) = srv.raw("GET", &audio_target, &[("Range", "bytes=999999-")], &[]);
    assert_eq!(st, 416);
    assert!(hs
        .iter()
        .any(|(k, v)| k == "content-range" && v == &format!("bytes */{}", wav_bytes.len())));
    assert_eq!(srv.raw("GET", "/audio/nope.mp3", &[], &[]).0, 404);

    // Фрагмент спикера из stereo WAV обязан быть моно без эха второго канала.
    let (st, hs, wav) = srv.raw(
        "GET",
        &format!("/api/media/snippet?file={fname_enc}&start=0&end=1&channel=0"),
        &[],
        &[],
    );
    assert_eq!(st, 200);
    assert!(hs
        .iter()
        .any(|(k, v)| k == "content-type" && v == "audio/wav"));
    assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), 1);
}
