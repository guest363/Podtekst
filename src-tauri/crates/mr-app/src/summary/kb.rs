use std::path::PathBuf;
use std::sync::atomic::Ordering;

use serde::Serialize;
use serde_json::{json, Value};

use super::backend::CancelToken;
use super::qa::QaSlotGuard;
use super::ApiError;
use db::open_db;
use embed::KbEmbedder;
use scan::scan_transcripts;
use sync::{sync_index, KB_INDEX_ACTIVE, KB_INDEX_DONE, KB_INDEX_TOTAL};

mod ask;
mod db;
mod embed;
mod query;
mod scan;
mod search;
mod sync;

pub use ask::{prepare_ask, stream_ask};
pub use search::search;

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

#[cfg(test)]
#[path = "kb_tests.rs"]
mod tests;
