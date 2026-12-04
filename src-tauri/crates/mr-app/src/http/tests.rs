use super::*;

#[test]
fn active_recording_compares_canonical_paths() {
    let dir = std::env::temp_dir().join(format!("mr-active-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("take.wav");
    std::fs::write(&file, b"wav").unwrap();
    let mut recording = crate::recording::RecordingState::default();
    recording.is_recording = true;
    recording.current_file = Some(file.to_string_lossy().into_owned());
    let state = Arc::new(Mutex::new(recording));

    assert!(active_recording_path(&state, &file.to_string_lossy()));
    // Эквивалентная запись пути не должна обходить защиту активной записи.
    let dotted = dir.join(".").join("take.wav");
    assert!(active_recording_path(&state, &dotted.to_string_lossy()));
    let other = dir.join("other.wav");
    assert!(!active_recording_path(&state, &other.to_string_lossy()));

    state.lock().unwrap_or_else(|e| e.into_inner()).is_recording = false;
    assert!(!active_recording_path(&state, &file.to_string_lossy()));
    let _ = std::fs::remove_dir_all(&dir);
}
