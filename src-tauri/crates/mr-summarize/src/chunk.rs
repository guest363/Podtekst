use std::collections::BTreeSet;

use crate::text::{Transcript, Utterance};

// Базовые пороги привязаны к 16K-контексту: 9.5K символов ≈ 3.3K токенов речи,
// что держит чанк в быстром режиме префилла и снижает число повторов границ.
pub const TARGET_CHARS: usize = 9_500;
const SOFT_TARGET_CHARS: usize = 7_800;
const PAUSE_SPLIT_SEC: f64 = 2.0;
pub const MIN_CHARS: usize = 3_000;
pub const MAX_CHARS: usize = 11_500;
// 48 чанков по ~7.5K покрывают ~360K символов (свыше 3 часов речи) без обрезки.
pub const MAX_CHUNKS: usize = 48;
pub const MAX_OVERLAP_CHARS: usize = 600;
const MAX_OVERLAP_TURNS: usize = 6;

#[derive(Debug, Clone, Copy)]
struct Limits {
    target_chars: usize,
    soft_target_chars: usize,
    min_chars: usize,
    max_chars: usize,
}

impl Limits {
    const BASELINE: Self = Self {
        target_chars: TARGET_CHARS,
        soft_target_chars: SOFT_TARGET_CHARS,
        min_chars: MIN_CHARS,
        max_chars: MAX_CHARS,
    };

    fn for_context(context_tokens: usize) -> Self {
        if context_tokens >= 16_384 {
            Self {
                target_chars: 16_800,
                soft_target_chars: 14_500,
                min_chars: MIN_CHARS,
                max_chars: 19_500,
            }
        } else {
            Self::BASELINE
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chunk {
    /// Полуинтервал `[start, end)` по индексам реплик.
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChunkPlan {
    pub chunks: Vec<Chunk>,
    pub truncated: bool,
    pub coverage: f64,
}

impl ChunkPlan {
    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }
}

pub fn plan(transcript: &Transcript, max_chunks: usize) -> ChunkPlan {
    plan_with_limits(transcript, max_chunks, Limits::BASELINE, true)
}

/// Базовые лимиты без перекрытий: та же нарезка, что и при малом контексте.
pub fn plan_compact(transcript: &Transcript, max_chunks: usize) -> ChunkPlan {
    plan_with_limits(transcript, max_chunks, Limits::BASELINE, false)
}

pub fn plan_for_context(
    transcript: &Transcript,
    max_chunks: usize,
    context_tokens: usize,
) -> ChunkPlan {
    // Stage 1 уже добавляет read-only контекст до чанка, поэтому перекрытие диапазонов давало бы дубли.
    plan_with_limits(
        transcript,
        max_chunks,
        Limits::for_context(context_tokens),
        false,
    )
}

fn plan_with_limits(
    transcript: &Transcript,
    max_chunks: usize,
    limits: Limits,
    overlap: bool,
) -> ChunkPlan {
    let texts: Vec<&str> = transcript
        .utterances
        .iter()
        .map(|u| u.text.trim())
        .collect();
    let chars: Vec<usize> = texts.iter().map(|t| t.chars().count()).collect();
    let total: usize = chars.iter().sum();
    if total == 0 {
        return ChunkPlan {
            chunks: Vec::new(),
            truncated: false,
            coverage: 0.0,
        };
    }

    let mut chunks = greedy(&transcript.utterances, &chars, limits);
    merge_small(&mut chunks, &chars, limits);
    if chunks.len() > max_chunks {
        merge_to_limit(&mut chunks, &chars, max_chunks, limits.max_chars);
    }
    let truncated = chunks.len() > max_chunks;
    if truncated {
        chunks.truncate(max_chunks);
    }
    let chunks = if overlap {
        with_overlap_max(&chunks, &chars, limits.max_chars)
    } else {
        chunks
    };
    let coverage = coverage(&chunks, &chars, total);
    ChunkPlan {
        chunks,
        truncated,
        coverage,
    }
}

fn greedy(utterances: &[Utterance], chars: &[usize], limits: Limits) -> Vec<Chunk> {
    let mut chunks = Vec::new();
    let mut start = 0usize;
    let mut current = 0usize;
    for (i, len) in chars.iter().enumerate() {
        let pause_break = current >= limits.soft_target_chars
            && i > start
            && utterances[i].start - utterances[i - 1].end >= PAUSE_SPLIT_SEC;
        if current > 0 && (current + len > limits.max_chars || pause_break) {
            chunks.push(Chunk { start, end: i });
            start = i;
            current = 0;
        }
        current += *len;
        if current >= limits.target_chars {
            chunks.push(Chunk { start, end: i + 1 });
            start = i + 1;
            current = 0;
        }
    }
    if start < chars.len() {
        chunks.push(Chunk {
            start,
            end: chars.len(),
        });
    }
    chunks
}

fn chunk_chars(chunk: Chunk, chars: &[usize]) -> usize {
    chars[chunk.start..chunk.end].iter().sum()
}

fn merge_small(chunks: &mut Vec<Chunk>, chars: &[usize], limits: Limits) {
    let mut i = 0;
    while i < chunks.len() && chunks.len() > 1 {
        if chunk_chars(chunks[i], chars) < limits.min_chars {
            if i + 1 < chunks.len()
                && chunk_chars(chunks[i], chars) + chunk_chars(chunks[i + 1], chars)
                    <= limits.max_chars
            {
                chunks[i].end = chunks[i + 1].end;
                chunks.remove(i + 1);
                continue;
            }
            if i > 0
                && chunk_chars(chunks[i - 1], chars) + chunk_chars(chunks[i], chars)
                    <= limits.max_chars
            {
                chunks[i - 1].end = chunks[i].end;
                chunks.remove(i);
                i = i.saturating_sub(1);
                continue;
            }
        }
        i += 1;
    }
}

fn merge_to_limit(chunks: &mut Vec<Chunk>, chars: &[usize], limit: usize, max_chars: usize) {
    while chunks.len() > limit {
        let mut best: Option<(usize, usize)> = None;
        for i in 0..chunks.len() - 1 {
            let combined = chunk_chars(chunks[i], chars) + chunk_chars(chunks[i + 1], chars);
            if combined <= max_chars && best.is_none_or(|(_, size)| combined < size) {
                best = Some((i, combined));
            }
        }
        let Some((i, _)) = best else {
            break;
        };
        chunks[i].end = chunks[i + 1].end;
        chunks.remove(i + 1);
    }
}

fn coverage(chunks: &[Chunk], chars: &[usize], total: usize) -> f64 {
    let unique: BTreeSet<usize> = chunks
        .iter()
        .flat_map(|c| c.start..c.end)
        .filter(|i| *i < chars.len())
        .collect();
    let covered: usize = unique.iter().map(|i| chars[*i]).sum();
    if total == 0 {
        0.0
    } else {
        covered as f64 / total as f64
    }
}

pub fn with_overlap(chunks: &[Chunk], chars: &[usize]) -> Vec<Chunk> {
    with_overlap_max(chunks, chars, MAX_CHARS)
}

fn with_overlap_max(chunks: &[Chunk], chars: &[usize], max_chars: usize) -> Vec<Chunk> {
    let mut out = Vec::with_capacity(chunks.len());
    for (i, chunk) in chunks.iter().enumerate() {
        if i == 0 {
            out.push(*chunk);
            continue;
        }
        let prev = chunks[i - 1];
        let base_chars = chunk_chars(*chunk, chars);
        let mut overlap_start = chunk.start;
        let mut overlap_chars = 0usize;
        let mut turns = 0usize;
        let mut cursor = prev.end;
        while cursor > prev.start && turns < MAX_OVERLAP_TURNS {
            cursor -= 1;
            let Some(&len) = chars.get(cursor) else {
                break;
            };
            if overlap_chars + len > MAX_OVERLAP_CHARS
                || base_chars + overlap_chars + len > max_chars
            {
                break;
            }
            overlap_chars += len;
            overlap_start = cursor;
            turns += 1;
        }
        out.push(Chunk {
            start: overlap_start,
            end: chunk.end,
        });
    }
    out
}

pub fn map_bullets(detail: crate::preset::Detail) -> usize {
    detail.map_bullets()
}

#[cfg(test)]
#[path = "chunk_tests.rs"]
mod tests;
