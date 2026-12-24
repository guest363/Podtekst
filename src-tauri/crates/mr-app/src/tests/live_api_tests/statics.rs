use super::*;

#[test]
fn static_fallback_outside_repo() {
    struct CwdRestore(PathBuf);
    impl Drop for CwdRestore {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.0);
        }
    }
    // Запуск не из корня репо обязан отдавать вшитую статику, а не 404.
    let _guard = TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _cwd = CwdRestore(std::env::current_dir().unwrap());
    std::env::set_current_dir(std::env::temp_dir()).unwrap();
    for (path, prefix, needle) in [
        ("index.html", "text/html", Some(r#"id="app""#)),
        ("css/app.css", "text/css", Some("--bg-canvas")),
        (
            "js/app.js",
            "application/javascript",
            Some("transcript-reload"),
        ),
        ("favicon.svg", "image/svg+xml", Some("<svg")),
        ("icon.png", "image/png", None),
    ] {
        let (kind, body) = static_body(path).unwrap_or_else(|| panic!("fallback {path}"));
        assert!(kind.starts_with(prefix), "{path}: {kind}");
        if let Some(needle) = needle {
            assert!(String::from_utf8_lossy(&body).contains(needle), "{path}");
        } else {
            assert!(!body.is_empty());
        }
    }
    assert!(static_body("nope.txt").is_none());
    assert!(static_body("../main.rs").is_none());
}
