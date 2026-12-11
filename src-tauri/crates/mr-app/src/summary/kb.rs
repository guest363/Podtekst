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
        let media_path = MEDIA_EXTS
            .iter()
            .map(|ext| parent.join(format!("{stem}.{ext}")))
            .find(|p| p.is_file())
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

    let indexed_meetings: i64 = conn
        .query_row("SELECT COUNT(*) FROM meetings", [], |r| r.get(0))
        .unwrap_or(0);
    let total_chunks: i64 = conn
        .query_row("SELECT COUNT(*) FROM chunks", [], |r| r.get(0))
        .unwrap_or(0);
    Ok((indexed_meetings as usize, total_chunks as usize))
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
    Ok(json!({
        "indexed_meetings": indexed_meetings as usize,
        "total_meetings": total_meetings,
        "total_chunks": total_chunks as usize,
        "vectors_ready": vectors_count > 0,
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

fn build_fts_query(query: &str) -> Option<String> {
    let mut seen = HashSet::new();
    let mut tokens = Vec::new();
    for part in query.split(|c: char| !c.is_alphanumeric()) {
        let lower = part.to_lowercase();
        if lower.chars().count() < 2 {
            continue;
        }
        if seen.insert(lower.clone()) {
            tokens.push(lower);
            if tokens.len() >= 16 {
                break;
            }
        }
    }
    if tokens.is_empty() {
        return None;
    }
    let expr = tokens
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
    let vectors_ready = vectors_count > 0;
    let strategy_used = match input.strategy.as_str() {
        "bm25" => "bm25",
        "vector" if vectors_ready => "vector",
        "hybrid" if vectors_ready => "hybrid",
        _ => "bm25",
    }
    .to_string();

    let Some(fts_query) = build_fts_query(&input.query) else {
        return Ok(KbSearchResponse {
            strategy_used,
            vectors_ready,
            total_chunks,
            results: Vec::new(),
        });
    };

    let speaker_filter = input
        .speaker
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let effective_fts = match speaker_filter.as_deref().and_then(build_fts_query) {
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
            Ok((
                KbSearchResult {
                    id: row.get(0)?,
                    file: row.get(1)?,
                    title: row.get(2)?,
                    date: row.get(3)?,
                    turn_start: row.get::<_, i64>(4)?.max(0) as usize,
                    turn_end: row.get::<_, i64>(5)?.max(0) as usize,
                    time_start: row.get(6)?,
                    time_end: row.get(7)?,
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
        if let Some(ref spk) = speaker_filter {
            let matches_speaker = item
                .0
                .speakers
                .iter()
                .any(|s| s.to_lowercase().contains(spk));
            if !matches_speaker {
                continue;
            }
        }
        rows_out.push(item);
    }

    let max_raw = rows_out.iter().map(|(_, raw)| *raw).fold(0.0_f64, f64::max);
    let mut results: Vec<KbSearchResult> = rows_out
        .into_iter()
        .take(24)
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
        .collect();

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
                        item.score = 0.65 * rr + 0.35 * item.bm25_score;
                    }
                    results.sort_by(|a, b| b.score.total_cmp(&a.score));
                }
            }
        }
    }

    let limit = input.limit.clamp(1, 24);
    results.truncate(limit);

    Ok(KbSearchResponse {
        strategy_used,
        vectors_ready,
        total_chunks,
        results,
    })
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
