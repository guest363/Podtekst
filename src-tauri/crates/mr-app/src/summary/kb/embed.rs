use std::sync::atomic::Ordering;

use half::f16;
use rusqlite::{params, Connection};

#[cfg(any(debug_assertions, test))]
use super::super::backend::fake_mode;
#[cfg(feature = "onnx")]
use super::super::catalog::embedder_dir;
use super::super::ApiError;
use super::db::{read_meta, write_embedder_meta};
#[cfg(feature = "onnx")]
use super::scan::file_stamp;
use super::sync::{KB_INDEX_DONE, KB_INDEX_TOTAL, KB_SYNC_LOCK};

pub(super) const F16_BLOB_MAGIC: [u8; 4] = *b"F16\x01";

pub(super) fn encode_vec(v: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(F16_BLOB_MAGIC.len() + v.len() * 2);
    out.extend_from_slice(&F16_BLOB_MAGIC);
    for &x in v {
        out.extend_from_slice(&f16::from_f32(x).to_bits().to_le_bytes());
    }
    out
}

pub(super) fn decode_vec(bytes: &[u8]) -> Option<Vec<f32>> {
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

pub(super) enum KbEmbedder {
    #[cfg(feature = "onnx")]
    Onnx(Box<mr_ml::onnx::TextEmbedder>),
    #[cfg(any(debug_assertions, test))]
    Fake,
}

impl KbEmbedder {
    pub(super) fn is_available() -> bool {
        #[cfg(any(debug_assertions, test))]
        if fake_mode().is_some() {
            return true;
        }
        #[cfg(feature = "onnx")]
        if embedder_dir().is_some() {
            return true;
        }
        false
    }

    pub(super) fn fingerprint() -> Option<String> {
        #[cfg(any(debug_assertions, test))]
        if fake_mode().is_some() {
            return Some("fake:16".to_string());
        }
        #[cfg(feature = "onnx")]
        if let Some((dir, _)) = embedder_dir() {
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
        if fake_mode().is_some() {
            return Some(Self::Fake);
        }
        #[cfg(feature = "onnx")]
        if let Some((dir, _)) = embedder_dir() {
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

pub(super) fn backfill_embeddings(conn: &mut Connection) -> Result<(), ApiError> {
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

pub(super) fn embed_query(query: &str) -> Option<Vec<f32>> {
    let mut embedder = KbEmbedder::open()?;
    let vec = embedder.embed_query(query).ok();
    drop(embedder);
    vec
}
