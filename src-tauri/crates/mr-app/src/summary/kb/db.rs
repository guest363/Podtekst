use std::path::PathBuf;

use rusqlite::{params, Connection};

use super::super::ApiError;

fn db_path() -> PathBuf {
    crate::config::app_data_dir().join("kb_index.sqlite3")
}

pub(super) fn open_db() -> Result<Connection, ApiError> {
    let path = db_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let conn = Connection::open(&path)
        .map_err(|_| ApiError::new(500, "kb_db_error", "Не удалось открыть индекс базы знаний."))?;
    let _ = conn.busy_timeout(std::time::Duration::from_secs(5));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         CREATE TABLE IF NOT EXISTS kb_meta (
             key TEXT PRIMARY KEY,
             value TEXT NOT NULL
         );
         CREATE TABLE IF NOT EXISTS meetings (
             path TEXT PRIMARY KEY,
             mtime_sec INTEGER NOT NULL,
             size_bytes INTEGER NOT NULL,
             title TEXT NOT NULL,
             date TEXT NOT NULL,
             summary_mtime_sec INTEGER NOT NULL DEFAULT 0,
             summary_size_bytes INTEGER NOT NULL DEFAULT 0
         );
         CREATE TABLE IF NOT EXISTS chunks (
             id INTEGER PRIMARY KEY,
             meeting_path TEXT NOT NULL,
             chunk_idx INTEGER NOT NULL,
             turn_start INTEGER NOT NULL,
             turn_end INTEGER NOT NULL,
             time_start REAL NOT NULL,
             time_end REAL NOT NULL,
             speakers_json TEXT NOT NULL,
             text TEXT NOT NULL,
             embedding BLOB
         );
         CREATE INDEX IF NOT EXISTS idx_chunks_meeting ON chunks(meeting_path);
         CREATE VIRTUAL TABLE IF NOT EXISTS chunks_fts USING fts5(
             text,
             speakers_json,
             content='chunks',
             content_rowid='id',
             tokenize='unicode61'
         );
         CREATE TRIGGER IF NOT EXISTS chunks_ai AFTER INSERT ON chunks BEGIN
             INSERT INTO chunks_fts(rowid, text, speakers_json)
             VALUES (new.id, new.text, new.speakers_json);
         END;
         CREATE TRIGGER IF NOT EXISTS chunks_ad AFTER DELETE ON chunks BEGIN
             INSERT INTO chunks_fts(chunks_fts, rowid, text, speakers_json)
             VALUES ('delete', old.id, old.text, old.speakers_json);
         END;
         CREATE TRIGGER IF NOT EXISTS chunks_au AFTER UPDATE ON chunks BEGIN
             INSERT INTO chunks_fts(chunks_fts, rowid, text, speakers_json)
             VALUES ('delete', old.id, old.text, old.speakers_json);
             INSERT INTO chunks_fts(rowid, text, speakers_json)
             VALUES (new.id, new.text, new.speakers_json);
         END;",
    )
    .map_err(|_| {
        ApiError::new(
            500,
            "kb_db_error",
            "Не удалось инициализировать схему индекса.",
        )
    })?;
    if conn
        .prepare("SELECT summary_mtime_sec FROM meetings LIMIT 0")
        .is_err()
    {
        conn.execute_batch(
            "ALTER TABLE meetings ADD COLUMN summary_mtime_sec INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE meetings ADD COLUMN summary_size_bytes INTEGER NOT NULL DEFAULT 0;",
        )
        .map_err(|_| ApiError::new(500, "kb_db_error", "Не удалось обновить схему индекса."))?;
    }
    Ok(conn)
}

pub(super) fn index_counts_from(conn: &Connection) -> Result<(usize, usize), ApiError> {
    let indexed_meetings: i64 = conn
        .query_row("SELECT COUNT(*) FROM meetings", [], |r| r.get(0))
        .unwrap_or(0);
    let total_chunks: i64 = conn
        .query_row("SELECT COUNT(*) FROM chunks", [], |r| r.get(0))
        .unwrap_or(0);
    Ok((indexed_meetings as usize, total_chunks as usize))
}

pub(super) fn read_meta(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row(
        "SELECT value FROM kb_meta WHERE key = ?1",
        params![key],
        |r| r.get(0),
    )
    .ok()
}

pub(super) fn write_embedder_meta(conn: &Connection, fp: &str, dim: usize) -> Result<(), ApiError> {
    let db_err = |_| ApiError::new(500, "kb_db_error", "Ошибка метаданных индекса.");
    conn.execute(
        "INSERT INTO kb_meta(key, value) VALUES ('embedder_fp', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![fp],
    )
    .map_err(db_err)?;
    conn.execute(
        "INSERT INTO kb_meta(key, value) VALUES ('embedder_dim', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![dim.to_string()],
    )
    .map_err(db_err)?;
    Ok(())
}
