use super::*;

fn event(phase: Phase, done: u32, total: u32) -> BackendEvent {
    BackendEvent {
        phase,
        tokens_done: done,
        tokens_total: total,
    }
}

#[test]
fn generate_after_reduce_moves_tail() {
    let (phase, pct, _, _) =
        stage_progress("reduce", 88, None, None, event(Phase::Generate, 40, 80));
    assert_eq!((phase, pct), ("reduce", 90));
}

#[test]
fn generate_after_verify_moves_tail() {
    let (phase, pct, _, _) =
        stage_progress("verify", 92, None, None, event(Phase::Generate, 40, 80));
    assert_eq!((phase, pct), ("verify", 94));
}

#[test]
fn generate_during_map_keeps_map_and_chunk() {
    let (phase, pct, chunk, chunks) =
        stage_progress("map", 55, Some(2), Some(4), event(Phase::Generate, 40, 80));
    assert_eq!((phase, pct, chunk, chunks), ("map", 55, Some(2), Some(4)));
}

#[test]
fn first_generate_uses_main_scale() {
    let (phase, pct, _, _) =
        stage_progress("prepare", 8, None, None, event(Phase::Generate, 40, 80));
    assert_eq!((phase, pct), ("generate", 50));
}
