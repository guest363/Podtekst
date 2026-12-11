use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::UNIX_EPOCH;

use mr_summarize::qa::{
    build_kb_qa_prompt, chunk_transcript, extract_citations, strip_citation_markers, KbChunkRef,
};
use mr_summarize::Transcript;
use rusqlite::{params, Connection};
use serde::Serialize;
use serde_json::{json, Value};

use super::backend::{BackendError, CancelToken, GenerateRequest};
use super::config;
use super::pipeline::build_pair_scorer;
use super::qa::{acquire_qa_slot, resolve_qa_model, QaBackend, QaSlotGuard};
use super::sidecar;
use super::ApiError;

static KB_SYNC_LOCK: Mutex<()> = Mutex::new(());
static KB_INDEXING: AtomicBool = AtomicBool::new(false);

const MEDIA_EXTS: &[&str] = &[
    "wav", "mp3", "m4a", "ogg", "flac", "aac", "opus", "mp4", "mkv", "mov", "avi", "webm", "m4v",
];

struct IndexingGuard;

impl Drop for IndexingGuard {
    fn drop(&mut self) {
        KB_INDEXING.store(false, Ordering::SeqCst);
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
    pub limit: usize,
}

pub struct PreparedKbAsk {
    query: String,
    strategy: String,
    speaker: Option<String>,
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
         CREATE TABLE IF NOT EXISTS meetings (
             path TEXT PRIMARY KEY,
             mtime_sec INTEGER NOT NULL,
             size_bytes INTEGER NOT NULL,
             title TEXT NOT NULL,
             date TEXT NOT NULL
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
    Ok(conn)
}

struct ScannedMeeting {
    file: String,
    transcript_path: PathBuf,
    mtime_sec: i64,
    size_bytes: i64,
    title: String,
    date: String,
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
            if crate::http::media::inside_save_dir(&path) {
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
        if !crate::http::media::inside_save_dir(&path) {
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
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let size_bytes = meta.len() as i64;
        let date = chrono::DateTime::from_timestamp(mtime_sec, 0)
            .map(|dt| {
                chrono::DateTime::<chrono::Local>::from(dt)
                    .format("%Y-%m-%d %H:%M")
                    .to_string()
            })
            .unwrap_or_default();
        let title = stem.to_string();
        out.push(ScannedMeeting {
            file,
            transcript_path: path,
            mtime_sec,
            size_bytes,
            title,
            date,
        });
    }
}

pub fn sync_index(force: bool) -> Result<(usize, usize), ApiError> {
    let _lock = KB_SYNC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    KB_INDEXING.store(true, Ordering::SeqCst);
    let _guard = IndexingGuard;

    let mut conn = open_db()?;
    let scanned = scan_transcripts();
    let scanned_map: HashMap<&str, &ScannedMeeting> =
        scanned.iter().map(|m| (m.file.as_str(), m)).collect();

    let mut existing: HashMap<String, (i64, i64)> = HashMap::new();
    {
        let mut stmt = conn
            .prepare("SELECT path, mtime_sec, size_bytes FROM meetings")
            .map_err(|_| ApiError::new(500, "kb_db_error", "Ошибка чтения индекса."))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })
            .map_err(|_| ApiError::new(500, "kb_db_error", "Ошибка чтения индекса."))?;
        for row in rows.flatten() {
            existing.insert(row.0, (row.1, row.2));
        }
    }

    let tx = conn
        .transaction()
        .map_err(|_| ApiError::new(500, "kb_db_error", "Ошибка транзакции индекса."))?;
    let db_err = |_| ApiError::new(500, "kb_db_error", "Ошибка записи в индекс базы знаний.");

    for old_path in existing.keys() {
        if !scanned_map.contains_key(old_path.as_str()) {
            tx.execute("DELETE FROM chunks WHERE meeting_path = ?1", [old_path])
                .map_err(db_err)?;
            tx.execute("DELETE FROM meetings WHERE path = ?1", [old_path])
                .map_err(db_err)?;
        }
    }

    for item in &scanned {
        let unchanged = !force
            && existing
                .get(&item.file)
                .is_some_and(|&(m, s)| m == item.mtime_sec && s == item.size_bytes);
        if unchanged {
            continue;
        }
        let Ok(raw) = std::fs::read_to_string(&item.transcript_path) else {
            continue;
        };
        let Ok(transcript) = Transcript::from_json(&raw) else {
            continue;
        };
        let chunks = chunk_transcript(&transcript);
        tx.execute("DELETE FROM chunks WHERE meeting_path = ?1", [&item.file])
            .map_err(db_err)?;
        tx.execute(
            "INSERT INTO meetings(path, mtime_sec, size_bytes, title, date)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(path) DO UPDATE SET
               mtime_sec = excluded.mtime_sec,
               size_bytes = excluded.size_bytes,
               title = excluded.title,
               date = excluded.date",
            params![
                item.file,
                item.mtime_sec,
                item.size_bytes,
                item.title,
                item.date
            ],
        )
        .map_err(db_err)?;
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

    backfill_embeddings(&mut conn)?;

    let indexed_meetings: i64 = conn
        .query_row("SELECT COUNT(*) FROM meetings", [], |r| r.get(0))
        .unwrap_or(0);
    let total_chunks: i64 = conn
        .query_row("SELECT COUNT(*) FROM chunks", [], |r| r.get(0))
        .unwrap_or(0);
    Ok((indexed_meetings as usize, total_chunks as usize))
}

pub(crate) fn encode_vec(v: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 4);
    for &x in v {
        out.extend_from_slice(&x.to_le_bytes());
    }
    out
}

pub(crate) fn decode_vec(bytes: &[u8]) -> Option<Vec<f32>> {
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
        *scores.entry(id).or_insert(0.0) += 1.0 / (k + (rank as f32) + 1.0);
    }
    for (rank, &id) in vec_ids.iter().enumerate() {
        *scores.entry(id).or_insert(0.0) += 1.0 / (k + (rank as f32) + 1.0);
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

    fn embed(&mut self, texts: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        match self {
            #[cfg(feature = "onnx")]
            Self::Onnx(e) => e.embed_texts(texts),
            #[cfg(any(debug_assertions, test))]
            Self::Fake => Ok(texts.iter().map(|t| fake_trigram_embed(t)).collect()),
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

fn backfill_embeddings(conn: &mut Connection) -> Result<(), ApiError> {
    if !KbEmbedder::is_available() {
        return Ok(());
    }
    let pending: Vec<(i64, String)> = {
        let mut stmt = conn
            .prepare("SELECT id, text FROM chunks WHERE embedding IS NULL")
            .map_err(|_| ApiError::new(500, "kb_db_error", "Ошибка чтения чанков для векторов."))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|_| ApiError::new(500, "kb_db_error", "Ошибка чтения чанков для векторов."))?;
        rows.flatten().collect()
    };
    if pending.is_empty() {
        return Ok(());
    }
    let Some(mut embedder) = KbEmbedder::open() else {
        return Ok(());
    };
    let db_err = |_| ApiError::new(500, "kb_db_error", "Ошибка сохранения векторов.");
    for batch in pending.chunks(32) {
        let texts: Vec<&str> = batch.iter().map(|(_, t)| t.as_str()).collect();
        let Ok(vecs) = embedder.embed(&texts) else {
            break;
        };
        let tx = conn.transaction().map_err(db_err)?;
        for ((id, _), vec) in batch.iter().zip(vecs) {
            let blob = encode_vec(&vec);
            tx.execute(
                "UPDATE chunks SET embedding = ?1 WHERE id = ?2",
                params![blob, id],
            )
            .map_err(db_err)?;
        }
        tx.commit().map_err(db_err)?;
    }
    // Освобождаем ONNX-сессию сразу после индексации, чтобы не конкурировать с llama-server за ОЗУ.
    drop(embedder);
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
        "indexing": KB_INDEXING.load(Ordering::SeqCst),
    }))
}

pub fn reindex() -> Result<Value, ApiError> {
    let (indexed_meetings, total_chunks) = sync_index(true)?;
    Ok(json!({
        "indexed_meetings": indexed_meetings,
        "total_chunks": total_chunks,
    }))
}

const KB_STOP_WORDS: &[&str] = &[
    "что",
    "кто",
    "как",
    "где",
    "когда",
    "почему",
    "зачем",
    "какой",
    "какая",
    "какие",
    "каких",
    "это",
    "этот",
    "эта",
    "эти",
    "этом",
    "этой",
    "этих",
    "для",
    "про",
    "при",
    "или",
    "над",
    "под",
    "без",
    "был",
    "была",
    "были",
    "было",
    "быть",
    "будет",
    "есть",
    "нет",
    "да",
    "не",
    "ни",
    "но",
    "за",
    "на",
    "по",
    "из",
    "от",
    "до",
    "во",
    "со",
    "об",
    "обо",
    "делал",
    "делала",
    "делали",
    "делать",
    "сделал",
    "сделала",
    "сделали",
    "сделать",
    "сказал",
    "сказала",
    "сказали",
    "говорил",
    "говорила",
    "говорили",
    "сотрудник",
    "сотрудница",
    "сотрудников",
    "сотрудники",
    "человек",
    "люди",
    "месяц",
    "месяца",
    "месяце",
    "неделю",
    "неделя",
    "недели",
    "неделе",
    "последний",
    "последнюю",
    "последние",
    "сегодня",
    "вчера",
    "встреча",
    "встречи",
    "встрече",
    "встречах",
    "запись",
    "записи",
    "записях",
    "расскажи",
    "покажи",
    "найди",
    "what",
    "who",
    "how",
    "when",
    "where",
    "why",
    "the",
    "and",
    "for",
    "with",
    "this",
    "that",
    "did",
    "does",
    "was",
    "were",
    "about",
    "from",
    "last",
    "month",
    "week",
];

fn stem_fts_token(word: &str) -> String {
    let chars: Vec<char> = word.chars().collect();
    let is_cyr = chars.iter().any(|c| ('а'..='я').contains(c) || *c == 'ё');
    if !is_cyr || chars.len() < 5 {
        return word.to_string();
    }
    // Для русских слов >= 5 букв обрезаем 1–2 символа окончания, чтобы `"элин"*`
    // матчил все падежи («Элина», «Элины», «Элине», «Элину», «Элиной»).
    let cut = if chars.len() >= 7 { 2 } else { 1 };
    chars[..chars.len() - cut].iter().collect()
}

fn build_fts_query(query: &str) -> Option<String> {
    let mut all_tokens = Vec::new();
    let mut content_tokens = Vec::new();
    let mut seen_all = HashSet::new();
    let mut seen_content = HashSet::new();
    for part in query.split(|c: char| !c.is_alphanumeric()) {
        let lower = part.to_lowercase().replace('ё', "е");
        if lower.chars().count() < 2 {
            continue;
        }
        if seen_all.insert(lower.clone()) {
            all_tokens.push(lower.clone());
        }
        if !KB_STOP_WORDS.contains(&lower.as_str()) {
            let stemmed = stem_fts_token(&lower);
            if seen_content.insert(stemmed.clone()) {
                content_tokens.push(stemmed);
                if content_tokens.len() >= 12 {
                    break;
                }
            }
        }
    }
    let chosen = if content_tokens.is_empty() {
        all_tokens
    } else {
        content_tokens
    };
    if chosen.is_empty() {
        return None;
    }
    let expr = chosen
        .into_iter()
        .map(|t| {
            if t.chars().count() >= 3 {
                format!("\"{t}\"*")
            } else {
                format!("\"{t}\"")
            }
        })
        .collect::<Vec<_>>()
        .join(" OR ");
    Some(expr)
}

/// Определяет временное окно из фраз вроде «за месяц» / «за неделю».
fn detect_date_cutoff(query: &str) -> Option<String> {
    let q = query.to_lowercase();
    let days: i64 = if q.contains("за неделю")
        || q.contains("на этой неделе")
        || q.contains("последнюю неделю")
        || q.contains("last week")
    {
        7
    } else if q.contains("за месяц")
        || q.contains("в этом месяце")
        || q.contains("последний месяц")
        || q.contains("last month")
    {
        31
    } else if q.contains("за квартал") || q.contains("за 3 месяца") {
        92
    } else {
        return None;
    };
    let cutoff = chrono::Local::now() - chrono::Duration::days(days);
    Some(cutoff.format("%Y-%m-%d").to_string())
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
) -> Result<Vec<KbSearchResult>, ApiError> {
    let Some(fts_query) = build_fts_query(query) else {
        return Ok(Vec::new());
    };
    let effective_fts = match speaker_filter.and_then(build_fts_query) {
        Some(spk_fts) => format!("({fts_query}) AND speakers_json:({spk_fts})"),
        None => fts_query,
    };
    let sql_limit: i64 = if speaker_filter.is_some() { 128 } else { 64 };

    let mut stmt = conn
        .prepare(
            "SELECT c.id, c.meeting_path, m.title, m.date,
                    c.turn_start, c.turn_end, c.time_start, c.time_end,
                    c.speakers_json, c.text, bm25(chunks_fts) AS rank
             FROM chunks_fts
             JOIN chunks c ON c.id = chunks_fts.rowid
             JOIN meetings m ON m.path = c.meeting_path
             WHERE chunks_fts MATCH ?1
             ORDER BY rank
             LIMIT ?2",
        )
        .map_err(|_| ApiError::new(500, "kb_db_error", "Ошибка поиска в индексе."))?;

    let mut rows_out: Vec<(KbSearchResult, f64)> = Vec::new();
    let iter = stmt
        .query_map(params![&effective_fts, sql_limit], |row| {
            let speakers_json: String = row.get(8)?;
            let speakers: Vec<String> = serde_json::from_str(&speakers_json).unwrap_or_default();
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
                (-rank).max(0.0),
            ))
        })
        .map_err(|_| ApiError::new(500, "kb_db_error", "Ошибка выполнения поиска."))?;

    for item in iter.flatten() {
        if let Some(spk) = speaker_filter {
            if !item
                .0
                .speakers
                .iter()
                .any(|s| s.to_lowercase().contains(spk))
            {
                continue;
            }
        }
        rows_out.push(item);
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
) -> Result<Vec<KbSearchResult>, ApiError> {
    let mut stmt = conn
        .prepare(
            "SELECT c.id, c.meeting_path, m.title, m.date,
                    c.turn_start, c.turn_end, c.time_start, c.time_end,
                    c.speakers_json, c.text, c.embedding
             FROM chunks c
             JOIN meetings m ON m.path = c.meeting_path
             WHERE c.embedding IS NOT NULL",
        )
        .map_err(|_| ApiError::new(500, "kb_db_error", "Ошибка векторного поиска."))?;

    let iter = stmt
        .query_map([], |row| {
            let speakers_json: String = row.get(8)?;
            let speakers: Vec<String> = serde_json::from_str(&speakers_json).unwrap_or_default();
            let blob: Vec<u8> = row.get(10)?;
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
                blob,
            ))
        })
        .map_err(|_| ApiError::new(500, "kb_db_error", "Ошибка векторного поиска."))?;

    let mut out = Vec::new();
    for (mut item, blob) in iter.flatten() {
        if let Some(spk) = speaker_filter {
            if !item.speakers.iter().any(|s| s.to_lowercase().contains(spk)) {
                continue;
            }
        }
        let Some(vec) = decode_vec(&blob) else {
            continue;
        };
        let sim = dot_product(query_vec, &vec).clamp(0.0, 1.0);
        if sim <= 0.0 {
            continue;
        }
        item.vector_score = Some(sim);
        item.score = sim;
        out.push(item);
    }
    out.sort_by(|a, b| b.score.total_cmp(&a.score));
    out.truncate(64);
    Ok(out)
}

pub fn search(input: &KbSearchInput) -> Result<KbSearchResponse, ApiError> {
    let (_, total_chunks) = sync_index(false)?;
    let conn = open_db()?;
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

    if input.query.trim().is_empty() {
        return Ok(KbSearchResponse {
            strategy_used,
            vectors_ready,
            total_chunks,
            results: Vec::new(),
        });
    }

    let speaker_filter = input
        .speaker
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let spk_ref = speaker_filter.as_deref();

    let mut results = match strategy_used.as_str() {
        "vector" => match embed_query(&input.query) {
            Some(qv) => query_vector(&conn, &qv, spk_ref)?,
            None => {
                strategy_used = "bm25".to_string();
                query_bm25(&conn, &input.query, spk_ref)?
            }
        },
        "hybrid" => {
            let bm25_res = query_bm25(&conn, &input.query, spk_ref)?;
            let vec_res = match embed_query(&input.query) {
                Some(qv) => query_vector(&conn, &qv, spk_ref)?,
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
        _ => query_bm25(&conn, &input.query, spk_ref)?,
    };
    results.truncate(24);

    if input.strategy != "bm25" && super::backend::fake_mode().is_none() && !results.is_empty() {
        let mut scorer = build_pair_scorer("sidecar");
        if scorer.is_neural() {
            let pairs: Vec<(&str, &str)> = results
                .iter()
                .map(|r| (input.query.as_str(), r.text.as_str()))
                .collect();
            if let Ok(scores) = scorer.score_pairs(&pairs) {
                if scores.len() == results.len() {
                    for (item, sc) in results.iter_mut().zip(scores) {
                        let rr = sc.clamp(0.0, 1.0);
                        item.rerank_score = Some(rr);
                        item.score = 0.65 * rr + 0.35 * item.score;
                    }
                    results.sort_by(|a, b| b.score.total_cmp(&a.score));
                }
            }
        }
    }

    if let Some(cutoff) = detect_date_cutoff(&input.query) {
        let recent: Vec<KbSearchResult> = results
            .iter()
            .filter(|r| r.date.as_str() >= cutoff.as_str())
            .cloned()
            .collect();
        if !recent.is_empty() {
            results = recent;
        }
    }

    let limit = input.limit.clamp(1, 24);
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
            let spk_match = speaker_filter.is_some_and(|f| u.speaker.to_lowercase().contains(f));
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
    let vec = embedder.embed(&[query]).ok()?.into_iter().next();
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
        limit: input.limit.clamp(1, 10),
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

pub fn stream_ask(prepared: PreparedKbAsk, emit: impl FnMut(KbEvent) -> bool) {
    let emit_cell = std::cell::RefCell::new(emit);
    let send = |ev: KbEvent| (emit_cell.borrow_mut())(ev);

    if !send(KbEvent::Stage {
        phase: "retrieve",
        pct: None,
        label: "Ищу фрагменты в архиве встреч…".to_string(),
    }) {
        prepared.cancel.cancel();
        return;
    }

    let search_res = match search(&KbSearchInput {
        query: prepared.query.clone(),
        strategy: prepared.strategy.clone(),
        speaker: prepared.speaker.clone(),
        limit: prepared.limit,
    }) {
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

    if !send(KbEvent::Meta {
        strategy_used: search_res.strategy_used.clone(),
        vectors_ready: search_res.vectors_ready,
        chunks: search_res.results.clone(),
    }) {
        prepared.cancel.cancel();
        return;
    }

    if search_res.results.is_empty() {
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

    let refs: Vec<KbChunkRef> = search_res
        .results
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
        repeat_penalty: 1.08,
        presence_penalty: None,
        seed: 42,
        n_ctx,
        threads: prepared.threads,
        stop: vec!["<|im_end|>".to_string(), "<end_of_turn>".to_string()],
        grammar: None,
    };

    let cancel_prefill = prepared.cancel.clone();
    let mut last_pct: u8 = 0;
    let mut on_prefill = |processed: u64, total: u64| {
        if cancel_prefill.is_cancelled() {
            return;
        }
        let pct = ((processed.saturating_mul(100)) / total.max(1)).min(99) as u8;
        if pct > last_pct {
            last_pct = pct;
            if !send(KbEvent::Stage {
                phase: "prefill",
                pct: Some(pct),
                label: format!("Читаю контекст… {pct}%"),
            }) {
                cancel_prefill.cancel();
            }
        }
    };

    let cancel = prepared.cancel.clone();
    let mut in_think = false;
    let mut think_buf = String::new();
    let mut on_delta = |chunk: &str| {
        if cancel.is_cancelled() {
            return;
        }
        if !in_think && think_buf.is_empty() && chunk.contains("<think>") {
            in_think = true;
        }
        if in_think {
            think_buf.push_str(chunk);
            if let Some((_, rest)) = think_buf.split_once("</think>") {
                let tail = rest.trim_start().to_string();
                in_think = false;
                think_buf.clear();
                if !tail.is_empty() && !send(KbEvent::Delta(tail)) {
                    cancel.cancel();
                }
            }
            return;
        }
        if !send(KbEvent::Delta(chunk.to_string())) {
            cancel.cancel();
        }
    };

    match backend.generate_streaming(&req, &prepared.cancel, &mut on_prefill, &mut on_delta) {
        Ok(text) => {
            let cited_chunks: Vec<usize> = extract_citations(&text, search_res.results.len() + 1)
                .into_iter()
                .filter(|&i| i >= 1)
                .collect();
            let clean = strip_citation_markers(&text);
            let _ = send(KbEvent::Done {
                text: clean,
                cited_chunks,
            });
        }
        Err(BackendError::Cancelled) => {
            sidecar::kill_current();
            let _ = send(KbEvent::Error {
                code: "cancelled",
                error: "Генерация остановлена.".to_string(),
            });
        }
        Err(BackendError::Oom) => {
            let _ = send(KbEvent::Error {
                code: "low_memory",
                error: "Не хватило памяти для ответа модели.".to_string(),
            });
        }
        Err(err) => {
            let _ = send(KbEvent::Error {
                code: "model_error",
                error: format!("Не удалось получить ответ модели ({err:?})."),
            });
        }
    }
    backend.shutdown();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_decode_and_dot_product_roundtrip() {
        let a = vec![0.6_f32, 0.8];
        let b = vec![0.8_f32, 0.6];
        let bytes = encode_vec(&a);
        assert_eq!(decode_vec(&bytes), Some(a.clone()));
        assert_eq!(decode_vec(&[]), None);
        assert_eq!(decode_vec(&[1, 2, 3]), None);
        assert!((dot_product(&a, &b) - 0.96).abs() < 1e-6);
        assert_eq!(dot_product(&a, &[1.0]), 0.0);
    }

    #[test]
    fn rrf_fuse_ranks_shared_hits_highest() {
        let scores = rrf_fuse(&[10, 20, 30], &[20, 40, 10], 60.0);
        let s10 = scores[&10];
        let s20 = scores[&20];
        let s30 = scores[&30];
        let s40 = scores[&40];
        assert!((s20 - 1.0).abs() < 1e-6);
        assert!(s10 > s30 && s10 > s40);
        assert!(s20 >= s10);
    }
}
