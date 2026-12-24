use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;

use mr_summarize::qa::chunk_transcript;
use mr_summarize::Transcript;
use rusqlite::{params, Connection};

use super::super::ApiError;
use super::db::{index_counts_from, open_db, read_meta};
use super::embed::{backfill_embeddings, KbEmbedder};
use super::scan::{read_summary_chunk, scan_transcripts, ScannedMeeting};

pub(super) static KB_SYNC_LOCK: Mutex<()> = Mutex::new(());
pub(super) static KB_EMBED_LOCK: Mutex<()> = Mutex::new(());
pub(super) static KB_INDEX_ACTIVE: AtomicUsize = AtomicUsize::new(0);
/// Фоновая доиндексация векторов: поиск не должен ждать ONNX-модель.
pub(super) static EMBEDDING_SYNC: AtomicBool = AtomicBool::new(false);
pub(super) static KB_INDEX_DONE: AtomicUsize = AtomicUsize::new(0);
pub(super) static KB_INDEX_TOTAL: AtomicUsize = AtomicUsize::new(0);

pub(super) struct IndexingGuard;

impl IndexingGuard {
    pub(super) fn new() -> Self {
        KB_INDEX_ACTIVE.fetch_add(1, Ordering::SeqCst);
        Self
    }
}

impl Drop for IndexingGuard {
    fn drop(&mut self) {
        if KB_INDEX_ACTIVE.fetch_sub(1, Ordering::SeqCst) == 1 {
            KB_INDEX_DONE.store(0, Ordering::Relaxed);
            KB_INDEX_TOTAL.store(0, Ordering::Relaxed);
        }
    }
}

pub(super) fn needs_embedding_backfill(conn: &Connection) -> bool {
    let Some(fp) = KbEmbedder::fingerprint() else {
        return false;
    };
    let total_chunks: i64 = conn
        .query_row("SELECT COUNT(*) FROM chunks", [], |r| r.get(0))
        .unwrap_or(0);
    if total_chunks == 0 {
        return false;
    }
    if read_meta(conn, "embedder_fp").as_deref() != Some(fp.as_str()) {
        return true;
    }
    let Some(dim) = read_meta(conn, "embedder_dim")
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&d| d > 0)
    else {
        return true;
    };
    conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM chunks
             WHERE embedding IS NULL
                OR (
                    CASE
                        WHEN substr(embedding, 1, 4) = X'46313601' THEN
                            CASE WHEN length(embedding) > 4 AND (length(embedding) - 4) % 2 = 0
                                 THEN (length(embedding) - 4) / 2
                                 ELSE 0 END
                        ELSE
                            CASE WHEN length(embedding) > 0 AND length(embedding) % 4 = 0
                                 THEN length(embedding) / 4
                                 ELSE 0 END
                    END
                ) != ?1
         )",
        params![dim as i64],
        |r| r.get::<_, i64>(0),
    )
    .map(|v| v != 0)
    .unwrap_or(true)
}

/// Доиндексация векторов в фоне: один прогон за раз, без блокировки текстовой синхронизации.
pub(super) fn schedule_embedding_backfill() {
    if !KbEmbedder::is_available() {
        return;
    }
    if EMBEDDING_SYNC.swap(true, Ordering::SeqCst) {
        return;
    }
    struct SyncGuard;
    impl Drop for SyncGuard {
        fn drop(&mut self) {
            EMBEDDING_SYNC.store(false, Ordering::SeqCst);
        }
    }
    let sync = SyncGuard;
    let spawn = std::thread::Builder::new()
        .name("kb-embed-backfill".into())
        .spawn(move || {
            let _sync = sync;
            let result = (|| -> Result<(), ApiError> {
                let _lock = KB_EMBED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                let _guard = IndexingGuard::new();
                let mut conn = open_db()?;
                backfill_embeddings(&mut conn)
            })();
            if let Err(error) = result {
                log::warn!(target: "kb", code = error.code; "ev=kb.backfill_failed");
            }
        });
    if let Err(error) = spawn {
        // При ошибке spawn замыкание уже сброшено и SyncGuard вернул EMBEDDING_SYNC в false.
        log::warn!(target: "kb", "ev=kb.backfill_spawn_failed error={error}");
    }
}

pub(super) fn sync_index(force: bool) -> Result<(usize, usize), ApiError> {
    let mut conn = open_db()?;
    let (meetings, chunks, _) = sync_index_with_conn(&mut conn, force, true, true)?;
    Ok((meetings, chunks))
}

/// `embed = false` оставляет векторы фоновой задаче, чтобы поиск не ждал ONNX;
/// `wait = false` не встаёт в очередь за уже идущей текстовой синхронизацией.
pub(super) fn sync_index_with_conn(
    conn: &mut Connection,
    force: bool,
    embed: bool,
    wait: bool,
) -> Result<(usize, usize, bool), ApiError> {
    let lock = if wait {
        KB_SYNC_LOCK.lock().unwrap_or_else(|e| e.into_inner())
    } else {
        match KB_SYNC_LOCK.try_lock() {
            Ok(guard) => guard,
            // Отравленный лок значит лишь панику держателя: данные целы, работаем дальше.
            Err(std::sync::TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                let (meetings, chunks) = index_counts_from(conn)?;
                return Ok((meetings, chunks, false));
            }
        }
    };
    let _guard = IndexingGuard::new();

    let scanned = scan_transcripts();
    let scanned_map: HashMap<&str, &ScannedMeeting> =
        scanned.iter().map(|m| (m.file.as_str(), m)).collect();

    let mut existing: HashMap<String, (i64, i64, i64, i64)> = HashMap::new();
    {
        let mut stmt = conn
            .prepare(
                "SELECT path, mtime_sec, size_bytes, summary_mtime_sec, summary_size_bytes
                 FROM meetings",
            )
            .map_err(|_| ApiError::new(500, "kb_db_error", "Ошибка чтения индекса."))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })
            .map_err(|_| ApiError::new(500, "kb_db_error", "Ошибка чтения индекса."))?;
        for row in rows.flatten() {
            existing.insert(row.0, (row.1, row.2, row.3, row.4));
        }
    }

    let tx = conn
        .transaction()
        .map_err(|_| ApiError::new(500, "kb_db_error", "Ошибка транзакции индекса."))?;
    let db_err = |_| ApiError::new(500, "kb_db_error", "Ошибка записи в индекс базы знаний.");
    let mut changed = false;

    for old_path in existing.keys() {
        if !scanned_map.contains_key(old_path.as_str()) {
            tx.execute("DELETE FROM chunks WHERE meeting_path = ?1", [old_path])
                .map_err(db_err)?;
            tx.execute("DELETE FROM meetings WHERE path = ?1", [old_path])
                .map_err(db_err)?;
            changed = true;
        }
    }

    for item in &scanned {
        let unchanged = !force
            && existing.get(&item.file).is_some_and(|&(m, s, sm, ss)| {
                m == item.mtime_sec
                    && s == item.size_bytes
                    && sm == item.summary_mtime_sec
                    && ss == item.summary_size_bytes
            });
        if unchanged {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&item.transcript_path) else {
            continue;
        };
        let Ok(transcript) = Transcript::from_json(&raw) else {
            continue;
        };
        changed = true;
        let chunks = chunk_transcript(&transcript);
        tx.execute("DELETE FROM chunks WHERE meeting_path = ?1", [&item.file])
            .map_err(db_err)?;
        tx.execute(
            "INSERT INTO meetings(
                 path, mtime_sec, size_bytes, title, date, summary_mtime_sec, summary_size_bytes
             )
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(path) DO UPDATE SET
               mtime_sec = excluded.mtime_sec,
               size_bytes = excluded.size_bytes,
               title = excluded.title,
               date = excluded.date,
               summary_mtime_sec = excluded.summary_mtime_sec,
               summary_size_bytes = excluded.summary_size_bytes",
            params![
                item.file,
                item.mtime_sec,
                item.size_bytes,
                item.title,
                item.date,
                item.summary_mtime_sec,
                item.summary_size_bytes
            ],
        )
        .map_err(db_err)?;
        if let Some((sum_text, sum_speakers)) = read_summary_chunk(&item.summary_path, &transcript)
        {
            let speakers_json =
                serde_json::to_string(&sum_speakers).unwrap_or_else(|_| "[]".to_string());
            tx.execute(
                "INSERT INTO chunks(
                     meeting_path, chunk_idx, turn_start, turn_end,
                     time_start, time_end, speakers_json, text, embedding
                 ) VALUES (?1, -1, 0, 0, 0.0, 0.0, ?2, ?3, NULL)",
                params![item.file, speakers_json, sum_text],
            )
            .map_err(db_err)?;
        }
        for chunk in chunks {
            let speakers_json =
                serde_json::to_string(&chunk.speakers).unwrap_or_else(|_| "[]".to_string());
            tx.execute(
                "INSERT INTO chunks(
                     meeting_path, chunk_idx, turn_start, turn_end,
                     time_start, time_end, speakers_json, text, embedding
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL)",
                params![
                    item.file,
                    chunk.chunk_idx as i64,
                    chunk.turn_start as i64,
                    chunk.turn_end as i64,
                    chunk.time_start,
                    chunk.time_end,
                    speakers_json,
                    chunk.text,
                ],
            )
            .map_err(db_err)?;
        }
    }

    tx.commit()
        .map_err(|_| ApiError::new(500, "kb_db_error", "Не удалось сохранить индекс."))?;
    // Отпускаем текстовый лок до ONNX-расчёта; порядок захвата всегда KB_EMBED_LOCK -> KB_SYNC_LOCK.
    drop(lock);

    if embed {
        let _embed_lock = KB_EMBED_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        backfill_embeddings(conn)?;
    }

    let (meetings, chunks) = index_counts_from(conn)?;
    Ok((meetings, chunks, changed))
}
