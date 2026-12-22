use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::json_response;
use super::people::{consolidate_speakers_info, same_name};
use crate::transcribe::{report, Utterance};

pub(super) fn handle_transcript_edit(request: tiny_http::Request, body: Value) {
    match edit_transcript(&body) {
        Ok(result) => json_response(request, result, 200),
        Err((status, error)) => {
            json_response(request, json!({"ok": false, "error": error}), status)
        }
    }
}

fn edit_transcript(body: &Value) -> Result<Value, (u16, String)> {
    let _write = crate::fsutil::TRANSCRIPT_WRITE
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let (json_path, md_path, txt_path) = transcript_paths(body)?;
    let source = std::fs::read_to_string(&json_path).map_err(|error| {
        log::warn!(
            target: "json",
            path = crate::logging::file_token(&json_path),
            error = error.to_string();
            "ev=json.load"
        );
        (404, "Расшифровка не найдена".to_string())
    })?;
    let mut data: Value = serde_json::from_str(&source).map_err(|error| {
        log::warn!(
            target: "json",
            path = crate::logging::file_token(&json_path),
            error = error.to_string();
            "ev=json.load"
        );
        (400, "Файл .transcript.json повреждён".to_string())
    })?;
    let utts_before = data["utterances"]
        .as_array()
        .map(|items| items.len())
        .unwrap_or(0);
    guard_rev(&data, body)?;
    apply_edit(&mut data, body).map_err(|e| (400, e))?;
    log::info!(
        target: "json",
        file = crate::logging::file_token(&json_path),
        op = if body.get("old_speaker").is_some() { "rename" } else { "edit" },
        index = body.get("index").and_then(|v| v.as_u64()).map(|v| v as i64).unwrap_or(-1),
        speaker_id = crate::logging::speaker_token(
            body.get("speaker").and_then(|v| v.as_str()).unwrap_or("")
        ),
        text_chars = body.get("text").and_then(|v| v.as_str()).map(|t| t.chars().count()).unwrap_or(0),
        utts_before = utts_before,
        utts_after = data["utterances"].as_array().map(|items| items.len()).unwrap_or(0);
        "ev=json.edit"
    );
    if cfg!(debug_assertions) {
        if let Ok(doc) =
            serde_json::from_value::<crate::transcribe::document::TranscriptDoc>(data.clone())
        {
            for violation in crate::transcribe::document::validate(&doc).iter().take(20) {
                log::warn!(
                    target: "json",
                    i = violation.index.map(|value| value as i64).unwrap_or(-1),
                    field = violation.field,
                    value = violation.value.clone(),
                    rule = violation.rule;
                    "ev=json.check"
                );
            }
        }
    }

    let utterances: Vec<Utterance> = serde_json::from_value(data["utterances"].clone())
        .map_err(|e| (400, format!("Некорректные реплики: {e}")))?;
    let markdown = report::build_markdown(&data["meta"], &utterances);
    let text = report::build_text(&utterances);
    let rev = serde_json::from_value::<Vec<mr_summarize::Utterance>>(data["utterances"].clone())
        .ok()
        .map(|items| mr_summarize::artifact::source_rev(&items));
    let json = serde_json::to_string_pretty(&data).map_err(|e| (500, e.to_string()))?;
    // Все три артефакта готовятся на диске до переименования; .transcript.json идёт последним как точка коммита.
    write_staged_files(&[
        (&md_path, markdown.as_bytes()),
        (&txt_path, text.as_bytes()),
        (&json_path, json.as_bytes()),
    ])?;

    Ok(json!({
        "ok": true,
        "utterances": data["utterances"],
        "speakers_info": data["meta"]["speakers_info"],
        "markdown": markdown,
        "rev": rev,
    }))
}

fn write_staged_files(files: &[(&Path, &[u8])]) -> Result<(), (u16, String)> {
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    struct TempFilesGuard(Vec<PathBuf>);
    impl Drop for TempFilesGuard {
        fn drop(&mut self) {
            for tmp in &self.0 {
                if !tmp.as_os_str().is_empty() {
                    let _ = std::fs::remove_file(tmp);
                }
            }
        }
    }

    let mut staged = TempFilesGuard(Vec::with_capacity(files.len()));
    for (path, contents) in files {
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let tmp = parent.join(format!(".{name}.{}.{seq}.tmp", std::process::id()));
        staged.0.push(tmp.clone());
        let res = (|| -> std::io::Result<()> {
            use std::io::Write;
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(contents)?;
            file.sync_all()
        })();
        res.map_err(|e| (500, format!("Не удалось записать {}: {e}", path.display())))?;
    }
    for (idx, (path, _)) in files.iter().enumerate() {
        std::fs::rename(&staged.0[idx], path)
            .map_err(|e| (500, format!("Не удалось записать {}: {e}", path.display())))?;
        staged.0[idx].clear();
    }
    if let Some((last_path, _)) = files.last() {
        if let Some(parent) = last_path.parent().filter(|p| !p.as_os_str().is_empty()) {
            if let Ok(dir) = std::fs::File::open(parent) {
                let _ = dir.sync_all();
            }
        }
    }
    Ok(())
}

/// Правка приходит вместе с `rev`, который видел пользователь: если файл уже
/// изменился, реплика по индексу относится к другой записи и текст уйдёт не туда.
fn guard_rev(data: &Value, body: &Value) -> Result<(), (u16, String)> {
    let Some(expected) = body
        .get("rev")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Ok(());
    };
    let current =
        serde_json::from_value::<Vec<mr_summarize::Utterance>>(data["utterances"].clone())
            .ok()
            .map(|items| mr_summarize::artifact::source_rev(&items));
    if current.as_deref() != Some(expected) {
        log::info!("ev=json.edit.stale_rev");
        return Err((
            409,
            "Расшифровка изменилась. Откройте запись заново.".to_string(),
        ));
    }
    Ok(())
}

fn transcript_paths(body: &Value) -> Result<(PathBuf, PathBuf, PathBuf), (u16, String)> {
    let file = body
        .get("file")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if file.is_empty() {
        return Err((400, "Файл не указан".to_string()));
    }
    let Some(audio) = crate::config::resolve_in_save_dir(file) else {
        return Err((404, "Файл вне папки записей".to_string()));
    };
    // Пока идёт расшифровка этой записи, правка была бы затёрта финальной записью воркера.
    if super::transcribing_path(&audio.to_string_lossy()) {
        return Err((
            409,
            "Идёт расшифровка этой записи. Дождитесь окончания.".to_string(),
        ));
    }
    let stem = audio
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    let parent = audio.parent().unwrap_or_else(|| Path::new("."));
    Ok((
        parent.join(format!("{stem}.transcript.json")),
        parent.join(format!("{stem}.md")),
        parent.join(format!("{stem}.txt")),
    ))
}

fn apply_edit(data: &mut Value, body: &Value) -> Result<(), String> {
    let new_speaker = body
        .get("speaker")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if new_speaker.chars().count() > 200 {
        return Err("Имя спикера слишком длинное".to_string());
    }
    let renaming = body.get("old_speaker").is_some();
    if renaming {
        let old = body["old_speaker"].as_str().unwrap_or("").trim();
        if old.is_empty() || new_speaker.is_empty() {
            return Err("Имя спикера не может быть пустым".to_string());
        }
        let utterances = data["utterances"]
            .as_array_mut()
            .ok_or_else(|| "В расшифровке нет реплик".to_string())?;
        let mut found = false;
        for utterance in utterances {
            if utterance["speaker"].as_str() == Some(old) {
                utterance["speaker"] = json!(new_speaker);
                found = true;
            }
        }
        if !found {
            return Err("Спикер не найден в репликах".to_string());
        }
    } else {
        let index = body
            .get("index")
            .and_then(|v| v.as_u64())
            .and_then(|v| usize::try_from(v).ok())
            .ok_or_else(|| "Некорректный индекс реплики".to_string())?;
        let text = match body.get("text") {
            None => None,
            Some(value) => Some(
                value
                    .as_str()
                    .ok_or_else(|| "Текст реплики должен быть строкой".to_string())?,
            ),
        };
        if text.is_none() && new_speaker.is_empty() {
            return Err("Нет изменений".to_string());
        }
        let utterance = data["utterances"]
            .as_array_mut()
            .and_then(|items| items.get_mut(index))
            .ok_or_else(|| "Реплика не найдена".to_string())?;
        if let Some(text) = text {
            utterance["text"] = json!(text);
            // Уверенность привязана к старому тексту: чистим слова,
            // иначе UI покажет чипы чужой расшифровки.
            utterance["words"] = json!([]);
            utterance["ctc_used"] = json!(false);
        }
        if !new_speaker.is_empty() {
            utterance["speaker"] = json!(new_speaker);
        }
    }

    let utterances_doc = data["utterances"].clone();
    let utterances = utterances_doc
        .as_array()
        .ok_or_else(|| "В расшифровке нет реплик".to_string())?;
    let mut names = Vec::new();
    for utterance in utterances {
        let name = utterance["speaker"].as_str().unwrap_or("Спикер");
        if !names.contains(&name) {
            names.push(name);
        }
    }
    let words = utterances
        .iter()
        .map(|u| u["text"].as_str().unwrap_or("").split_whitespace().count())
        .sum::<usize>();

    let meta = data["meta"]
        .as_object_mut()
        .ok_or_else(|| "В расшифровке нет метаданных".to_string())?;
    meta.insert("speakers".to_string(), json!(names));
    if !meta.get("speakers_info").is_some_and(Value::is_array) {
        meta.insert("speakers_info".to_string(), json!([]));
    }
    let speakers_info = meta["speakers_info"]
        .as_array_mut()
        .expect("массив создан выше");
    if renaming {
        let old = body["old_speaker"].as_str().unwrap_or("").trim();
        let unmatch = body
            .get("unmatch")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        for info in speakers_info.iter_mut() {
            if !info.is_object() {
                continue;
            }
            let hit = info["name"].as_str() == Some(old)
                || info["matched_name"].as_str() == Some(old)
                || info["name"].as_str() == Some(new_speaker);
            if info["name"].as_str() == Some(old) {
                info["name"] = json!(new_speaker);
            }
            if info["matched_name"].as_str() == Some(old) {
                info["matched_name"] = json!(new_speaker);
            }
            if unmatch && hit {
                info["matched"] = json!(false);
                info["matched_name"] = serde_json::Value::Null;
                info["matched_pack_id"] = serde_json::Value::Null;
                info["matched_pack_name"] = serde_json::Value::Null;
            }
        }
    }
    let new_name = new_speaker.trim();
    if !new_name.is_empty() {
        // Карточка могла быть записана под прежним анонимным именем, но уже
        // опознана по профилю: сверяем и `matched_name`, иначе плодим дубль.
        let known = speakers_info.iter().position(|info| {
            info.is_object()
                && ["name", "matched_name"].iter().any(|key| {
                    info[*key]
                        .as_str()
                        .is_some_and(|name| same_name(name, new_name))
                })
        });
        if let Some(position) = known {
            if speakers_info[position]["name"].as_str() != Some(new_name) {
                speakers_info[position]["name"] = json!(new_name);
            }
        } else {
            let mut channels = utterances
                .iter()
                .filter(|u| {
                    u["speaker"]
                        .as_str()
                        .is_some_and(|s| same_name(s, new_name))
                })
                .filter_map(|u| u["channel"].as_i64());
            let first = channels.next();
            let channel = if channels.all(|c| Some(c) == first) {
                first
            } else {
                None
            };
            speakers_info.push(json!({
                "id": format!("edited_{new_name}"),
                "name": new_name,
                "channel": channel,
                "matched": false,
                "similarity": 0.0,
                "candidates": [],
                "utterances_count": 0,
                "total_speech_sec": 0.0,
            }));
        }
    }
    consolidate_speakers_info(speakers_info, utterances);
    // Null/отсутствие — как у meta: IndexMut у Value авто-создаёт объект только
    // для Null, а число/строка в stats у чужого файла роняли поток запроса.
    if data.get("stats").is_none_or(Value::is_null) {
        data["stats"] = json!({});
    }
    let stats = data["stats"]
        .as_object_mut()
        .ok_or_else(|| "Некорректная статистика в расшифровке".to_string())?;
    stats.insert("segments".to_string(), json!(utterances.len()));
    stats.insert("words".to_string(), json!(words));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_text_speaker_and_global_name() {
        let mut data = json!({
            "meta": {"speakers": ["Спикер 1", "Спикер 2"], "speakers_info": [
                {"name": "Спикер 1"}, {"name": "Спикер 2"}
            ]},
            "stats": {},
            "utterances": [
                {"start": 0.0, "end": 2.0, "speaker": "Спикер 1", "text": "Первая"},
                {"start": 2.0, "end": 5.0, "speaker": "Спикер 2", "text": "Вторая"}
            ]
        });
        apply_edit(
            &mut data,
            &json!({"index": 0, "text": "Новый\nтекст", "speaker": "Спикер 2"}),
        )
        .unwrap();
        assert_eq!(data["utterances"][0]["text"], "Новый\nтекст");
        assert_eq!(data["meta"]["speakers"], json!(["Спикер 2"]));
        assert_eq!(data["meta"]["speakers_info"].as_array().unwrap().len(), 1);
        assert_eq!(data["meta"]["speakers_info"][0]["utterances_count"], 2);

        apply_edit(
            &mut data,
            &json!({"old_speaker": "Спикер 2", "speaker": "Ведущий"}),
        )
        .unwrap();
        assert!(data["utterances"]
            .as_array()
            .unwrap()
            .iter()
            .all(|u| u["speaker"] == "Ведущий"));
        assert_eq!(data["stats"]["words"], 3);
        assert_eq!(data["meta"]["speakers_info"][0]["total_speech_sec"], 5.0);

        data["meta"]["speakers_info"][0]["matched"] = json!(true);
        data["meta"]["speakers_info"][0]["matched_name"] = json!("Ведущий");
        apply_edit(
            &mut data,
            &json!({"old_speaker": "Ведущий", "speaker": "Ведущий", "unmatch": true}),
        )
        .unwrap();
        assert_eq!(data["meta"]["speakers_info"][0]["matched"], json!(false));
        assert!(data["meta"]["speakers_info"][0]["matched_name"].is_null());
    }

    #[test]
    fn global_rename_merges_duplicate_cards_without_double_count() {
        for matched_first in [true, false] {
            let cards = if matched_first {
                vec![
                    json!({"name": "Участник 1", "matched": true, "matched_name": "Участник 1", "utterances_count": 1, "total_speech_sec": 2.0}),
                    json!({"name": "Собеседник 1", "matched": false, "utterances_count": 1, "total_speech_sec": 3.0}),
                    json!({"name": "Собеседник 2", "matched": false, "utterances_count": 1, "total_speech_sec": 1.0}),
                ]
            } else {
                vec![
                    json!({"name": "Собеседник 1", "matched": false, "utterances_count": 1, "total_speech_sec": 3.0}),
                    json!({"name": "Участник 1", "matched": true, "matched_name": "Участник 1", "utterances_count": 1, "total_speech_sec": 2.0}),
                    json!({"name": "Собеседник 2", "matched": false, "utterances_count": 1, "total_speech_sec": 1.0}),
                ]
            };
            let mut data = json!({
                "meta": {
                    "speakers": ["Участник 1", "Собеседник 1", "Собеседник 2"],
                    "speakers_info": cards
                },
                "stats": {},
                "utterances": [
                    {"start": 0.0, "end": 2.0, "speaker": "Участник 1", "text": "один"},
                    {"start": 2.0, "end": 5.0, "speaker": "Собеседник 1", "text": "два"},
                    {"start": 5.0, "end": 6.0, "speaker": "Собеседник 2", "text": "три"}
                ]
            });

            apply_edit(
                &mut data,
                &json!({"old_speaker": "Собеседник 1", "speaker": "Участник 1"}),
            )
            .unwrap();

            let merged = data["meta"]["speakers_info"].as_array().unwrap();
            assert_eq!(merged.len(), 2, "matched_first={matched_first}: {merged:?}");
            let u1 = merged
                .iter()
                .find(|c| c["name"] == "Участник 1")
                .expect("карточка Участник 1");
            assert_eq!(u1["matched"], true);
            assert_eq!(u1["matched_name"], "Участник 1");
            assert_eq!(u1["utterances_count"], 2);
            assert_eq!(u1["total_speech_sec"], 5.0);
        }
    }

    #[test]
    fn rename_to_matched_profile_does_not_duplicate_card() {
        let mut data = json!({
            "meta": {"speakers": ["Собеседник 1"], "speakers_info": [
                {"name": "Собеседник 1", "matched": true, "matched_name": "Сергей Золотов"}
            ]},
            "stats": {},
            "utterances": [
                {"start": 0.0, "end": 1.0, "speaker": "Собеседник 1", "text": "раз", "channel": 1}
            ]
        });
        apply_edit(&mut data, &json!({"index": 0, "speaker": "Сергей Золотов"})).unwrap();
        let cards = data["meta"]["speakers_info"].as_array().expect("карточки");
        assert_eq!(cards.len(), 1, "{cards:?}");
        assert_eq!(cards[0]["name"], "Сергей Золотов");
        assert_eq!(cards[0]["utterances_count"], 1);
    }

    #[test]
    fn new_speaker_card_has_full_schema() {
        let mut data = json!({
            "meta": {"speakers": ["Спикер"], "speakers_info": [{"name": "Спикер"}]},
            "stats": {},
            "utterances": [
                {"start": 0.0, "end": 1.0, "speaker": "Спикер", "text": "раз", "channel": 0}
            ]
        });
        apply_edit(&mut data, &json!({"index": 0, "speaker": "Новый"})).unwrap();
        let cards = data["meta"]["speakers_info"].as_array().expect("карточки");
        let card = cards
            .iter()
            .find(|c| c["name"] == "Новый")
            .expect("карточка нового спикера");
        assert_eq!(card["channel"], 0);
        assert_eq!(card["matched"], false);
        assert!(card["candidates"].is_array());
        assert!(card["similarity"].is_number());
        assert_eq!(card["utterances_count"], 1);
    }

    #[test]
    fn text_edit_drops_stale_confidence() {
        let mut data = json!({
            "meta": {"speakers": ["Спикер"], "speakers_info": []},
            "stats": {},
            "utterances": [
                {"start": 0.0, "end": 2.0, "speaker": "Спикер", "text": "раз два",
                 "words": [{"w": "раз", "conf": 0.9, "needs_review": false}],
                 "ctc_used": true}
            ]
        });
        apply_edit(&mut data, &json!({"index": 0, "text": "раз два три"})).unwrap();
        assert_eq!(data["utterances"][0]["text"], "раз два три");
        assert_eq!(data["utterances"][0]["words"], json!([]));
        assert_eq!(data["utterances"][0]["ctc_used"], json!(false));
    }

    #[test]
    fn stale_rev_rejects_edit() {
        let data = json!({
            "meta": {"speakers": ["Спикер"], "speakers_info": []},
            "stats": {},
            "utterances": [
                {"start": 0.0, "end": 1.0, "speaker": "Спикер", "text": "раз"}
            ]
        });
        // Без rev правка разрешена: клиент не обязан знать ревизию.
        assert!(guard_rev(&data, &json!({"index": 0, "text": "два"})).is_ok());

        let utterances: Vec<mr_summarize::Utterance> =
            serde_json::from_value(data["utterances"].clone()).expect("реплики");
        let rev = mr_summarize::artifact::source_rev(&utterances);
        assert!(guard_rev(&data, &json!({"index": 0, "text": "два", "rev": rev})).is_ok());

        let stale = guard_rev(
            &data,
            &json!({"index": 0, "text": "два", "rev": "чужая-ревизия"}),
        )
        .expect_err("устаревший rev должен отклоняться");
        assert_eq!(stale.0, 409);
    }

    #[test]
    fn broken_stats_returns_error_instead_of_panic() {
        let mut data = json!({
            "meta": {"speakers": ["Спикер"], "speakers_info": []},
            "stats": 7,
            "utterances": [
                {"start": 0.0, "end": 1.0, "speaker": "Спикер", "text": "раз"}
            ]
        });
        assert_eq!(
            apply_edit(&mut data, &json!({"index": 0, "text": "два"})),
            Err("Некорректная статистика в расшифровке".to_string())
        );

        data["stats"] = serde_json::Value::Null;
        apply_edit(&mut data, &json!({"index": 0, "text": "два"})).expect("Null создаёт объект");
        assert_eq!(data["stats"]["segments"], 1);
        assert_eq!(data["stats"]["words"], 1);
    }

    #[test]
    fn staging_failure_cleans_up_temp_files_and_keeps_originals() {
        let dir = std::env::temp_dir().join(format!("mr-edit-stage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let md = dir.join("rec.md");
        let txt = dir.join("rec.txt");
        let bad_json = dir.join("missing_subdir").join("rec.transcript.json");
        std::fs::write(&md, b"old md").unwrap();
        std::fs::write(&txt, b"old txt").unwrap();

        let err = write_staged_files(&[
            (&md, b"new md"),
            (&txt, b"new txt"),
            (&bad_json, b"new json"),
        ])
        .unwrap_err();
        assert_eq!(err.0, 500);
        assert_eq!(std::fs::read(&md).unwrap(), b"old md");
        assert_eq!(std::fs::read(&txt).unwrap(), b"old txt");

        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "остались временные файлы: {leftovers:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn edit_transcript_commits_json_last_and_updates_all_files() {
        let (_env, base) = crate::TempDataDir::new("edit-commit").with_save_dir("");
        let wav = base.join("take.wav");
        let json_p = base.join("take.transcript.json");
        let md_p = base.join("take.md");
        let txt_p = base.join("take.txt");
        std::fs::write(&wav, b"").unwrap();
        let initial = serde_json::to_string_pretty(&json!({
            "meta": {"speakers": ["Спикер"], "speakers_info": [{"name": "Спикер"}]},
            "stats": {},
            "utterances": [{"start": 0.0, "end": 1.0, "speaker": "Спикер", "text": "исходный"}]
        }))
        .unwrap();
        std::fs::write(&json_p, &initial).unwrap();

        // Блокируем переименование .md каталогом: .transcript.json должен остаться прежним.
        std::fs::create_dir_all(&md_p).unwrap();
        let err = edit_transcript(&json!({
            "file": wav.to_string_lossy(),
            "index": 0,
            "text": "новый",
        }))
        .unwrap_err();
        assert_eq!(err.0, 500);
        assert_eq!(std::fs::read_to_string(&json_p).unwrap(), initial);
        let leftovers: Vec<_> = std::fs::read_dir(&base)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "остались временные файлы: {leftovers:?}"
        );

        std::fs::remove_dir_all(&md_p).unwrap();
        let res = edit_transcript(&json!({
            "file": wav.to_string_lossy(),
            "index": 0,
            "text": "новый",
        }))
        .unwrap();
        assert_eq!(res["ok"], true);
        assert!(std::fs::read_to_string(&json_p).unwrap().contains("новый"));
        assert!(std::fs::read_to_string(&md_p).unwrap().contains("новый"));
        assert!(std::fs::read_to_string(&txt_p).unwrap().contains("новый"));
    }
}
