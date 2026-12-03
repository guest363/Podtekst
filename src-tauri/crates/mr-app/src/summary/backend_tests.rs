use super::*;

#[test]
fn cancel_token_is_shared() {
    let a = CancelToken::new();
    let b = a.clone();
    assert!(!b.is_cancelled());
    a.cancel();
    assert!(b.is_cancelled());
    assert_eq!(b.check(), Err(BackendError::Cancelled));
}
