use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use half::f16;
use mr_summarize::qa::{
    build_kb_qa_prompt, chunk_transcript, extract_citations, strip_citation_markers, KbChunkRef,
};
use mr_summarize::Transcript;
use rusqlite::{params, Connection};
use serde::Serialize;
use serde_json::{json, Value};

use super::backend::{CancelToken, GenerateRequest};
use super::config;
use super::pipeline::build_pair_scorer;
use super::qa::{acquire_qa_slot, resolve_qa_model, QaBackend, QaSlotGuard};
use super::sidecar;
use super::stream;
use super::ApiError;

static KB_SYNC_LOCK: Mutex<()> = Mutex::new(());
static KB_EMBED_LOCK: Mutex<()> = Mutex::new(());
static KB_INDEX_ACTIVE: AtomicUsize = AtomicUsize::new(0);
/// Фоновая доиндексация векторов: поиск не должен ждать ONNX-модель.
static EMBEDDING_SYNC: AtomicBool = AtomicBool::new(false);
static KB_INDEX_DONE: AtomicUsize = AtomicUsize::new(0);
static KB_INDEX_TOTAL: AtomicUsize = AtomicUsize::new(0);

const F16_BLOB_MAGIC: [u8; 4] = *b"F16\x01";
const RRF_WEIGHT_BM25: f32 = 0.35;
const RRF_WEIGHT_VEC: f32 = 0.65;
const SUMMARY_CHUNK_MAX_CHARS: usize = 1_800;
const SUMMARY_CHUNK_HEADER: &str = "[Итоги встречи]";

const MEDIA_EXTS: &[&str] = &[
    "wav", "mp3", "m4a", "ogg", "flac", "aac", "opus", "mp4", "mkv", "mov", "avi", "webm", "m4v",
];

struct IndexingGuard;

impl IndexingGuard {
    fn new() -> Self {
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

#[derive(Debug, Clone, Serialize)]
pub struct KbSearchResult {
    pub id: i64,
    pub file: String,
    pub title: String,
    pub date: String,
    pub turn_start: usize,
    pub turn_end: usize,
    pub time_start: f64,
    pub time_end: f64,
    pub matched_turn: usize,
    pub matched_time: f64,
    pub speakers: Vec<String>,
    pub text: String,
    pub bm25_score: f32,
    pub vector_score: Option<f32>,
    pub rerank_score: Option<f32>,
    pub score: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct KbSearchResponse {
    pub strategy_used: String,
    pub vectors_ready: bool,
    pub total_chunks: usize,
    pub results: Vec<KbSearchResult>,
}

pub struct KbSearchInput {
    pub query: String,
    pub strategy: String,
    pub speaker: Option<String>,
    pub date_from: Option<String>,
    pub limit: usize,
}

pub struct PreparedKbAsk {
    query: String,
    strategy: String,
    speaker: Option<String>,
    date_from: Option<String>,
    limit: usize,
    model_path: PathBuf,
    model_sha: String,
    threads: u32,
    cancel: CancelToken,
    _guard: QaSlotGuard,
}

pub enum KbEvent {
    Stage {
        phase: &'static str,
        pct: Option<u8>,
        label: String,
    },
    Meta {
        strategy_used: String,
        vectors_ready: bool,
        chunks: Vec<KbSearchResult>,
    },
    Delta(String),
    Done {
        text: String,
        cited_chunks: Vec<usize>,
    },
    Error {
        code: &'static str,
        error: String,
    },
}

impl KbEvent {
    pub fn to_sse(&self) -> String {
        let (event, payload): (&str, Value) = match self {
            Self::Stage { phase, pct, label } => (
                "stage",
                json!({ "phase": phase, "pct": pct, "label": label }),
            ),
            Self::Meta {
                strategy_used,
                vectors_ready,
                chunks,
            } => (
                "meta",
                json!({
                    "strategy_used": strategy_used,
                    "vectors_ready": vectors_ready,
                    "chunks": chunks,
                }),
            ),
            Self::Delta(text) => ("delta", json!({ "text": text })),
            Self::Done { text, cited_chunks } => (
                "done",
                json!({ "text": text, "cited_chunks": cited_chunks }),
            ),
            Self::Error { code, error } => ("error", json!({ "code": code, "error": error })),
        };
        format!("event: {event}\ndata: {payload}\n\n")
    }
}

fn db_path() -> PathBuf {
    crate::config::app_data_dir().join("kb_index.sqlite3")
}

fn open_db() -> Result<Connection, ApiError> {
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

struct ScannedMeeting {
    file: String,
    transcript_path: PathBuf,
    mtime_sec: i64,
    size_bytes: i64,
    summary_path: PathBuf,
    summary_mtime_sec: i64,
    summary_size_bytes: i64,
    title: String,
    date: String,
}

fn file_stamp(path: &Path) -> (i64, i64) {
    let Ok(meta) = std::fs::metadata(path) else {
        return (0, 0);
    };
    if !meta.is_file() {
        return (0, 0);
    }
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or(0);
    (mtime, meta.len() as i64)
}

fn scan_transcripts() -> Vec<ScannedMeeting> {
    let root = crate::config::save_dir();
    let registry = crate::media_registry::load_registry();
    let mut out = Vec::new();
    walk_transcripts(&root, &root, 0, &registry, &mut out);
    out
}

fn resolve_media_for_stem(parent: &Path, stem: &str) -> Option<PathBuf> {
    if let Some(found) = MEDIA_EXTS
        .iter()
        .map(|ext| parent.join(format!("{stem}.{ext}")))
        .find(|p| p.is_file())
    {
        return Some(found);
    }
    // Case-insensitive fallback на Linux (например, `.MP3`, `.WAV`, `.M4A`).
    let entries = std::fs::read_dir(parent).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let Some(s) = p.file_stem().and_then(|v| v.to_str()) else {
            continue;
        };
        if s != stem {
            continue;
        }
        let Some(ext) = p.extension().and_then(|v| v.to_str()) else {
            continue;
        };
        if MEDIA_EXTS.iter().any(|m| ext.eq_ignore_ascii_case(m)) {
            return Some(p);
        }
    }
    None
}

fn walk_transcripts(
    root: &Path,
    dir: &Path,
    depth: usize,
    registry: &crate::media_registry::Registry,
    out: &mut Vec<ScannedMeeting>,
) {
    if depth > 4 {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if meta.is_dir() {
            if crate::config::inside_save_dir(&path) {
                walk_transcripts(root, &path, depth + 1, registry, out);
            }
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(stem) = name.strip_suffix(".transcript.json") else {
            continue;
        };
        if !crate::config::inside_save_dir(&path) {
            continue;
        }
        let parent = path.parent().unwrap_or(root);
        let media_path = resolve_media_for_stem(parent, stem)
            .unwrap_or_else(|| parent.join(format!("{stem}.wav")));
        if registry.is_hidden(&media_path) {
            continue;
        }
        let file = media_path
            .strip_prefix(root)
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_else(|_| format!("{stem}.wav"));
        let mtime_sec = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos().min(i64::MAX as u128) as i64)
            .unwrap_or(0);
        let size_bytes = meta.len() as i64;
        let date = chrono::DateTime::from_timestamp(mtime_sec / 1_000_000_000, 0)
            .map(|dt| {
                chrono::DateTime::<chrono::Local>::from(dt)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_default();
        let title = stem.to_string();
        let summary_path = parent.join(format!("{stem}.summary.json"));
        let (summary_mtime_sec, summary_size_bytes) = file_stamp(&summary_path);
        out.push(ScannedMeeting {
            file,
            transcript_path: path,
            mtime_sec,
            size_bytes,
            summary_path,
            summary_mtime_sec,
            summary_size_bytes,
            title,
            date,
        });
    }
}

fn read_summary_chunk(
    summary_path: &Path,
    transcript: &Transcript,
) -> Option<(String, Vec<String>)> {
    let raw = std::fs::read_to_string(summary_path).ok()?;
    let artifact = mr_summarize::artifact::parse_artifact(&raw).ok()?;
    format_summary_chunk(&artifact, transcript)
}

fn format_summary_chunk(
    artifact: &mr_summarize::artifact::SummaryArtifact,
    transcript: &Transcript,
) -> Option<(String, Vec<String>)> {
    let mut out = String::from(SUMMARY_CHUNK_HEADER);
    let mut speakers: Vec<String> = Vec::new();
    for u in &transcript.utterances {
        let spk = u.speaker.trim();
        if !spk.is_empty() && !speakers.iter().any(|s| s == spk) {
            speakers.push(spk.to_string());
        }
    }
    let mut pushed_any = false;
    'sections: for sec in &artifact.summary.sections {
        let items: Vec<String> = sec
            .items
            .iter()
            .filter_map(|item| {
                let text = item.text.trim();
                if text.is_empty() {
                    return None;
                }
                let mut line = format!("- {text}");
                if let Some(task) = &item.task {
                    if let Some(assignee) = task
                        .assignee
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        if !speakers.iter().any(|s| s == assignee) {
                            speakers.push(assignee.to_string());
                        }
                        line.push_str(&format!(" ({assignee})"));
                    }
                    if let Some(deadline) = task
                        .deadline
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        line.push_str(&format!(" [срок: {deadline}]"));
                    }
                }
                Some(line)
            })
            .collect();
        if items.is_empty() {
            continue;
        }
        let title = sec.title.trim();
        if !title.is_empty() {
            let need = out.chars().count() + title.chars().count() + 2;
            if pushed_any && need >= SUMMARY_CHUNK_MAX_CHARS {
                break;
            }
            out.push('\n');
            out.push_str(title);
            out.push(':');
        }
        for line in items {
            let need = out.chars().count() + line.chars().count() + 1;
            if need > SUMMARY_CHUNK_MAX_CHARS {
                if !pushed_any {
                    let room = SUMMARY_CHUNK_MAX_CHARS.saturating_sub(out.chars().count() + 1);
                    if room > 0 {
                        out.push('\n');
                        out.extend(line.chars().take(room));
                        pushed_any = true;
                    }
                }
                break 'sections;
            }
            out.push('\n');
            out.push_str(&line);
            pushed_any = true;
        }
    }
    pushed_any.then_some((out, speakers))
}

pub fn sync_index(force: bool) -> Result<(usize, usize), ApiError> {
    let mut conn = open_db()?;
    let (meetings, chunks, _) = sync_index_with_conn(&mut conn, force, true, true)?;
    Ok((meetings, chunks))
}

/// `embed = false` оставляет векторы фоновой задаче, чтобы поиск не ждал ONNX;
/// `wait = false` не встаёт в очередь за уже идущей текстовой синхронизацией.
fn sync_index_with_conn(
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

fn index_counts_from(conn: &Connection) -> Result<(usize, usize), ApiError> {
    let indexed_meetings: i64 = conn
        .query_row("SELECT COUNT(*) FROM meetings", [], |r| r.get(0))
        .unwrap_or(0);
    let total_chunks: i64 = conn
        .query_row("SELECT COUNT(*) FROM chunks", [], |r| r.get(0))
        .unwrap_or(0);
    Ok((indexed_meetings as usize, total_chunks as usize))
}

fn needs_embedding_backfill(conn: &Connection) -> bool {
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
fn schedule_embedding_backfill() {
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

pub(crate) fn encode_vec(v: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(F16_BLOB_MAGIC.len() + v.len() * 2);
    out.extend_from_slice(&F16_BLOB_MAGIC);
    for &x in v {
        out.extend_from_slice(&f16::from_f32(x).to_bits().to_le_bytes());
    }
    out
}

pub(crate) fn decode_vec(bytes: &[u8]) -> Option<Vec<f32>> {
    if let Some(payload) = bytes.strip_prefix(&F16_BLOB_MAGIC) {
        let (chunks, rest) = payload.as_chunks::<2>();
        if chunks.is_empty() || !rest.is_empty() {
            return None;
        }
        return Some(
            chunks
                .iter()
                .copied()
                .map(|b| f16::from_bits(u16::from_le_bytes(b)).to_f32())
                .collect(),
        );
    }
    let (chunks, rest) = bytes.as_chunks::<4>();
    if chunks.is_empty() || !rest.is_empty() {
        return None;
    }
    Some(chunks.iter().copied().map(f32::from_le_bytes).collect())
}

pub(crate) fn dot_product(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() {
        return 0.0;
    }
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

pub(crate) fn rrf_fuse(bm25_ids: &[i64], vec_ids: &[i64], k: f32) -> HashMap<i64, f32> {
    let mut scores: HashMap<i64, f32> = HashMap::new();
    for (rank, &id) in bm25_ids.iter().enumerate() {
        *scores.entry(id).or_insert(0.0) += RRF_WEIGHT_BM25 / (k + (rank as f32) + 1.0);
    }
    for (rank, &id) in vec_ids.iter().enumerate() {
        *scores.entry(id).or_insert(0.0) += RRF_WEIGHT_VEC / (k + (rank as f32) + 1.0);
    }
    let max_score = scores.values().copied().fold(0.0_f32, f32::max);
    if max_score > 0.0 {
        for v in scores.values_mut() {
            *v = (*v / max_score).clamp(0.0, 1.0);
        }
    }
    scores
}

enum KbEmbedder {
    #[cfg(feature = "onnx")]
    Onnx(Box<mr_ml::onnx::TextEmbedder>),
    #[cfg(any(debug_assertions, test))]
    Fake,
}

impl KbEmbedder {
    fn is_available() -> bool {
        #[cfg(any(debug_assertions, test))]
        if super::backend::fake_mode().is_some() {
            return true;
        }
        #[cfg(feature = "onnx")]
        if super::catalog::embedder_dir().is_some() {
            return true;
        }
        false
    }

    fn fingerprint() -> Option<String> {
        #[cfg(any(debug_assertions, test))]
        if super::backend::fake_mode().is_some() {
            return Some("fake:16".to_string());
        }
        #[cfg(feature = "onnx")]
        if let Some((dir, _)) = super::catalog::embedder_dir() {
            let model_file = [
                "frida_int8.onnx",
                "model_int8.onnx",
                "model_quantized.onnx",
                "model.onnx",
            ]
            .iter()
            .map(|f| dir.join(f))
            .find(|p| p.is_file());
            let (mtime, size) = model_file.as_deref().map(file_stamp).unwrap_or((0, 0));
            return Some(format!("{}|{size}|{mtime}", dir.display()));
        }
        None
    }

    fn open() -> Option<Self> {
        #[cfg(any(debug_assertions, test))]
        if super::backend::fake_mode().is_some() {
            return Some(Self::Fake);
        }
        #[cfg(feature = "onnx")]
        if let Some((dir, _)) = super::catalog::embedder_dir() {
            if let Ok(embedder) = mr_ml::onnx::TextEmbedder::load(&dir) {
                return Some(Self::Onnx(Box::new(embedder)));
            }
        }
        None
    }

    fn embed_query(&mut self, query: &str) -> Result<Vec<f32>, String> {
        match self {
            #[cfg(feature = "onnx")]
            Self::Onnx(e) => e.embed_query(query),
            #[cfg(any(debug_assertions, test))]
            Self::Fake => Ok(fake_trigram_embed(query)),
        }
    }

    fn embed_documents(&mut self, docs: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        match self {
            #[cfg(feature = "onnx")]
            Self::Onnx(e) => e.embed_documents(docs),
            #[cfg(any(debug_assertions, test))]
            Self::Fake => Ok(docs.iter().map(|t| fake_trigram_embed(t)).collect()),
        }
    }
}

#[cfg(any(debug_assertions, test))]
fn fake_trigram_embed(text: &str) -> Vec<f32> {
    let mut v = vec![0.0_f32; 16];
    let chars: Vec<char> = text.to_lowercase().chars().collect();
    if chars.len() < 3 {
        let mut h = 0xcbf29ce484222325_u64;
        for ch in chars {
            h ^= ch as u64;
            h = h.wrapping_mul(0x100000001b3);
        }
        v[(h as usize) % 16] += 1.0;
    } else {
        for win in chars.windows(3) {
            let mut h = 0xcbf29ce484222325_u64;
            for &ch in win {
                h ^= ch as u64;
                h = h.wrapping_mul(0x100000001b3);
            }
            v[(h as usize) % 16] += 1.0;
        }
    }
    let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if norm > 0.0 {
        for x in &mut v {
            *x /= norm;
        }
    }
    v
}

fn read_meta(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row(
        "SELECT value FROM kb_meta WHERE key = ?1",
        params![key],
        |r| r.get(0),
    )
    .ok()
}

fn write_embedder_meta(conn: &Connection, fp: &str, dim: usize) -> Result<(), ApiError> {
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

fn pending_chunks_for_dim(
    conn: &Connection,
    expected_dim: Option<usize>,
) -> Result<Vec<(i64, String)>, ApiError> {
    let db_err = |_| ApiError::new(500, "kb_db_error", "Ошибка чтения чанков для векторов.");
    let mut rows_out = Vec::new();
    match expected_dim {
        Some(dim) => {
            let mut stmt = conn
                .prepare(
                    "SELECT id, text FROM chunks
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
                        ) != ?1",
                )
                .map_err(db_err)?;
            let rows = stmt
                .query_map(params![dim as i64], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(db_err)?;
            rows_out.extend(rows.flatten());
        }
        None => {
            let mut stmt = conn
                .prepare("SELECT id, text FROM chunks WHERE embedding IS NULL")
                .map_err(db_err)?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(db_err)?;
            rows_out.extend(rows.flatten());
        }
    }
    Ok(rows_out)
}

fn backfill_embeddings(conn: &mut Connection) -> Result<(), ApiError> {
    let Some(fp) = KbEmbedder::fingerprint() else {
        return Ok(());
    };
    let total_chunks: i64 = conn
        .query_row("SELECT COUNT(*) FROM chunks", [], |r| r.get(0))
        .unwrap_or(0);
    if total_chunks == 0 {
        return Ok(());
    }

    let cached_fp = read_meta(conn, "embedder_fp");
    let cached_dim = read_meta(conn, "embedder_dim")
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&d| d > 0);
    let known_dim = if cached_fp.as_deref() == Some(fp.as_str()) {
        cached_dim
    } else {
        None
    };

    if let Some(dim) = known_dim {
        let pending = pending_chunks_for_dim(conn, Some(dim))?;
        if pending.is_empty() {
            return Ok(());
        }
        let Some(mut embedder) = KbEmbedder::open() else {
            return Ok(());
        };
        return write_chunk_embeddings(conn, &mut embedder, &pending, Some(&fp));
    }

    let Some(mut embedder) = KbEmbedder::open() else {
        return Ok(());
    };
    let embedded_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM chunks WHERE embedding IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);

    let pending = if embedded_count == 0 {
        pending_chunks_for_dim(conn, None)?
    } else {
        let Ok(probe) = embedder.embed_documents(&[" "]) else {
            return Ok(());
        };
        let Some(active_dim) = probe.first().map(Vec::len).filter(|&d| d > 0) else {
            return Ok(());
        };
        if cached_fp.as_deref() != Some(fp.as_str()) {
            {
                let _sync_lock = KB_SYNC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                // Смена модели эмбеддера: старые векторы той же размерности
                // нельзя смешивать с новыми — пересчитываем все фрагменты.
                conn.execute("UPDATE chunks SET embedding = NULL", [])
                    .map_err(|_| {
                        ApiError::new(500, "kb_db_error", "Ошибка сброса векторов индекса.")
                    })?;
                write_embedder_meta(conn, &fp, active_dim)?;
            }
            pending_chunks_for_dim(conn, None)?
        } else {
            {
                let _sync_lock = KB_SYNC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
                write_embedder_meta(conn, &fp, active_dim)?;
            }
            pending_chunks_for_dim(conn, Some(active_dim))?
        }
    };

    if !pending.is_empty() {
        write_chunk_embeddings(conn, &mut embedder, &pending, Some(&fp))?;
    }
    // Освобождаем ONNX-сессию сразу после индексации, чтобы не конкурировать с llama-server за ОЗУ.
    drop(embedder);
    Ok(())
}

fn write_chunk_embeddings(
    conn: &mut Connection,
    embedder: &mut KbEmbedder,
    pending: &[(i64, String)],
    fp: Option<&str>,
) -> Result<(), ApiError> {
    let db_err = |_| ApiError::new(500, "kb_db_error", "Ошибка сохранения векторов.");
    KB_INDEX_TOTAL.store(pending.len(), Ordering::SeqCst);
    KB_INDEX_DONE.store(0, Ordering::SeqCst);
    let mut meta_written = false;
    for batch in pending.chunks(16) {
        let texts: Vec<&str> = batch.iter().map(|(_, t)| t.as_str()).collect();
        let Ok(vecs) = embedder.embed_documents(&texts) else {
            break;
        };
        // Лок берём только на короткую запись в SQLite, не на время расчёта ONNX-векторов.
        let _sync_lock = KB_SYNC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        if !meta_written {
            if let (Some(fp), Some(dim)) = (fp, vecs.first().map(Vec::len).filter(|&d| d > 0)) {
                write_embedder_meta(conn, fp, dim)?;
                meta_written = true;
            }
        }
        let tx = conn.transaction().map_err(db_err)?;
        for ((id, text), vec) in batch.iter().zip(vecs) {
            let blob = encode_vec(&vec);
            tx.execute(
                "UPDATE chunks SET embedding = ?1 WHERE id = ?2 AND text = ?3",
                params![blob, *id, text.as_str()],
            )
            .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)?;
        KB_INDEX_DONE.fetch_add(batch.len(), Ordering::SeqCst);
    }
    Ok(())
}

pub fn status() -> Result<Value, ApiError> {
    let conn = open_db()?;
    let total_meetings = scan_transcripts().len();
    let indexed_meetings: i64 = conn
        .query_row("SELECT COUNT(*) FROM meetings", [], |r| r.get(0))
        .unwrap_or(0);
    let total_chunks: i64 = conn
        .query_row("SELECT COUNT(*) FROM chunks", [], |r| r.get(0))
        .unwrap_or(0);
    let vectors_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM chunks WHERE embedding IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let embedder_ready = KbEmbedder::is_available();
    Ok(json!({
        "indexed_meetings": indexed_meetings as usize,
        "total_meetings": total_meetings,
        "total_chunks": total_chunks as usize,
        "vectors_ready": vectors_count > 0 && embedder_ready,
        "embedder_ready": embedder_ready,
        "vector_chunks": vectors_count as usize,
        "indexing": KB_INDEX_ACTIVE.load(Ordering::SeqCst) > 0,
        "index_done": KB_INDEX_DONE.load(Ordering::SeqCst),
        "index_total": KB_INDEX_TOTAL.load(Ordering::SeqCst),
    }))
}

pub fn reindex() -> Result<Value, ApiError> {
    // Инкрементально: не трогаем неизменённые встречи и уже посчитанные векторы.
    let (indexed_meetings, total_chunks) = sync_index(false)?;
    Ok(json!({
        "indexed_meetings": indexed_meetings,
        "total_chunks": total_chunks,
    }))
}

fn stem_fts_token(word: &str) -> String {
    let chars: Vec<char> = word.chars().collect();
    let is_cyr = chars.iter().any(|c| ('а'..='я').contains(c) || *c == 'ё');
    if !is_cyr || chars.len() < 5 {
        return word.to_string();
    }
    let cut = if chars.len() >= 7 { 2 } else { 1 };
    chars[..chars.len() - cut].iter().collect()
}

fn fts_term(token: &str) -> String {
    if token.chars().count() >= 3 {
        format!("\"{token}\"*")
    } else {
        format!("\"{token}\"")
    }
}

fn tokenize_query(query: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for part in query.split(|c: char| !c.is_alphanumeric()) {
        let lower = part.to_lowercase().replace('ё', "е");
        if lower.chars().count() < 2 {
            continue;
        }
        let stemmed = stem_fts_token(&lower);
        if seen.insert(stemmed.clone()) {
            out.push(stemmed);
            if out.len() >= 16 {
                break;
            }
        }
    }
    out
}

fn build_fts_query(query: &str) -> Option<String> {
    let tokens = tokenize_query(query);
    if tokens.is_empty() {
        return None;
    }
    Some(
        tokens
            .into_iter()
            .map(|t| fts_term(&t))
            .collect::<Vec<_>>()
            .join(" OR "),
    )
}

/// Статистический отбор токенов по документной частоте (IDF) без хардкода стоп-слов:
/// частые слова (>35% фрагментов архива) автоматически отсекаются, а самые редкие
/// термины/имена идут первыми в строгий `AND`-запрос, с откатом на `OR` по редким токенам.
fn build_idf_fts_queries(conn: &Connection, query: &str, total_chunks: usize) -> Vec<String> {
    let tokens = tokenize_query(query);
    if tokens.is_empty() {
        return Vec::new();
    }
    let mut with_df: Vec<(String, usize)> = tokens
        .into_iter()
        .map(|t| {
            let expr = fts_term(&t);
            let df: i64 = conn
                .query_row(
                    "SELECT COUNT(*) FROM chunks_fts WHERE chunks_fts MATCH ?1",
                    params![&expr],
                    |r| r.get(0),
                )
                .unwrap_or(0);
            (t, df.max(0) as usize)
        })
        .filter(|(_, df)| *df > 0)
        .collect();
    if with_df.is_empty() {
        return Vec::new();
    }
    with_df.sort_by_key(|(_, df)| *df);

    let max_df = ((total_chunks as f64) * 0.35).ceil() as usize;
    let rare: Vec<String> = with_df
        .iter()
        .filter(|(_, df)| total_chunks < 10 || *df <= max_df)
        .map(|(t, _)| t.clone())
        .collect();
    let chosen: Vec<String> = if rare.is_empty() {
        with_df.into_iter().take(4).map(|(t, _)| t).collect()
    } else {
        rare.into_iter().take(6).collect()
    };

    let mut queries = Vec::new();
    if chosen.len() >= 2 {
        let strict = chosen
            .iter()
            .take(3)
            .map(|t| fts_term(t))
            .collect::<Vec<_>>()
            .join(" AND ");
        queries.push(strict);
    }
    let broad = chosen
        .iter()
        .map(|t| fts_term(t))
        .collect::<Vec<_>>()
        .join(" OR ");
    queries.push(broad);
    queries
}

/// Ограничивает число фрагментов с одной встречи (до `max_per_meeting`),
/// чтобы обзорные запросы по архиву охватывали разные встречи, а не один созвон.
fn diversify_by_meeting(
    results: Vec<KbSearchResult>,
    limit: usize,
    max_per_meeting: usize,
) -> Vec<KbSearchResult> {
    let mut per_meeting: HashMap<String, usize> = HashMap::new();
    let mut picked = Vec::with_capacity(limit.min(results.len()));
    let mut overflow = Vec::new();
    for item in results {
        let cnt = per_meeting.entry(item.file.clone()).or_insert(0);
        if *cnt < max_per_meeting {
            *cnt += 1;
            picked.push(item);
            if picked.len() >= limit {
                return picked;
            }
        } else {
            overflow.push(item);
        }
    }
    for item in overflow {
        if picked.len() >= limit {
            break;
        }
        picked.push(item);
    }
    picked
}

fn query_bm25(
    conn: &Connection,
    query: &str,
    speaker_filter: Option<&str>,
    date_from: Option<&str>,
    total_chunks: usize,
) -> Result<Vec<KbSearchResult>, ApiError> {
    let fts_queries = build_idf_fts_queries(conn, query, total_chunks);
    if fts_queries.is_empty() {
        return Ok(Vec::new());
    }
    let spk_fts = speaker_filter.and_then(build_fts_query);
    let sql_limit: i64 = if speaker_filter.is_some() { 128 } else { 64 };
    let date_min = date_from.unwrap_or("");

    let mut stmt = conn
        .prepare(
            "SELECT c.id, c.meeting_path, m.title, m.date,
                    c.turn_start, c.turn_end, c.time_start, c.time_end,
                    c.speakers_json, c.text, bm25(chunks_fts) AS rank
             FROM chunks_fts
             JOIN chunks c ON c.id = chunks_fts.rowid
             JOIN meetings m ON m.path = c.meeting_path
             WHERE chunks_fts MATCH ?1 AND (?2 = '' OR m.date >= ?2)
             ORDER BY rank
             LIMIT ?3",
        )
        .map_err(|_| ApiError::new(500, "kb_db_error", "Ошибка поиска в индексе."))?;

    let mut seen_ids = HashSet::new();
    let mut rows_out: Vec<(KbSearchResult, f64)> = Vec::new();
    for (stage_idx, fts_q) in fts_queries.iter().enumerate() {
        let effective_fts = match spk_fts.as_deref() {
            Some(sf) => format!("({fts_q}) AND speakers_json:({sf})"),
            None => fts_q.clone(),
        };
        let stage_boost = if stage_idx == 0 && fts_queries.len() > 1 {
            1.35
        } else {
            1.0
        };
        let iter = stmt
            .query_map(params![&effective_fts, date_min, sql_limit], |row| {
                let speakers_json: String = row.get(8)?;
                let speakers: Vec<String> =
                    serde_json::from_str(&speakers_json).unwrap_or_default();
                let rank: f64 = row.get(10)?;
                let turn_start = row.get::<_, i64>(4)?.max(0) as usize;
                let time_start: f64 = row.get(6)?;
                Ok((
                    KbSearchResult {
                        id: row.get(0)?,
                        file: row.get(1)?,
                        title: row.get(2)?,
                        date: row.get(3)?,
                        turn_start,
                        turn_end: row.get::<_, i64>(5)?.max(0) as usize,
                        time_start,
                        time_end: row.get(7)?,
                        matched_turn: turn_start,
                        matched_time: time_start,
                        speakers,
                        text: row.get(9)?,
                        bm25_score: 0.0,
                        vector_score: None,
                        rerank_score: None,
                        score: 0.0,
                    },
                    (-rank).max(0.0) * stage_boost,
                ))
            })
            .map_err(|_| ApiError::new(500, "kb_db_error", "Ошибка выполнения поиска."))?;

        for item in iter.flatten() {
            if let Some(spk) = speaker_filter {
                if !item
                    .0
                    .speakers
                    .iter()
                    .any(|s| s.trim().to_lowercase() == spk)
                {
                    continue;
                }
            }
            if seen_ids.insert(item.0.id) {
                rows_out.push(item);
            }
        }
        if rows_out.len() >= 32 {
            break;
        }
    }

    let max_raw = rows_out.iter().map(|(_, raw)| *raw).fold(0.0_f64, f64::max);
    Ok(rows_out
        .into_iter()
        .take(64)
        .map(|(mut item, raw)| {
            let norm = if max_raw > 0.0 {
                (raw / max_raw).clamp(0.0, 1.0) as f32
            } else {
                0.0
            };
            item.bm25_score = norm;
            item.score = norm;
            item
        })
        .collect())
}

fn query_vector(
    conn: &Connection,
    query_vec: &[f32],
    speaker_filter: Option<&str>,
    date_from: Option<&str>,
) -> Result<Vec<KbSearchResult>, ApiError> {
    let date_min = date_from.unwrap_or("");
    let db_err = |_| ApiError::new(500, "kb_db_error", "Ошибка векторного поиска.");
    // Одна отложенная транзакция удерживает общий снимок между двумя проходами.
    let tx = conn.unchecked_transaction().map_err(db_err)?;
    let mut scored: Vec<(f32, i64)> = Vec::new();
    {
        // Первый проход: только вектор и поля фильтра. Полные строки (текст,
        // заголовки) читаются лишь для отобранной верхушки.
        let mut stmt = tx
            .prepare(
                "SELECT c.id, c.speakers_json, c.embedding
                 FROM chunks c
                 JOIN meetings m ON m.path = c.meeting_path
                 WHERE c.embedding IS NOT NULL AND (?1 = '' OR m.date >= ?1)",
            )
            .map_err(db_err)?;

        let iter = stmt
            .query_map(params![date_min], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, Vec<u8>>(2)?,
                ))
            })
            .map_err(db_err)?;

        for (id, speakers_json, blob) in iter.flatten() {
            if let Some(spk) = speaker_filter {
                let speakers: Vec<String> =
                    serde_json::from_str(&speakers_json).unwrap_or_default();
                if !speakers.iter().any(|s| s.trim().to_lowercase() == spk) {
                    continue;
                }
            }
            let Some(vec) = decode_vec(&blob) else {
                continue;
            };
            if vec.len() != query_vec.len() {
                continue;
            }
            let sim = dot_product(query_vec, &vec).clamp(0.0, 1.0);
            if sim <= 0.0 {
                continue;
            }
            scored.push((sim, id));
        }
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored.truncate(64);

    let mut out = Vec::with_capacity(scored.len());
    if !scored.is_empty() {
        let mut stmt = tx
            .prepare(
                "SELECT c.id, c.meeting_path, m.title, m.date,
                        c.turn_start, c.turn_end, c.time_start, c.time_end,
                        c.speakers_json, c.text
                 FROM chunks c
                 JOIN meetings m ON m.path = c.meeting_path
                 WHERE c.id = ?1",
            )
            .map_err(db_err)?;
        for (sim, id) in scored {
            let Some(mut item) = chunk_by_id(&mut stmt, id)? else {
                continue;
            };
            item.vector_score = Some(sim);
            item.score = sim;
            out.push(item);
        }
    }
    tx.commit().map_err(db_err)?;
    Ok(out)
}

fn chunk_by_id(
    stmt: &mut rusqlite::Statement<'_>,
    id: i64,
) -> Result<Option<KbSearchResult>, ApiError> {
    let db_err = |_| ApiError::new(500, "kb_db_error", "Ошибка векторного поиска.");
    let mut rows = stmt
        .query_map(params![id], |row| {
            let speakers_json: String = row.get(8)?;
            let speakers: Vec<String> = serde_json::from_str(&speakers_json).unwrap_or_default();
            let turn_start = row.get::<_, i64>(4)?.max(0) as usize;
            let time_start: f64 = row.get(6)?;
            Ok(KbSearchResult {
                id: row.get(0)?,
                file: row.get(1)?,
                title: row.get(2)?,
                date: row.get(3)?,
                turn_start,
                turn_end: row.get::<_, i64>(5)?.max(0) as usize,
                time_start,
                time_end: row.get(7)?,
                matched_turn: turn_start,
                matched_time: time_start,
                speakers,
                text: row.get(9)?,
                bm25_score: 0.0,
                vector_score: None,
                rerank_score: None,
                score: 0.0,
            })
        })
        .map_err(db_err)?;
    let item = rows.next().transpose().map_err(db_err)?;
    Ok(item)
}

pub fn search(input: &KbSearchInput) -> Result<KbSearchResponse, ApiError> {
    search_inner(input, true)
}

fn search_inner(
    input: &KbSearchInput,
    schedule_backfill: bool,
) -> Result<KbSearchResponse, ApiError> {
    if input.query.trim().is_empty() {
        let conn = open_db().ok();
        let total_chunks: i64 = conn
            .as_ref()
            .and_then(|c| {
                c.query_row("SELECT COUNT(*) FROM chunks", [], |r| r.get(0))
                    .ok()
            })
            .unwrap_or(0);
        let vectors_count: i64 = conn
            .as_ref()
            .and_then(|c| {
                c.query_row(
                    "SELECT COUNT(*) FROM chunks WHERE embedding IS NOT NULL",
                    [],
                    |r| r.get(0),
                )
                .ok()
            })
            .unwrap_or(0);
        let vectors_ready = vectors_count > 0 && KbEmbedder::is_available();
        let strategy_used = match input.strategy.as_str() {
            "vector" | "hybrid" if vectors_ready => input.strategy.as_str(),
            _ => "bm25",
        };
        return Ok(KbSearchResponse {
            strategy_used: strategy_used.to_string(),
            vectors_ready,
            total_chunks: total_chunks.max(0) as usize,
            results: Vec::new(),
        });
    }
    let mut conn = open_db()?;
    let (_, total_chunks, changed) = sync_index_with_conn(&mut conn, false, false, false)?;
    if schedule_backfill
        && KbEmbedder::is_available()
        && (changed || needs_embedding_backfill(&conn))
    {
        schedule_embedding_backfill();
    }
    let vectors_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM chunks WHERE embedding IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let vectors_ready = vectors_count > 0 && KbEmbedder::is_available();
    let mut strategy_used = match input.strategy.as_str() {
        "bm25" => "bm25",
        "vector" if vectors_ready => "vector",
        "hybrid" if vectors_ready => "hybrid",
        _ => "bm25",
    }
    .to_string();

    let speaker_filter = input
        .speaker
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let spk_ref = speaker_filter.as_deref();
    let date_from_ref = input
        .date_from
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut results = match strategy_used.as_str() {
        "vector" => match embed_query(&input.query) {
            Some(qv) => query_vector(&conn, &qv, spk_ref, date_from_ref)?,
            None => {
                strategy_used = "bm25".to_string();
                query_bm25(&conn, &input.query, spk_ref, date_from_ref, total_chunks)?
            }
        },
        "hybrid" => {
            let bm25_res = query_bm25(&conn, &input.query, spk_ref, date_from_ref, total_chunks)?;
            let vec_res = match embed_query(&input.query) {
                Some(qv) => query_vector(&conn, &qv, spk_ref, date_from_ref)?,
                None => {
                    strategy_used = "bm25".to_string();
                    Vec::new()
                }
            };
            if vec_res.is_empty() {
                bm25_res
            } else {
                let bm25_ids: Vec<i64> = bm25_res.iter().map(|r| r.id).collect();
                let vec_ids: Vec<i64> = vec_res.iter().map(|r| r.id).collect();
                let fused = rrf_fuse(&bm25_ids, &vec_ids, 60.0);
                let mut merged: HashMap<i64, KbSearchResult> = HashMap::new();
                for item in bm25_res {
                    merged.insert(item.id, item);
                }
                for item in vec_res {
                    if let Some(existing) = merged.get_mut(&item.id) {
                        existing.vector_score = item.vector_score;
                    } else {
                        merged.insert(item.id, item);
                    }
                }
                let mut combined: Vec<KbSearchResult> = merged
                    .into_values()
                    .map(|mut item| {
                        item.score = fused.get(&item.id).copied().unwrap_or(0.0);
                        item
                    })
                    .collect();
                combined.sort_by(|a, b| b.score.total_cmp(&a.score));
                combined
            }
        }
        _ => query_bm25(&conn, &input.query, spk_ref, date_from_ref, total_chunks)?,
    };
    results.truncate(48);

    if input.strategy != "bm25" && super::backend::fake_mode().is_none() && !results.is_empty() {
        let mut scorer = build_pair_scorer("sidecar");
        if scorer.is_neural() {
            let pairs: Vec<(&str, &str)> = results
                .iter()
                .map(|r| (input.query.as_str(), r.text.as_str()))
                .collect();
            if let Ok(scores) = scorer.score_pairs(&pairs) {
                if scores.len() == results.len() {
                    let min_s = scores.iter().copied().fold(f32::INFINITY, f32::min);
                    let max_s = scores.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                    let span = max_s - min_s;
                    for (item, sc) in results.iter_mut().zip(scores) {
                        let rr = if span > 0.25 {
                            ((sc - min_s) / span).clamp(0.0, 1.0)
                        } else {
                            1.0 / (1.0 + (-sc).exp())
                        };
                        item.rerank_score = Some(rr);
                        item.score = 0.65 * rr + 0.35 * item.score;
                    }
                    results.sort_by(|a, b| b.score.total_cmp(&a.score));
                }
            }
        }
    }

    let limit = input.limit.clamp(1, 30);
    results = diversify_by_meeting(results, limit, 2);
    refine_matched_turns(&mut results, &input.query, spk_ref);

    Ok(KbSearchResponse {
        strategy_used,
        vectors_ready,
        total_chunks,
        results,
    })
}

/// Уточняет конкретную реплику внутри диалогового окна (`turn_start..=turn_end`),
/// чтобы клик из «Базы знаний» вёл точно на совпавшую фразу, а не на начало чанка.
fn refine_matched_turns(results: &mut [KbSearchResult], query: &str, speaker_filter: Option<&str>) {
    if results.is_empty() {
        return;
    }
    let query_stems = mr_summarize::text::stem_set(query);
    let query_words: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|w| w.chars().count() >= 3)
        .collect();
    let mut cache: HashMap<String, Option<Transcript>> = HashMap::new();

    for item in results.iter_mut() {
        if item.turn_start == 0
            && item.turn_end == 0
            && item.time_end == 0.0
            && item.text.starts_with(SUMMARY_CHUNK_HEADER)
        {
            continue;
        }
        let transcript = cache.entry(item.file.clone()).or_insert_with(|| {
            let paths = super::store::resolve(&item.file).ok()?;
            let raw = std::fs::read_to_string(&paths.transcript).ok()?;
            Transcript::from_json(&raw).ok()
        });
        let Some(transcript) = transcript.as_ref() else {
            continue;
        };
        if transcript.utterances.is_empty() {
            continue;
        }
        let from = item.turn_start.min(transcript.utterances.len() - 1);
        let to = item.turn_end.min(transcript.utterances.len() - 1);
        let mut best_idx = from;
        let mut best_score = 0usize;
        for idx in from..=to {
            let u = &transcript.utterances[idx];
            if u.text.trim().is_empty() {
                continue;
            }
            let spk_match = speaker_filter.is_some_and(|f| u.speaker.trim().to_lowercase() == f);
            let lower = u.text.to_lowercase();
            let stem_hits = if query_stems.is_empty() {
                0
            } else {
                let ts = mr_summarize::text::stem_set(&u.text);
                query_stems.intersection(&ts).count()
            };
            let word_hits = query_words
                .iter()
                .filter(|w| lower.contains(w.as_str()))
                .count();
            let score = stem_hits * 3 + word_hits * 2 + usize::from(spk_match);
            if score > best_score {
                best_score = score;
                best_idx = idx;
            }
        }
        if best_score > 0 {
            item.matched_turn = best_idx;
            item.matched_time = transcript.utterances[best_idx].start;
        }
    }
}

fn embed_query(query: &str) -> Option<Vec<f32>> {
    let mut embedder = KbEmbedder::open()?;
    let vec = embedder.embed_query(query).ok();
    drop(embedder);
    vec
}

pub fn prepare_ask(input: KbSearchInput, recording: bool) -> Result<PreparedKbAsk, ApiError> {
    super::ensure_enabled()?;
    if input.query.trim().is_empty() {
        return Err(ApiError::new(400, "empty_question", "Введите вопрос."));
    }
    let (cancel, guard) = acquire_qa_slot(recording)?;
    let (model_path, model_sha, threads) = resolve_qa_model()?;
    Ok(PreparedKbAsk {
        query: input.query,
        strategy: input.strategy,
        speaker: input.speaker,
        date_from: input.date_from,
        limit: input.limit.clamp(1, 24),
        model_path,
        model_sha,
        threads,
        cancel,
        _guard: guard,
    })
}

fn fmt_clock(sec: f64) -> String {
    let total = sec.max(0.0).round() as u64;
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    if h > 0 {
        format!("{h:02}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

pub fn stream_ask(prepared: PreparedKbAsk, mut send: impl FnMut(KbEvent) -> bool) {
    if !send(KbEvent::Stage {
        phase: "retrieve",
        pct: None,
        label: "Ищу фрагменты в архиве встреч…".to_string(),
    }) {
        prepared.cancel.cancel();
        return;
    }

    // Не запускаем фоновую доиндексацию ONNX, пока слот генерации держит llama-server.
    let search_res = match search_inner(
        &KbSearchInput {
            query: prepared.query.clone(),
            strategy: prepared.strategy.clone(),
            speaker: prepared.speaker.clone(),
            date_from: prepared.date_from.clone(),
            limit: prepared.limit,
        },
        false,
    ) {
        Ok(res) => res,
        Err(err) => {
            let _ = send(KbEvent::Error {
                code: err.code,
                error: err.message,
            });
            return;
        }
    };

    if prepared.cancel.is_cancelled() {
        let _ = send(KbEvent::Error {
            code: "cancelled",
            error: "Генерация остановлена.".to_string(),
        });
        return;
    }

    if search_res.results.is_empty() {
        let _ = send(KbEvent::Meta {
            strategy_used: search_res.strategy_used.clone(),
            vectors_ready: search_res.vectors_ready,
            chunks: Vec::new(),
        });
        let _ = send(KbEvent::Done {
            text: "В архиве встреч не найдено релевантных фрагментов по этому запросу.".to_string(),
            cited_chunks: Vec::new(),
        });
        return;
    }

    let mut backend = match QaBackend::open(prepared.model_sha.clone(), prepared.threads) {
        Ok(b) => b,
        Err(msg) => {
            let _ = send(KbEvent::Error {
                code: "runtime_missing",
                error: msg,
            });
            return;
        }
    };
    let n_ctx = backend.effective_n_ctx(config::context_tokens());

    // Динамический отбор: берём до 24 фрагментов в пределах бюджета n_ctx,
    // отсекая слабый хвост по оценке реранкера и относительному скору (минимум 3 оставляем).
    let char_budget = (n_ctx.saturating_sub(1400) as usize)
        .saturating_mul(2)
        .max(4_000);
    let best_score = search_res.results.first().map(|r| r.score).unwrap_or(0.0);
    let min_score = best_score * 0.55;
    let mut used_chars = 0usize;
    let mut used_results = Vec::with_capacity(search_res.results.len());
    for (idx, r) in search_res.results.into_iter().enumerate() {
        if idx >= 3 {
            let rr_ok = r.rerank_score.is_none_or(|rr| rr >= 0.45);
            if !rr_ok || r.score < min_score {
                continue;
            }
        }
        let chunk_chars = r.text.chars().count() + r.title.chars().count() + 80;
        if !used_results.is_empty() && used_chars + chunk_chars > char_budget {
            break;
        }
        used_chars += chunk_chars;
        used_results.push(r);
    }

    if !send(KbEvent::Meta {
        strategy_used: search_res.strategy_used.clone(),
        vectors_ready: search_res.vectors_ready,
        chunks: used_results.clone(),
    }) {
        prepared.cancel.cancel();
        return;
    }

    let refs: Vec<KbChunkRef> = used_results
        .iter()
        .enumerate()
        .map(|(i, r)| KbChunkRef {
            ref_id: i + 1,
            title: r.title.clone(),
            date: r.date.clone(),
            time_label: fmt_clock(r.time_start),
            speakers: r.speakers.clone(),
            text: r.text.clone(),
        })
        .collect();
    let (system, prompt) = build_kb_qa_prompt(&prepared.query, &refs);

    let sidecar_loaded =
        sidecar::loaded_model_sha().as_deref() == Some(prepared.model_sha.as_str());
    let init_stage = if sidecar_loaded {
        KbEvent::Stage {
            phase: "prefill",
            pct: Some(5),
            label: "Читаю найденные фрагменты…".to_string(),
        }
    } else {
        KbEvent::Stage {
            phase: "load",
            pct: None,
            label: "Загружаю локальную модель…".to_string(),
        }
    };
    if !send(init_stage) {
        prepared.cancel.cancel();
        return;
    }

    let req = GenerateRequest {
        model_path: prepared.model_path,
        system,
        prompt,
        max_tokens: 512,
        temperature: 0.2,
        top_p: 0.9,
        repeat_penalty: 1.15,
        presence_penalty: Some(0.4),
        seed: 42,
        n_ctx,
        threads: prepared.threads,
        stop: vec!["<|im_end|>".to_string(), "<end_of_turn>".to_string()],
        grammar: None,
    };

    let mut on_event = |ev: stream::StreamEvent| match ev {
        stream::StreamEvent::Stage { pct, label } => send(KbEvent::Stage {
            phase: "prefill",
            pct: Some(pct),
            label,
        }),
        stream::StreamEvent::Delta(text) => send(KbEvent::Delta(text)),
        stream::StreamEvent::Error { code, error } => send(KbEvent::Error { code, error }),
    };
    if let Some(text) = stream::generate(&mut backend, &req, &prepared.cancel, &mut on_event) {
        let cited_chunks: Vec<usize> = extract_citations(&text, used_results.len() + 1)
            .into_iter()
            .filter(|&i| i >= 1)
            .collect();
        let clean = strip_citation_markers(&text);
        let _ = send(KbEvent::Done {
            text: clean,
            cited_chunks,
        });
    }
    backend.shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;
    use mr_summarize::artifact::SCHEMA;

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
}
