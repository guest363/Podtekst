use super::*;

fn test_args(
    threads_batch: u32,
    n_ctx: u32,
    layers: u32,
    device: Option<&str>,
    integrated: Option<bool>,
) -> Vec<String> {
    build_args(
        Path::new("/models/q.gguf"),
        8123,
        Path::new("/data/key"),
        6,
        threads_batch,
        n_ctx,
        GpuArgs {
            layers,
            device,
            integrated,
        },
    )
}

#[test]
fn args_contain_pinned_flags() {
    let args = test_args(10, 8192, 0, None, None);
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
    let args = test_args(12, 16384, 99, Some("Vulkan1"), Some(false));
    let ngl = args
        .iter()
        .position(|a| a == "--n-gpu-layers")
        .expect("нет --n-gpu-layers");
    assert_eq!(args[ngl + 1], "auto");
    assert!(args.windows(2).any(|w| w == ["--fit", "on"]));
    assert!(args.windows(2).any(|w| w == ["--device", "Vulkan1"]));
    assert!(args.windows(2).any(|w| w == ["--parallel", "2"]));
    assert!(args.iter().any(|a| a == "--kv-unified"));
    assert!(args.windows(2).any(|w| w == ["-b", "2048"]));
    assert!(args.windows(2).any(|w| w == ["-ub", "512"]));

    let cuda_args = test_args(12, 16384, 99, Some("CUDA0"), Some(false));
    assert!(cuda_args.windows(2).any(|w| w == ["--device", "CUDA0"]));
}

#[test]
fn integrated_gpu_uses_smaller_batch_to_avoid_hangcheck() {
    let igpu = test_args(12, 16384, 99, Some("Vulkan0"), Some(true));
    assert!(igpu.windows(2).any(|w| w == ["-b", "1024"]));
    assert!(igpu.windows(2).any(|w| w == ["-ub", "256"]));

    // На CPU встроенный статус не должен резать батч: работает процессор, а не rcs0.
    let cpu_on_igpu = test_args(12, 16384, 0, None, Some(true));
    assert!(cpu_on_igpu.windows(2).any(|w| w == ["-b", "2048"]));
    assert!(cpu_on_igpu.windows(2).any(|w| w == ["-ub", "512"]));
}

#[test]
fn sanitize_strips_thinking_and_tokens_without_touching_body() {
    for (input, expected) in [
        (
            "preamble  thinkinginternal</think>## Кратко\n<|im_end|>ok",
            "## Кратко\nok",
        ),
        (
            "## Brief\n- We are thinking about the launch.\n",
            "## Brief\n- We are thinking about the launch.",
        ),
        ("<think>internal reasoning cut off by max_tokens", ""),
    ] {
        assert_eq!(sanitize_output(input), expected);
    }
}

#[test]
fn strata_args_enable_gpu_q8_and_disable_thinking() {
    let args = build_strata_args(Path::new("/models/q4.gguf"), 9123, "tok", 32768, true);
    assert_eq!(args.first().map(String::as_str), Some("serve"));
    for pair in [
        ["--ctx", "32768"],
        ["--kv", "q8"],
        ["--addr", "127.0.0.1:9123"],
        ["--parallel", "2"],
        ["--think", "false"],
        ["--reasoning-effort", "none"],
        ["--device", "0"],
    ] {
        assert!(args.windows(2).any(|w| w == pair), "нет {pair:?}");
    }
    assert!(args.iter().any(|a| a == "--gpu"));
    assert!(args.iter().any(|a| a == "--no-webui"));

    let cpu_args = build_strata_args(Path::new("/models/q4.gguf"), 9123, "tok", 32768, false);
    assert!(!cpu_args.iter().any(|a| a == "--gpu"));
    assert!(!cpu_args.iter().any(|a| a == "--device"));

    let args_100k = build_strata_args(Path::new("/models/q4.gguf"), 9123, "tok", 102_400, true);
    assert!(args_100k.windows(2).any(|w| w == ["--ctx", "102400"]));
    assert!(args_100k.windows(2).any(|w| w == ["--kv", "q8"]));
    assert!(args_100k.windows(2).any(|w| w == ["--parallel", "1"]));
}
