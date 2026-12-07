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
    let plan = plan_compact(&transcript(&[100, 200, 300]), MAX_CHUNKS);
    assert_eq!(plan.chunks.len(), 1);
    assert!(!plan.truncated);
    assert_eq!(plan.coverage, 1.0);
}

#[test]
fn greedy_respects_target_and_max() {
    let lengths = [9_400, 3_500, 1_000, 6_000, 3_500];
    let plan = plan_compact(&transcript(&lengths), MAX_CHUNKS);
    assert!(plan.chunks.len() > 1);
    for chunk in &plan.chunks {
        assert!(chunk_chars(*chunk, &lengths) <= MAX_CHARS);
    }
    assert_eq!(plan.coverage, 1.0);
}

#[test]
fn more_than_limit_is_truncated_with_exact_coverage() {
    let plan = plan_compact(&transcript(&[TARGET_CHARS; MAX_CHUNKS + 6]), MAX_CHUNKS);
    assert_eq!(plan.chunks.len(), MAX_CHUNKS);
    assert!(plan.truncated);
    assert!(plan.coverage > 0.0 && plan.coverage < 1.0);
}

#[test]
fn empty_transcript_has_no_chunks() {
    let plan = plan_compact(&Transcript::default(), MAX_CHUNKS);
    assert!(plan.is_empty());
    assert_eq!(plan.coverage, 0.0);
}

#[test]
fn splits_on_pause_when_above_soft_target() {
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
    let planned = plan_compact(&paused, MAX_CHUNKS);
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
    for pair in large.chunks.windows(2) {
        assert_eq!(pair[0].end, pair[1].start);
    }
    let small_ctx = plan_for_context(&long, MAX_CHUNKS, 8_192);
    assert!(large.chunks.len() < small_ctx.chunks.len());
}
