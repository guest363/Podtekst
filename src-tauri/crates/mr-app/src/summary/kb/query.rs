use std::collections::{HashMap, HashSet};

use rusqlite::{params, Connection};

use super::super::ApiError;
use super::embed::decode_vec;
use super::KbSearchResult;

const RRF_WEIGHT_BM25: f32 = 0.35;
const RRF_WEIGHT_VEC: f32 = 0.65;

pub(super) fn dot_product(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() {
        return 0.0;
    }
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

pub(super) fn rrf_fuse(bm25_ids: &[i64], vec_ids: &[i64], k: f32) -> HashMap<i64, f32> {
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

pub(super) fn query_bm25(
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

pub(super) fn query_vector(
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
