use super::*;

use mr_summarize::artifact::SCHEMA;
use rusqlite::params;
use std::sync::atomic::Ordering;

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
