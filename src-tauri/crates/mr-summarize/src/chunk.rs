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

    fn for_context(_context_tokens: usize) -> Self {
        // Даже при большом контексте сохраняем 6–10K чанки: крупный чанк ломает
        // фокус модели по длинной встрече и повышает риск зависания iGPU.
        Self::BASELINE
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
    plan_with_limits(transcript, max_chunks, Limits::BASELINE)
}

pub fn plan_for_context(
    transcript: &Transcript,
    max_chunks: usize,
    context_tokens: usize,
) -> ChunkPlan {
    plan_with_limits(transcript, max_chunks, Limits::for_context(context_tokens))
}

fn plan_with_limits(transcript: &Transcript, max_chunks: usize, limits: Limits) -> ChunkPlan {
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
    let chunks = with_overlap_max(&chunks, &chars, limits.max_chars);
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
mod tests {
    use super::*;
    use crate::text::Utterance;

    fn transcript(lengths: &[usize]) -> Transcript {
        Transcript {
            utterances: lengths
                .iter()
                .enumerate()
                .map(|(i, len)| Utterance {
                    start: i as f64,
                    end: i as f64 + 1.0,
                    speaker: "A".into(),
                    text: "я".repeat(*len),
                })
                .collect(),
        }
    }

    #[test]
    fn short_source_is_one_chunk_with_full_coverage() {
        let plan = plan(&transcript(&[100, 200, 300]), MAX_CHUNKS);
        assert_eq!(plan.chunks.len(), 1);
        assert!(!plan.truncated);
        assert_eq!(plan.coverage, 1.0);
    }

    #[test]
    fn greedy_respects_target_and_max() {
        let lengths = [9_400, 3_500, 1_000, 6_000, 3_500];
        let plan = plan(&transcript(&lengths), MAX_CHUNKS);
        assert!(plan.chunks.len() > 1);
        for chunk in &plan.chunks {
            assert!(chunk_chars(*chunk, &lengths) <= MAX_CHARS);
        }
        assert_eq!(plan.coverage, 1.0);
    }

    #[test]
    fn more_than_limit_is_truncated_with_exact_coverage() {
        let plan = plan(&transcript(&[TARGET_CHARS; MAX_CHUNKS + 6]), MAX_CHUNKS);
        assert_eq!(plan.chunks.len(), MAX_CHUNKS);
        assert!(plan.truncated);
        assert!(plan.coverage > 0.0 && plan.coverage < 1.0);
    }

    #[test]
    fn overlap_uses_only_short_previous_utterance() {
        let chunks = [Chunk { start: 0, end: 3 }, Chunk { start: 3, end: 5 }];
        let chars = [700, 700, 200, 700, 700];
        let overlapped = with_overlap(&chunks, &chars);
        assert_eq!(overlapped[1].start, 2);
        let chars_long = [700, 700, 700, 700, 700];
        assert_eq!(with_overlap(&chunks, &chars_long)[1].start, 3);
    }

    #[test]
    fn empty_transcript_has_no_chunks() {
        let plan = plan(&Transcript::default(), MAX_CHUNKS);
        assert!(plan.is_empty());
        assert_eq!(plan.coverage, 0.0);
    }

    #[test]
    fn overlap_carries_multiple_short_dialogue_turns_and_splits_on_pause() {
        let chunks = [Chunk { start: 0, end: 4 }, Chunk { start: 4, end: 6 }];
        let chars = [400, 150, 180, 120, 700, 700];
        let overlapped = with_overlap(&chunks, &chars);
        assert_eq!(overlapped[1].start, 1);

        let paused = Transcript {
            utterances: vec![
                Utterance {
                    start: 0.0,
                    end: 1.0,
                    speaker: "A".into(),
                    text: "я".repeat(8_000),
                },
                Utterance {
                    start: 5.0,
                    end: 6.0,
                    speaker: "B".into(),
                    text: "я".repeat(4_000),
                },
            ],
        };
        let planned = plan(&paused, MAX_CHUNKS);
        assert_eq!(planned.chunks.len(), 2);
        assert_eq!(planned.chunks[0], Chunk { start: 0, end: 1 });
    }

    #[test]
    fn large_context_keeps_bounded_chunks_across_meeting() {
        let long = transcript(&[1_500; 40]);
        let standard = plan_for_context(&long, MAX_CHUNKS, 16_384);
        assert!(standard.chunks.len() > 1);
        let large = plan_for_context(&long, MAX_CHUNKS, 32_768);
        assert_eq!(large.chunks, standard.chunks);
        assert_eq!(large.coverage, 1.0);
    }
}
