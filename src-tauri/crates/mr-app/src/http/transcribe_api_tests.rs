use super::*;
use std::io::Write;
use std::time::{Duration, Instant};

struct BrokenWriter;
impl Write for BrokenWriter {
    fn write(&mut self, _buf: &[u8]) -> std::io::Result<usize> {
        Err(std::io::Error::from(std::io::ErrorKind::BrokenPipe))
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn sse_keepalive_emits_comment_and_stops_on_broken_pipe() {
    let mut out = Vec::new();
    let t0 = Instant::now();
    let mut last = t0;
    assert!(flush_sse_frame(
        &mut out,
        b"",
        &mut last,
        t0 + Duration::from_secs(2),
        SSE_KEEPALIVE_INTERVAL,
    ));
    assert!(out.is_empty());

    assert!(flush_sse_frame(
        &mut out,
        b"",
        &mut last,
        t0 + Duration::from_secs(5),
        SSE_KEEPALIVE_INTERVAL,
    ));
    assert_eq!(out, b":\n\n");

    let mut broken = BrokenWriter;
    let mut broken_last = t0;
    assert!(!flush_sse_frame(
        &mut broken,
        b"",
        &mut broken_last,
        t0 + Duration::from_secs(5),
        SSE_KEEPALIVE_INTERVAL,
    ));
}
