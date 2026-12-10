use super::*;

#[test]
fn generate_stage_progress_respects_active_phase() {
    let ev = BackendEvent {
        phase: Phase::Generate,
        tokens_done: 40,
        tokens_total: 80,
    };
    for (phase, pct, chunk, chunks, exp) in [
        ("reduce", 88, None, None, ("reduce", 90, None, None)),
        ("verify", 92, None, None, ("verify", 94, None, None)),
        ("map", 55, Some(2), Some(4), ("map", 55, Some(2), Some(4))),
        ("prepare", 8, None, None, ("generate", 50, None, None)),
    ] {
        assert_eq!(stage_progress(phase, pct, chunk, chunks, ev), exp);
    }
}
