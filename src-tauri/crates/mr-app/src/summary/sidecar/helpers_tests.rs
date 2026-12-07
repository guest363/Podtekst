use super::*;

#[test]
fn args_contain_pinned_flags() {
    let args = build_args(
        Path::new("/models/q.gguf"),
        8123,
        Path::new("/data/key"),
        6,
        10,
        8192,
        GpuArgs {
            layers: 0,
            device: None,
            integrated: None,
        },
    );
    for flag in [
        "--jinja",
        "--no-webui",
        "--reasoning",
        "off",
        "--api-key-file",
        "--log-disable",
        "--n-gpu-layers",
        "0",
        "--parallel",
        "1",
        "--ctx-size",
        "8192",
        "-b",
        "2048",
        "-ub",
        "512",
        "--threads",
        "6",
        "--threads-batch",
        "10",
        "--flash-attn",
        "on",
        "--cache-type-k",
        "q8_0",
        "--cache-type-v",
        "q8_0",
    ] {
        assert!(args.iter().any(|a| a == flag), "нет {flag}");
    }
    assert!(!args.iter().any(|a| a == "--kv-unified"));
    assert!(!args.iter().any(|a| a == "--mlock"));
    for flag in ["--temp", "--top-k", "--top-p", "--repeat-penalty", "--seed"] {
        assert!(
            !args.iter().any(|a| a == flag),
            "sampling задаётся в запросе, а не флагами: {flag}"
        );
    }
    let ngl = args
        .iter()
        .position(|a| a == "--n-gpu-layers")
        .expect("нет --n-gpu-layers");
    assert_eq!(args[ngl + 1], "0", "GPU-слои обязаны быть выключены");
    let joined = args.join(" ");
    assert!(!joined.contains("Bearer"), "токен не должен быть в argv");
    assert!(!joined.contains("CANARY"));
}

#[test]
fn gpu_args_add_fit_and_layers() {
    let args = build_args(
        Path::new("/models/q.gguf"),
        8123,
        Path::new("/data/key"),
        6,
        12,
        16384,
        GpuArgs {
            layers: 99,
            device: Some(1),
            integrated: Some(false),
        },
    );
    let ngl = args
        .iter()
        .position(|a| a == "--n-gpu-layers")
        .expect("нет --n-gpu-layers");
    assert_eq!(args[ngl + 1], "99");
    assert!(args.windows(2).any(|w| w == ["--fit", "on"]));
    assert!(args.windows(2).any(|w| w == ["--device", "Vulkan1"]));
    assert!(args.windows(2).any(|w| w == ["--parallel", "2"]));
    assert!(args.iter().any(|a| a == "--kv-unified"));
    assert!(args.windows(2).any(|w| w == ["-b", "2048"]));
    assert!(args.windows(2).any(|w| w == ["-ub", "512"]));
}

#[test]
fn integrated_gpu_uses_smaller_batch_to_avoid_hangcheck() {
    let igpu = build_args(
        Path::new("/models/q.gguf"),
        8123,
        Path::new("/data/key"),
        6,
        12,
        16384,
        GpuArgs {
            layers: 99,
            device: Some(0),
            integrated: Some(true),
        },
    );
    assert!(igpu.windows(2).any(|w| w == ["-b", "1024"]));
    assert!(igpu.windows(2).any(|w| w == ["-ub", "256"]));

    // На CPU встроенный статус не должен резать батч: работает процессор, а не rcs0.
    let cpu_on_igpu = build_args(
        Path::new("/models/q.gguf"),
        8123,
        Path::new("/data/key"),
        6,
        12,
        16384,
        GpuArgs {
            layers: 0,
            device: None,
            integrated: Some(true),
        },
    );
    assert!(cpu_on_igpu.windows(2).any(|w| w == ["-b", "2048"]));
    assert!(cpu_on_igpu.windows(2).any(|w| w == ["-ub", "512"]));
}

#[test]
fn token_is_256_bit_and_never_repeated() {
    let a = new_token();
    let b = new_token();
    assert_eq!(a.len(), 64);
    assert_ne!(a, b);
}

#[test]
fn sanitize_strips_thinking_and_service_tokens() {
    let text = "preamble  thinkinginternal</think>## Кратко\n<|im_end|>ok";
    let clean = sanitize_output(text);
    assert!(!clean.contains("thinking"));
    assert!(!clean.contains("<|im_end|>"));
    assert!(clean.starts_with("## Кратко"));
}

#[test]
fn sanitize_keeps_english_word_thinking_in_body() {
    let text = "## Brief\n- We are thinking about the launch.\n";
    assert_eq!(sanitize_output(text), text.trim());
}

#[test]
fn sanitize_drops_unclosed_think_block() {
    let text = "<think>internal reasoning cut off by max_tokens";
    assert_eq!(sanitize_output(text), "");
}
