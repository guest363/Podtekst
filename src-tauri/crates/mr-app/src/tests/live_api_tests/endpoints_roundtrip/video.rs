use super::*;

pub(super) fn video(srv: &TestServer, rec: &Path) {
    // Видео принимают в расшифровку (декодер: symphonia → ffmpeg-извлечение).
    if std::process::Command::new("ffmpeg")
        .arg("-version")
        .output()
        .is_ok()
    {
        let clip = srv.env.path().join("clip_src.mkv");
        let gen_ok = std::process::Command::new("ffmpeg")
            .args([
                "-nostdin",
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:duration=1",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=64x64:d=1:r=5",
                "-c:v",
                "mpeg4",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(&clip)
            .status()
            .is_ok_and(|s| s.success());
        if gen_ok {
            let bytes = std::fs::read(&clip).unwrap();
            let (st, v) = srv.json(
                "POST",
                "/api/upload",
                &[
                    (
                        "X-Filename",
                        "%D0%BA%D0%BB%D0%B8%D0%BF%20%D1%82%D0%B5%D1%81%D1%82.mkv",
                    ),
                    ("Content-Type", "video/x-matroska"),
                ],
                &bytes,
            );
            assert_eq!((st, v["ok"].as_bool()), (200, Some(true)));
            assert!(rec.join("клип тест.mkv").exists());

            let mute_mp4 = rec.join("mute_video.mp4");
            if std::process::Command::new("ffmpeg")
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc=duration=1:size=64x64:rate=10",
                    "-c:v",
                    "libx264",
                    "-pix_fmt",
                    "yuv420p",
                ])
                .arg(&mute_mp4)
                .status()
                .is_ok_and(|s| s.success())
            {
                let (st, v) = srv.post("/api/transcribe/start", json!({"file": mute_mp4}));
                #[cfg(feature = "onnx")]
                assert_eq!(
                    (st, v["ok"].as_bool(), v["error"].as_str()),
                    (400, Some(false), Some("Файл не содержит аудиодорожки"))
                );
                #[cfg(not(feature = "onnx"))]
                {
                    let _ = &v;
                    assert_eq!(st, 501);
                }
            }

            let test_audio = rec.join("lecture_rec.wav");
            mr_audio::write_stereo_wav(&test_audio, &vec![0.1; 16000], &vec![0.1; 16000], 16000)
                .unwrap();
            let test_video_raw = rec.join("temp_src.webm");
            if std::process::Command::new("ffmpeg")
                .args([
                    "-nostdin",
                    "-v",
                    "error",
                    "-y",
                    "-f",
                    "lavfi",
                    "-i",
                    "testsrc=duration=1:size=64x64:rate=10",
                    "-c:v",
                    "vp9",
                    "-f",
                    "webm",
                ])
                .arg(&test_video_raw)
                .status()
                .is_ok_and(|s| s.success())
            {
                let v_bytes = std::fs::read(&test_video_raw).unwrap();
                let _ = std::fs::remove_file(&test_video_raw);
                let (st, v) = srv.json(
                    "POST",
                    "/api/recording/attach_video",
                    &[
                        ("X-Audio-Path", &test_audio.to_string_lossy()),
                        ("Content-Type", "video/webm"),
                    ],
                    &v_bytes,
                );
                assert_eq!(
                    (st, v["ok"].as_bool(), v["is_video"].as_bool()),
                    (200, Some(true), Some(true))
                );
                assert!(
                    Path::new(v["path"].as_str().unwrap()).exists(),
                    "видео файл не создан"
                );
            }
        }
    }
}
