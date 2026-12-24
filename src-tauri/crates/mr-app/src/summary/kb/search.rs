use std::collections::HashMap;

use mr_summarize::Transcript;
use rusqlite::Connection;

use super::super::backend::fake_mode;
use super::super::pipeline::build_pair_scorer;
use super::super::store;
use super::super::ApiError;
use super::db::open_db;
use super::embed::{embed_query, KbEmbedder};
use super::query::{query_bm25, query_vector, rrf_fuse};
use super::scan::SUMMARY_CHUNK_HEADER;
use super::sync::{needs_embedding_backfill, schedule_embedding_backfill, sync_index_with_conn};
use super::{KbSearchInput, KbSearchResponse, KbSearchResult};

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

pub fn search(input: &KbSearchInput) -> Result<KbSearchResponse, ApiError> {
    search_inner(input, true)
}

pub(super) fn search_inner(
    input: &KbSearchInput,
    schedule_backfill: bool,
) -> Result<KbSearchResponse, ApiError> {
    if input.query.trim().is_empty() {
        return empty_query_response(input);
    }
    let mut env = SearchEnv::prepare(input, schedule_backfill)?;
    let (speaker_filter, date_from) = normalized_filters(input);
    let spk_ref = speaker_filter.as_deref();
    let date_from_ref = date_from.as_deref();
    let mut results = strategy_candidates(
        &env.conn,
        &input.query,
        spk_ref,
        date_from_ref,
        env.total_chunks,
        &mut env.strategy_used,
    )?;
    results.truncate(48);
    rerank_results(&mut results, &input.query, &input.strategy);
    let limit = input.limit.clamp(1, 30);
    results = diversify_by_meeting(results, limit, 2);
    refine_matched_turns(&mut results, &input.query, spk_ref);

    Ok(KbSearchResponse {
        strategy_used: env.strategy_used,
        vectors_ready: env.vectors_ready,
        total_chunks: env.total_chunks,
        results,
    })
}

fn empty_query_response(input: &KbSearchInput) -> Result<KbSearchResponse, ApiError> {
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
    Ok(KbSearchResponse {
        strategy_used: strategy_used.to_string(),
        vectors_ready,
        total_chunks: total_chunks.max(0) as usize,
        results: Vec::new(),
    })
}

struct SearchEnv {
    conn: Connection,
    total_chunks: usize,
    vectors_ready: bool,
    strategy_used: String,
}

impl SearchEnv {
    fn prepare(input: &KbSearchInput, schedule_backfill: bool) -> Result<Self, ApiError> {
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
        let strategy_used = match input.strategy.as_str() {
            "bm25" => "bm25",
            "vector" if vectors_ready => "vector",
            "hybrid" if vectors_ready => "hybrid",
            _ => "bm25",
        }
        .to_string();
        Ok(Self {
            conn,
            total_chunks,
            vectors_ready,
            strategy_used,
        })
    }
}

fn normalized_filters(input: &KbSearchInput) -> (Option<String>, Option<String>) {
    let speaker_filter = input
        .speaker
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase);
    let date_from_ref = input
        .date_from
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    (speaker_filter, date_from_ref)
}

fn strategy_candidates(
    conn: &Connection,
    query: &str,
    spk_ref: Option<&str>,
    date_from_ref: Option<&str>,
    total_chunks: usize,
    strategy_used: &mut String,
) -> Result<Vec<KbSearchResult>, ApiError> {
    let results = match strategy_used.as_str() {
        "vector" => match embed_query(query) {
            Some(qv) => query_vector(conn, &qv, spk_ref, date_from_ref)?,
            None => {
                *strategy_used = "bm25".to_string();
                query_bm25(conn, query, spk_ref, date_from_ref, total_chunks)?
            }
        },
        "hybrid" => {
            let bm25_res = query_bm25(conn, query, spk_ref, date_from_ref, total_chunks)?;
            let vec_res = match embed_query(query) {
                Some(qv) => query_vector(conn, &qv, spk_ref, date_from_ref)?,
                None => {
                    *strategy_used = "bm25".to_string();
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
        _ => query_bm25(conn, query, spk_ref, date_from_ref, total_chunks)?,
    };
    Ok(results)
}

fn rerank_results(results: &mut [KbSearchResult], query: &str, requested_strategy: &str) {
    if requested_strategy != "bm25" && fake_mode().is_none() && !results.is_empty() {
        let mut scorer = build_pair_scorer("sidecar");
        if scorer.is_neural() {
            let pairs: Vec<(&str, &str)> =
                results.iter().map(|r| (query, r.text.as_str())).collect();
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
            let paths = store::resolve(&item.file).ok()?;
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
