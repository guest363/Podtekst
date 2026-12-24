use super::helpers::api_key_path;
use super::*;

#[test]
fn spawn_failure_removes_token_file() {
    let env = crate::TempDataDir::new("sidecar-guard");
    let dir = env.path();

    let rt = RuntimeInfo {
        exe: dir.join("missing-llama-server"),
        dir: dir.to_path_buf(),
        version: "1".to_string(),
        commit: "test".to_string(),
    };
    let mut backend = SidecarBackend::new(&rt, "sha".to_string(), 2, 0, None, None, None, None);
    let req = GenerateRequest {
        model_path: dir.join("model.gguf"),
        system: String::new(),
        prompt: String::new(),
        max_tokens: 16,
        n_ctx: 8192,
        threads: 2,
        temperature: 0.2,
        top_p: 0.9,
        repeat_penalty: 1.0,
        presence_penalty: None,
        seed: 1,
        stop: vec![],
        grammar: None,
    };
    let err = backend
        .ensure_loaded_once(&req, &CancelToken::new())
        .unwrap_err();
    assert!(matches!(err, BackendError::Load(_)));
    assert!(
        !api_key_path().exists(),
        "токен должен удаляться при сбое spawn"
    );
}
