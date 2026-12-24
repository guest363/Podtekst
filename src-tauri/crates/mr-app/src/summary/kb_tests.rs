use super::*;

use mr_summarize::artifact::SCHEMA;
use rusqlite::params;
use std::sync::atomic::Ordering;

use super::ask::{initial_stage, select_chunks_in_budget};
use super::embed::{decode_vec, encode_vec, F16_BLOB_MAGIC};
use super::query::{dot_product, rrf_fuse};
use super::search::search_inner;
use super::sync::{
    needs_embedding_backfill, schedule_embedding_backfill, sync_index, sync_index_with_conn,
    EMBEDDING_SYNC, KB_EMBED_LOCK, KB_SYNC_LOCK,
};

fn sample_summary_json(item_text: &str) -> String {
    format!(
        r#"{{"schema":"{SCHEMA}","schema_minor":0,"id":"sum-1","generated_at":"2026-12-11T10:00:00Z",
            "source":{{"schema":1,"rev":"rev1","utterances":2,"chars":40,"language":"ru","duration_sec":10.0}},
            "classification":{{"preset_id":"meeting","confidence":"high","alternatives":[],"signals":[],
            "ambiguous":false,"style":"dialogue","language":"ru","classified_at":"2026-12-11T10:00:00Z",
            "heuristic_version":1,"spec_version":"classify-spec.v1","user_override":false}},
            "preset":{{"id":"meeting","version":1,"label":"Встреча","confirmed_sensitive":false}},
            "detail":"normal","output_language":"ru",
            "generator":{{"runtime":"llama.cpp/b12182","runtime_commit":"fd27b2034","backend":"sidecar",
            "model_id":"m","model_title":"M","model_sha256":"s","quant":"Q4_K_M","context":8192,
            "threads":2,"temperature":0.0,"top_p":0.9,"repeat_penalty":1.1,"max_tokens":768,
            "seed":42,"prompt_version":"meeting-v2","duration_ms":1,
            "timings_ms":{{"load":0,"prepare":0,"generate":1,"verify":0,"total":1}}}},
            "summary":{{"sections":[{{"id":"decisions","title":"Решения","role":"decision","items":[
                {{"text":"{item_text}","role":"decision","task":{{"assignee":"Спикер 1","deadline":"пятница","deadline_source":"model"}}}}
            ]}}],"warnings":[],"truncated":false,"coverage":1.0,"items_total":1}},
            "provenance":{{"mode":"single_pass","chunks":1,"reduce_levels":0,"items_dropped":0,
            "soft_claims_dropped":0,"parser_retries":0,"parser_recovered":0,"retry_reason":null}}}}"#
    )
}

#[test]
fn encode_decode_and_dot_product_roundtrip() {
    let a = vec![0.6_f32, 0.8];
    let b = vec![0.8_f32, 0.6];
    let bytes = encode_vec(&a);
    assert!(bytes.starts_with(&F16_BLOB_MAGIC));
    assert_eq!(bytes.len(), 4 + a.len() * 2);
    let decoded = decode_vec(&bytes).expect("валидный f16 вектор");
    assert_eq!(decoded.len(), 2);
    for (&x, &y) in a.iter().zip(&decoded) {
        assert!((x - y).abs() < 1e-3);
    }
    let saved = [b'F', b'1', b'6', 1, 0x00, 0x38];
    assert_eq!(encode_vec(&[0.5]), saved);
    assert_eq!(decode_vec(&saved), Some(vec![0.5]));

    let mut legacy_f32 = Vec::new();
    for &x in &a {
        legacy_f32.extend_from_slice(&x.to_le_bytes());
    }
    assert_eq!(decode_vec(&legacy_f32), Some(a.clone()));
    assert_eq!(decode_vec(&F16_BLOB_MAGIC), None);
    assert_eq!(decode_vec(&[b'F', b'1', b'6', 1, 0]), None);
    assert_eq!(decode_vec(&[]), None);
    assert_eq!(decode_vec(&[1, 2, 3]), None);
    assert!((dot_product(&a, &b) - 0.96).abs() < 1e-6);
    assert_eq!(dot_product(&a, &[1.0]), 0.0);
}

#[test]
fn rrf_fuse_uses_vector_weighted_scores() {
    let scores = rrf_fuse(&[10, 20, 30], &[20, 40, 10], 60.0);
    let s10 = scores[&10];
    let s20 = scores[&20];
    let s30 = scores[&30];
    let s40 = scores[&40];
    assert!((s20 - 1.0).abs() < 1e-6);
    assert!(s10 > s30 && s10 > s40);
    assert!(s20 >= s10);

    let tie = rrf_fuse(&[1], &[2], 60.0);
    assert!(tie[&2] > tie[&1], "ранг 0 вектора весит 0.65 > 0.35 BM25");
    assert!((tie[&1] / tie[&2] - (0.35 / 0.65)).abs() < 1e-5);
}

#[test]
fn sync_index_reembeds_dim_mismatch_and_indexes_summary() {
    let (mut env, rec) = crate::TempDataDir::new("kb-sync-opt").with_save_dir("rec");
    env.set_var("MR_SUMMARY_FAKE_BACKEND", "1");

    let transcript = serde_json::json!({
        "meta": {"speakers": ["Спикер 1"]},
        "utterances": [
            {"start": 1.0, "end": 3.0, "speaker": "Спикер 1", "text": "Обсудили бюджет и план запуска на четверг."}
        ]
    });
    std::fs::write(
        rec.join("sync-meeting.transcript.json"),
        serde_json::to_vec(&transcript).unwrap(),
    )
    .unwrap();
    std::fs::write(
        rec.join("sync-meeting.summary.json"),
        sample_summary_json("Утвердили релизный график и квоту кластера"),
    )
    .unwrap();

    let (meetings, chunks) = sync_index(false).expect("первичная индексация");
    assert_eq!(meetings, 1);
    assert_eq!(chunks, 2);

    let conn = open_db().unwrap();
    let sum_row: (i64, i64, f64, String, Vec<u8>) = conn
            .query_row(
                "SELECT chunk_idx, turn_start, time_start, text, embedding FROM chunks WHERE chunk_idx = -1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .expect("сводный чанк должен быть проиндексирован");
    assert_eq!(sum_row.0, -1);
    assert_eq!(sum_row.1, 0);
    assert_eq!(sum_row.2, 0.0);
    assert!(sum_row.3.contains("Утвердили релизный график"));
    assert!(sum_row.4.starts_with(&F16_BLOB_MAGIC));
    assert_eq!(decode_vec(&sum_row.4).unwrap().len(), 16);

    let wrong_dim_blob = encode_vec(&[0.5_f32, 0.5, 0.5, 0.5]);
    conn.execute(
        "UPDATE chunks SET embedding = ?1 WHERE chunk_idx = -1",
        params![wrong_dim_blob],
    )
    .unwrap();
    drop(conn);

    sync_index(false).expect("автопереиндексация несовпадающей размерности");
    let conn = open_db().unwrap();
    let fixed_blob: Vec<u8> = conn
        .query_row(
            "SELECT embedding FROM chunks WHERE chunk_idx = -1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(decode_vec(&fixed_blob).unwrap().len(), 16);

    let hit = search_inner(
        &KbSearchInput {
            query: "квоту кластера".to_string(),
            strategy: "hybrid".to_string(),
            speaker: None,
            date_from: None,
            limit: 5,
        },
        false,
    )
    .unwrap();
    assert!(hit
        .results
        .iter()
        .any(|r| r.text.contains("квоту кластера") && r.matched_time == 0.0));

    drop(conn);
    std::fs::remove_file(rec.join("sync-meeting.summary.json")).unwrap();
    let (_, chunks_after) = sync_index(false).expect("переиндексация после удаления summary");
    assert_eq!(chunks_after, 1);
}

#[test]
fn text_sync_skips_on_sync_lock_and_runs_during_embed_lock() {
    let (mut env, rec) = crate::TempDataDir::new("kb-sync-locks").with_save_dir("rec");
    env.set_var("MR_SUMMARY_FAKE_BACKEND", "1");

    let tr1 = serde_json::json!({
        "meta": {"speakers": ["Спикер 1"]},
        "utterances": [
            {"start": 0.0, "end": 2.0, "speaker": "Спикер 1", "text": "Первая встреча по бюджету."}
        ]
    });
    std::fs::write(
        rec.join("m1.transcript.json"),
        serde_json::to_vec(&tr1).unwrap(),
    )
    .unwrap();

    let mut conn = open_db().unwrap();
    {
        let _busy = KB_SYNC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (meetings, chunks, changed) =
            sync_index_with_conn(&mut conn, false, false, false).unwrap();
        assert_eq!((meetings, chunks, changed), (0, 0, false));
    }

    {
        let _embed_busy = KB_EMBED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (meetings, chunks, changed) =
            sync_index_with_conn(&mut conn, false, false, false).unwrap();
        assert_eq!((meetings, chunks, changed), (1, 1, true));
    }

    assert!(needs_embedding_backfill(&conn));
    assert!(!EMBEDDING_SYNC.load(Ordering::SeqCst));
    let _ = search_inner(
        &KbSearchInput {
            query: "бюджету".to_string(),
            strategy: "bm25".to_string(),
            speaker: None,
            date_from: None,
            limit: 5,
        },
        false,
    )
    .unwrap();
    assert!(!EMBEDDING_SYNC.load(Ordering::SeqCst));
}

#[test]
fn schedule_embedding_backfill_is_single_flight() {
    let mut env = crate::TempDataDir::new("kb-single-flight");
    env.set_var("MR_SUMMARY_FAKE_BACKEND", "1");
    let prev = EMBEDDING_SYNC.swap(true, Ordering::SeqCst);
    schedule_embedding_backfill();
    assert!(EMBEDDING_SYNC.load(Ordering::SeqCst));
    EMBEDDING_SYNC.store(prev, Ordering::SeqCst);
}

fn kb_meeting_transcript(utterances: &[(&str, &str)]) -> String {
    let items: Vec<serde_json::Value> = utterances
        .iter()
        .enumerate()
        .map(|(i, (speaker, text))| {
            serde_json::json!({
                "start": (i * 10) as f64,
                "end": (i * 10 + 8) as f64,
                "speaker": speaker,
                "text": text,
            })
        })
        .collect();
    serde_json::to_string(&serde_json::json!({
        "meta": {"speakers": ["Спикер 1", "Спикер 2"]},
        "utterances": items,
    }))
    .unwrap()
}

fn write_kb_archive(rec: &std::path::Path) {
    let meetings = [
        (
            "m1",
            [
                ("Спикер 1", "Обсудили альфа-бюджет и смету альфа-этапа."),
                ("Спикер 2", "Омега-риск закрыли отдельной задачей."),
            ],
            "Утвердили альфа-бюджет и смету этапа",
        ),
        (
            "m2",
            [
                ("Спикер 1", "Бета-план поставки сдвинулся на неделю."),
                ("Спикер 1", "Омега-заметка перенесена в бета-план."),
            ],
            "Согласовали бета-план поставки",
        ),
        (
            "m3",
            [
                ("Спикер 2", "Гамма-инвентарь пересчитан и описан."),
                ("Спикер 2", "Гамма-отчёт отправлен в архив."),
            ],
            "Сверили гамма-инвентарь склада",
        ),
    ];
    for (stem, utterances, item_text) in meetings {
        std::fs::write(
            rec.join(format!("{stem}.transcript.json")),
            kb_meeting_transcript(&utterances),
        )
        .unwrap();
        std::fs::write(
            rec.join(format!("{stem}.summary.json")),
            sample_summary_json(item_text),
        )
        .unwrap();
    }
}

fn search_call(query: &str, strategy: &str, speaker: Option<&str>, limit: usize) -> KbSearchInput {
    KbSearchInput {
        query: query.to_string(),
        strategy: strategy.to_string(),
        speaker: speaker.map(str::to_string),
        date_from: None,
        limit,
    }
}

fn kb_chunk_key(r: &KbSearchResult) -> String {
    format!(
        "{}:{}:{}",
        r.file.trim_end_matches(".wav"),
        r.turn_start,
        r.turn_end
    )
}

fn assert_result_rows(stage: &str, results: &[KbSearchResult], keys: &[&str], scores: &[f32]) {
    let actual_keys: Vec<String> = results.iter().map(kb_chunk_key).collect();
    assert_eq!(actual_keys, keys, "{stage}: порядок результатов");
    assert_eq!(results.len(), scores.len(), "{stage}: число результатов");
    for (i, (r, expected)) in results.iter().zip(scores).enumerate() {
        assert!(
            (r.score - expected).abs() < 1e-3,
            "{stage}: score[{i}] = {} != {expected}",
            r.score
        );
        assert_eq!(r.rerank_score, None, "{stage}: rerank_score[{i}]");
    }
}

#[test]
fn search_on_three_meetings_pins_strategies_order_and_scores() {
    let (mut env, rec) = crate::TempDataDir::new("kb-search-matrix").with_save_dir("rec");
    env.set_var("MR_SUMMARY_FAKE_BACKEND", "1");
    write_kb_archive(&rec);
    let (meetings, chunks) = sync_index(false).expect("индексация фикстуры");
    assert_eq!(meetings, 3);
    assert_eq!(chunks, 6);

    let bm25 = search_inner(&search_call("альфа", "bm25", None, 10), false).unwrap();
    assert_eq!(bm25.strategy_used, "bm25");
    assert!(bm25.vectors_ready);
    assert_eq!(bm25.total_chunks, 6);
    assert!(bm25.results.iter().all(|r| r.text.contains("альфа")));
    assert_result_rows("bm25", &bm25.results, &["m1:0:1", "m1:0:0"], &[1.0, 0.761]);

    let vector = search_inner(&search_call("бета", "vector", None, 10), false).unwrap();
    assert_eq!(vector.strategy_used, "vector");
    assert!(vector.vectors_ready);
    assert_eq!(vector.total_chunks, 6);
    assert_result_rows(
        "vector",
        &vector.results,
        &["m1:0:1", "m2:0:1", "m1:0:0", "m2:0:0", "m3:0:0", "m3:0:1"],
        &[0.596, 0.565, 0.525, 0.501, 0.496, 0.235],
    );
    for r in &vector.results {
        assert_eq!(r.bm25_score, 0.0);
        assert_eq!(r.vector_score, Some(r.score));
    }

    let hybrid = search_inner(&search_call("гамма", "hybrid", None, 10), false).unwrap();
    assert_eq!(hybrid.strategy_used, "hybrid");
    assert!(hybrid.vectors_ready);
    assert_eq!(hybrid.total_chunks, 6);
    assert_result_rows(
        "hybrid",
        &hybrid.results,
        &["m3:0:1", "m3:0:0", "m1:0:0", "m1:0:1", "m2:0:0", "m2:0:1"],
        &[1.0, 0.974, 0.640, 0.620, 0.610, 0.601],
    );
    for (r, vs) in hybrid
        .results
        .iter()
        .zip([0.465, 0.313, 0.369, 0.267, 0.198, 0.195])
    {
        match r.vector_score {
            Some(sim) => assert!((sim - vs).abs() < 1e-3, "vector_score = {sim}"),
            None => panic!("hybrid: у результата нет vector_score"),
        }
    }

    let filtered =
        search_inner(&search_call("омега", "bm25", Some("спикер 2"), 10), false).unwrap();
    assert_eq!(filtered.strategy_used, "bm25");
    assert!(filtered
        .results
        .iter()
        .all(|r| r.text.to_lowercase().contains("омега")));
    assert_result_rows("фильтр спикера", &filtered.results, &["m1:0:1"], &[1.0]);

    let empty = search_inner(&search_call("   ", "hybrid", None, 10), false).unwrap();
    assert_eq!(empty.strategy_used, "hybrid");
    assert!(empty.vectors_ready);
    assert_eq!(empty.total_chunks, 6);
    assert!(empty.results.is_empty());

    let limited = search_inner(&search_call("омега", "bm25", None, 1), false).unwrap();
    assert_result_rows("лимит", &limited.results, &["m2:0:1"], &[1.0]);
}

fn kb_stream_events(prepared: PreparedKbAsk) -> Vec<String> {
    let mut events: Vec<String> = Vec::new();
    stream_ask(prepared, |ev| {
        match ev {
            KbEvent::Stage { phase, pct, .. } => {
                events.push(format!("stage:{phase}:{pct:?}"));
            }
            KbEvent::Meta {
                strategy_used,
                vectors_ready,
                chunks,
            } => {
                let titles: Vec<String> = chunks.iter().map(|c| c.title.clone()).collect();
                events.push(format!("meta:{strategy_used}:{vectors_ready}:{titles:?}"));
            }
            KbEvent::Delta(text) => events.push(format!("delta:{text}")),
            KbEvent::Done { text, cited_chunks } => {
                events.push(format!("done:{text}:{cited_chunks:?}"));
            }
            KbEvent::Error { code, error } => events.push(format!("error:{code}:{error}")),
        }
        true
    });
    events
}

fn kb_prepared(query: &str, strategy: &str, limit: usize) -> PreparedKbAsk {
    let (cancel, guard) = crate::summary::qa::acquire_qa_slot(false).unwrap();
    PreparedKbAsk {
        query: query.to_string(),
        strategy: strategy.to_string(),
        speaker: None,
        date_from: None,
        limit,
        model_path: std::path::PathBuf::new(),
        model_sha: "fake-sha".to_string(),
        threads: 2,
        cancel,
        _guard: guard,
    }
}

#[test]
fn stream_ask_on_fake_streams_stage_meta_and_cited_done() {
    let (mut env, rec) = crate::TempDataDir::new("kb-ask-stream").with_save_dir("rec");
    env.set_var("MR_SUMMARY_FAKE_BACKEND", "1");
    write_kb_archive(&rec);
    sync_index(false).expect("индексация фикстуры");

    let events = kb_stream_events(kb_prepared("омега", "hybrid", 5));
    assert_eq!(
        events,
        [
            "stage:retrieve:None".to_string(),
            "meta:hybrid:true:[\"m2\", \"m1\", \"m3\", \"m2\", \"m1\"]".to_string(),
            "stage:load:None".to_string(),
            "stage:prefill:Some(50)".to_string(),
            "stage:prefill:Some(99)".to_string(),
            "delta:По архиву встреч согласованы шаги [#1].\n".to_string(),
            "delta:Опорные реплики: [#1]".to_string(),
            "done:По архиву встреч согласованы шаги.:[1]".to_string(),
        ]
    );
}

#[test]
fn stream_ask_empty_archive_sends_meta_and_stub_done() {
    let (mut env, _rec) = crate::TempDataDir::new("kb-ask-empty").with_save_dir("rec");
    env.set_var("MR_SUMMARY_FAKE_BACKEND", "1");

    let events = kb_stream_events(kb_prepared("что покажет архив", "bm25", 5));
    assert_eq!(
        events,
        [
            "stage:retrieve:None".to_string(),
            "meta:bm25:false:[]".to_string(),
            "done:В архиве встреч не найдено релевантных фрагментов по этому запросу.:[]"
                .to_string(),
        ]
    );
}

fn kb_chunk(id: i64, score: f32, rerank: Option<f32>, text_chars: usize) -> KbSearchResult {
    KbSearchResult {
        id,
        file: format!("f{id}"),
        title: format!("t{id}"),
        date: String::new(),
        turn_start: 0,
        turn_end: 0,
        time_start: 0.0,
        time_end: 0.0,
        matched_turn: 0,
        matched_time: 0.0,
        speakers: Vec::new(),
        text: "x".repeat(text_chars),
        bm25_score: score,
        vector_score: None,
        rerank_score: rerank,
        score,
    }
}

#[test]
fn budget_selection_keeps_min_three_cuts_tail_and_breaks_on_budget() {
    let tail = vec![
        kb_chunk(1, 1.0, Some(0.9), 10),
        kb_chunk(2, 1.0, Some(0.9), 10),
        kb_chunk(3, 1.0, Some(0.9), 10),
        kb_chunk(4, 0.5, Some(0.9), 10),
        kb_chunk(5, 0.9, Some(0.4), 10),
        kb_chunk(6, 0.9, Some(0.8), 10),
    ];
    let kept = select_chunks_in_budget(tail, 16_384);
    let kept_ids: Vec<i64> = kept.iter().map(|r| r.id).collect();
    assert_eq!(kept_ids, [1, 2, 3, 6]);

    let first_three = vec![
        kb_chunk(1, 1.0, Some(0.0), 10),
        kb_chunk(2, 1.0, Some(0.1), 10),
        kb_chunk(3, 1.0, None, 10),
        kb_chunk(4, 1.0, Some(0.2), 10),
    ];
    let kept = select_chunks_in_budget(first_three, 16_384);
    let kept_ids: Vec<i64> = kept.iter().map(|r| r.id).collect();
    assert_eq!(kept_ids, [1, 2, 3]);

    // 3620 даёт бюджет 4440: обрыв по бюджету наступает раньше минимума в три чанка.
    let long = vec![
        kb_chunk(1, 1.0, Some(0.9), 2000),
        kb_chunk(2, 1.0, Some(0.9), 2000),
        kb_chunk(3, 1.0, Some(0.9), 2000),
    ];
    let kept = select_chunks_in_budget(long, 3_620);
    let kept_ids: Vec<i64> = kept.iter().map(|r| r.id).collect();
    assert_eq!(kept_ids, [1, 2]);

    assert!(select_chunks_in_budget(Vec::new(), 16_384).is_empty());
}

#[test]
fn initial_stage_chooses_prefill_when_sidecar_loaded_else_load() {
    match initial_stage(true) {
        KbEvent::Stage { phase, pct, .. } => {
            assert_eq!(phase, "prefill");
            assert_eq!(pct, Some(5));
        }
        _ => panic!("ожидалось событие Stage"),
    }
    match initial_stage(false) {
        KbEvent::Stage { phase, pct, .. } => {
            assert_eq!(phase, "load");
            assert_eq!(pct, None);
        }
        _ => panic!("ожидалось событие Stage"),
    }
}
