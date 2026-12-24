use serde_json::json;

use super::super::lists::{ensure_person_in_pack, resolve_target_pack};
use super::super::transcript_names::{clear_matched_in_transcript, rename_speaker_in_files};
use super::store::{delete_voiceprint_files, voiceprint_files};
use super::{store_voiceprint, PrototypeSample};
use crate::config::resolve_in_save_dir;
#[cfg(feature = "onnx")]
use crate::config::save_dir;
use crate::http::json_response;
use crate::voiceprints::{l2_normalize, EMBEDDING_DIM};

pub(crate) fn handle_voiceprint_save(request: tiny_http::Request, body: serde_json::Value) {
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let pack_id = body
        .get("pack_id")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string());
    // Без onnx эмбеддинг из аудио не извлекается, поэтому mut не нужен.
    #[cfg_attr(not(feature = "onnx"), allow(unused_mut))]
    let mut emb: Vec<f64> = body
        .get("embedding")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_f64()).collect())
        .unwrap_or_default();
    let audio_file = body
        .get("audio_file")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let old_name = body
        .get("old_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    // Границы образца для сниппета «как звучит»: берутся из карточки спикера.
    let sample_start = body.get("sample_start").and_then(|v| v.as_f64());
    let sample_end = body.get("sample_end").and_then(|v| v.as_f64());
    let sample_channel = body
        .get("sample_channel")
        .and_then(|v| v.as_u64())
        .map(|v| v as usize);

    if !audio_file.is_empty()
        && resolve_in_save_dir(&audio_file)
            .is_some_and(|audio_path| crate::http::transcribing_path(&audio_path.to_string_lossy()))
    {
        json_response(
            request,
            json!({"ok": false, "error": "Дождитесь окончания расшифровки"}),
            409,
        );
        return;
    }

    #[allow(unused_mut)]
    let mut extracted_quality: Option<f64> = None;
    #[allow(unused_mut)]
    let mut extracted_f0: Option<f64> = None;
    #[cfg(feature = "onnx")]
    if !audio_file.is_empty() {
        let need_embedding = emb.is_empty();
        if need_embedding && crate::transcribe::is_transcribe_running() {
            json_response(
                request,
                json!({"ok": false, "error": "Дождитесь окончания расшифровки"}),
                409,
            );
            return;
        }
        if let (Some(start), Some(end)) = (sample_start, sample_end) {
            if let Some(full_p) = resolve_in_save_dir(&audio_file)
                .filter(|_| need_embedding || !crate::transcribe::is_transcribe_running())
            {
                let channel_i32 = sample_channel.map(|c| c as i32);
                match crate::transcribe::extract_utterance_embedding(
                    &full_p,
                    start,
                    end,
                    channel_i32,
                ) {
                    Ok(extracted) => {
                        let (quality, f0) = apply_extracted_voiceprint(
                            &mut emb,
                            need_embedding,
                            extracted.embedding,
                            extracted.quality,
                            extracted.f0_median_hz,
                        );
                        extracted_quality = quality;
                        extracted_f0 = f0;
                    }
                    Err(error) if need_embedding => {
                        json_response(request, json!({"ok": false, "error": error}), 422);
                        return;
                    }
                    Err(_) => {}
                }
            }
        }
    }
    if name.is_empty() {
        json_response(
            request,
            json!({"ok": false, "error": "Укажите имя участника"}),
            400,
        );
        return;
    }
    if !emb.is_empty() && emb.len() != EMBEDDING_DIM {
        json_response(
            request,
            json!({"ok": false, "error": "Неверная размерность голосового отпечатка"}),
            400,
        );
        return;
    }
    let chosen_pack = resolve_target_pack(&name, pack_id.as_deref());
    if !emb.is_empty() {
        let norm = l2_normalize(&emb);
        if norm.iter().all(|x| x.abs() < 1e-12) {
            json_response(
                request,
                json!({"ok": false, "error": "Пустой голосовой отпечаток"}),
                400,
            );
            return;
        }
        if let Err(error) = store_voiceprint(
            &name,
            Some(&chosen_pack),
            norm,
            PrototypeSample {
                audio_file: &audio_file,
                start: sample_start,
                end: sample_end,
                channel: sample_channel,
                quality: extracted_quality,
                f0_median_hz: extracted_f0,
            },
        ) {
            json_response(request, json!({"ok": false, "error": error}), 422);
            return;
        }
    }

    ensure_person_in_pack(&name, Some("Участник"), &chosen_pack);
    let mut state = None;
    if !audio_file.is_empty() {
        // Правим расшифровки только внутри папки записей (запись в произвольную
        // директорию через чужое имя файла недопустима). Относительное имя
        // сначала разрешаем от `save_dir`, иначе файл не найдётся.
        if let Some(audio_path) = resolve_in_save_dir(&audio_file) {
            state = rename_speaker_in_files(
                &audio_path,
                &name,
                if old_name.is_empty() {
                    None
                } else {
                    Some(old_name.as_str())
                },
            );
        }
    }
    // UI обновляет текст из этого ответа, без повторного GET: иначе на медленной
    // цепочке (loadPeople → reload) расшифровка оставалась старой.
    let mut payload =
        json!({"ok": true, "voiceprint_saved": !emb.is_empty(), "pack_id": chosen_pack});
    if let (Some(dst), Some(src)) = (
        payload.as_object_mut(),
        state.and_then(|v| v.as_object().cloned()),
    ) {
        for (key, value) in src {
            dst.insert(key, value);
        }
    }
    json_response(request, payload, 200);
}

#[cfg(feature = "onnx")]
fn apply_extracted_voiceprint(
    emb: &mut Vec<f64>,
    need_embedding: bool,
    extracted_embedding: Vec<f64>,
    quality: f64,
    f0_median_hz: Option<f64>,
) -> (Option<f64>, Option<f64>) {
    if need_embedding {
        *emb = extracted_embedding;
    }
    (Some(quality), f0_median_hz)
}

#[cfg(not(feature = "onnx"))]
pub(crate) fn handle_voiceprint_learn_sample(
    request: tiny_http::Request,
    _body: serde_json::Value,
) {
    json_response(
        request,
        json!({"ok": false, "error": "Обучение голоса недоступно: сборка без onnx"}),
        501,
    );
}

#[cfg(feature = "onnx")]
pub(crate) fn handle_voiceprint_learn_sample(request: tiny_http::Request, body: serde_json::Value) {
    let file = body
        .get("file")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let index = body
        .get("index")
        .and_then(|v| v.as_u64())
        .and_then(|v| usize::try_from(v).ok());
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if file.is_empty() || name.is_empty() || index.is_none() {
        json_response(
            request,
            json!({"ok": false, "error": "Нужны file, index и name"}),
            400,
        );
        return;
    }
    if name.chars().count() > 200 {
        json_response(
            request,
            json!({"ok": false, "error": "Имя слишком длинное"}),
            400,
        );
        return;
    }
    if crate::transcribe::is_transcribe_running() {
        json_response(
            request,
            json!({"ok": false, "error": "Дождитесь окончания расшифровки"}),
            409,
        );
        return;
    }
    let Some(audio) = resolve_in_save_dir(&file) else {
        json_response(
            request,
            json!({"ok": false, "error": "Файл вне папки записей"}),
            404,
        );
        return;
    };
    let stem = audio
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let json_p = audio
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(save_dir)
        .join(format!("{stem}.transcript.json"));
    let data: serde_json::Value = match std::fs::read_to_string(&json_p) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(value) => value,
            Err(error) => {
                log::warn!(
                    target: "json",
                    path = crate::logging::file_token(&json_p),
                    error = error.to_string();
                    "ev=json.load"
                );
                json_response(
                    request,
                    json!({"ok": false, "error": "Расшифровка не найдена"}),
                    404,
                );
                return;
            }
        },
        Err(error) => {
            log::warn!(
                target: "json",
                path = crate::logging::file_token(&json_p),
                error = error.to_string();
                "ev=json.load"
            );
            json_response(
                request,
                json!({"ok": false, "error": "Расшифровка не найдена"}),
                404,
            );
            return;
        }
    };
    let u = data
        .get("utterances")
        .and_then(|v| v.as_array())
        .and_then(|a| a.get(index.unwrap_or(usize::MAX)));
    let (start, end, channel) = match u {
        Some(u) => (
            u.get("start").and_then(|v| v.as_f64()).unwrap_or(0.0),
            u.get("end")
                .and_then(|v| v.as_f64())
                .unwrap_or_else(|| u.get("start").and_then(|v| v.as_f64()).unwrap_or(0.0)),
            u.get("channel").and_then(|v| v.as_i64()).map(|c| c as i32),
        ),
        None => {
            json_response(
                request,
                json!({"ok": false, "error": "Реплика не найдена"}),
                404,
            );
            return;
        }
    };
    let extracted =
        match crate::transcribe::extract_utterance_embedding(&audio, start, end, channel) {
            Ok(res) => res,
            Err(e) => {
                json_response(request, json!({"ok": false, "error": e}), 422);
                return;
            }
        };
    let emb = extracted.embedding;
    if emb.len() != EMBEDDING_DIM {
        json_response(
            request,
            json!({"ok": false, "error": "Неверная размерность голосового отпечатка"}),
            500,
        );
        return;
    }
    let norm = l2_normalize(&emb);
    if norm.iter().all(|x| x.abs() < 1e-12) {
        json_response(
            request,
            json!({"ok": false, "error": "Пустой голосовой отпечаток"}),
            400,
        );
        return;
    }
    let pack_id = body
        .get("pack_id")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string());
    let chosen_pack = resolve_target_pack(&name, pack_id.as_deref());
    let audio_lossy = audio.to_string_lossy();
    if let Err(error) = store_voiceprint(
        &name,
        Some(&chosen_pack),
        norm,
        PrototypeSample {
            audio_file: &audio_lossy,
            start: Some(start),
            end: Some(end),
            channel: channel.map(|c| c.max(0) as usize),
            quality: Some(extracted.quality),
            f0_median_hz: extracted.f0_median_hz,
        },
    ) {
        json_response(request, json!({"ok": false, "error": error}), 422);
        return;
    }
    ensure_person_in_pack(&name, Some("Участник"), &chosen_pack);
    json_response(
        request,
        json!({"ok": true, "voiceprint_saved": !emb.is_empty(), "pack_id": chosen_pack}),
        200,
    );
}

pub(crate) fn handle_voiceprint_delete(request: tiny_http::Request, body: serde_json::Value) {
    let name = body
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let audio_file = body.get("audio_file").and_then(|v| v.as_str());
    if name.is_empty() {
        json_response(
            request,
            json!({"ok": false, "error": "Укажите имя участника"}),
            400,
        );
        return;
    }
    let found = delete_voiceprint_internal(name, audio_file);
    json_response(request, json!({"ok": found}), 200);
}

pub(crate) fn delete_voiceprint_internal(name: &str, audio_file: Option<&str>) -> bool {
    let found = delete_voiceprint_files(name, voiceprint_files());
    if found {
        if let Some(af) = audio_file.filter(|s| !s.is_empty()) {
            if let Some(audio) = resolve_in_save_dir(af) {
                clear_matched_in_transcript(&audio, name.trim());
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "onnx")]
    #[test]
    fn extracted_metadata_is_kept_with_supplied_embedding() {
        let mut emb = vec![0.25, 0.75];
        let (quality, f0) =
            apply_extracted_voiceprint(&mut emb, false, vec![9.0, 9.0], 0.8, Some(123.4));
        assert_eq!(emb, vec![0.25, 0.75]);
        assert_eq!(quality, Some(0.8));
        assert_eq!(f0, Some(123.4));

        let mut empty = Vec::new();
        let (quality, f0) = apply_extracted_voiceprint(&mut empty, true, vec![9.0, 9.0], 0.7, None);
        assert_eq!(empty, vec![9.0, 9.0]);
        assert_eq!(quality, Some(0.7));
        assert_eq!(f0, None);
    }

    #[test]
    fn delete_voiceprint_resolves_relative_audio_file() {
        let (env, save) = crate::TempDataDir::new("vp-del-rel").with_save_dir("rec");
        let vp_path = env.path().join("voiceprints.json");
        let profile = json!({"name": "Speaker A", "embedding": vec![0.5; EMBEDDING_DIM]});
        std::fs::write(
            &vp_path,
            serde_json::to_vec(&super::super::store::vp_v3(vec![profile])).unwrap(),
        )
        .unwrap();
        let tr_path = save.join("take.transcript.json");
        std::fs::write(
            &tr_path,
            serde_json::to_vec(&json!({
                "meta": {
                    "speakers_info": [{
                        "name": "Speaker A",
                        "matched": true,
                        "matched_name": "Speaker A"
                    }]
                },
                "utterances": []
            }))
            .unwrap(),
        )
        .unwrap();

        assert!(delete_voiceprint_internal("Speaker A", Some("take.wav")));
        let updated: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&tr_path).unwrap()).unwrap();
        let spk = &updated["meta"]["speakers_info"][0];
        assert_eq!(spk["matched"], json!(false));
        assert!(spk["matched_name"].is_null());
    }

    #[cfg(feature = "onnx")]
    #[test]
    fn transcribing_path_blocks_voiceprint_save_and_transcript_name_updates() {
        let (_env, save) = crate::TempDataDir::new("vp-transcribing").with_save_dir("rec");
        let audio = save.join("busy.wav");
        std::fs::write(&audio, b"wav").unwrap();
        let tr_path = save.join("busy.transcript.json");
        let original = json!({
            "meta": {
                "speakers": ["Speaker A"],
                "speakers_info": [{
                    "name": "Speaker A",
                    "matched": true,
                    "matched_name": "Speaker A"
                }]
            },
            "utterances": [{"speaker": "Speaker A", "start": 0.0, "end": 1.0, "text": "test"}]
        });
        std::fs::write(&tr_path, serde_json::to_vec(&original).unwrap()).unwrap();

        crate::transcribe::events::set_transcribing_for_test(true, &audio.to_string_lossy());
        clear_matched_in_transcript(&audio, "Speaker A");
        assert!(rename_speaker_in_files(&audio, "Speaker B", Some("Speaker A")).is_none());

        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let port = server.server_addr().to_ip().unwrap().port();
        let body = serde_json::to_vec(&json!({
            "name": "Speaker B",
            "old_name": "Speaker A",
            "audio_file": "busy.wav",
            "embedding": vec![0.5; EMBEDDING_DIM],
        }))
        .unwrap();
        let client = std::thread::spawn(move || {
            use std::io::{Read, Write};
            let mut s = std::net::TcpStream::connect(format!("127.0.0.1:{port}")).unwrap();
            let head = format!(
                "POST /api/voiceprints/save HTTP/1.0\r\nHost: 127.0.0.1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            s.write_all(head.as_bytes()).unwrap();
            s.write_all(&body).unwrap();
            let mut raw = Vec::new();
            s.read_to_end(&mut raw).unwrap();
            String::from_utf8_lossy(&raw).into_owned()
        });
        let mut req = server.recv().unwrap();
        let parsed = crate::http::read_body_to_json(&mut req);
        handle_voiceprint_save(req, parsed);
        let resp = client.join().unwrap();
        crate::transcribe::events::set_transcribing_for_test(false, "");

        assert!(resp.starts_with("HTTP/1.0 409") || resp.starts_with("HTTP/1.1 409"));
        let after: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&tr_path).unwrap()).unwrap();
        assert_eq!(after, original);
    }
}
