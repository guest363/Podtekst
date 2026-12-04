use super::*;

#[test]
fn manifest_matches_runtime_pin() {
    let runtime: serde_json::Value =
        serde_json::from_str(include_str!("../../../summary-runtime-manifest.json")).unwrap();
    assert_eq!(manifest().build, runtime["build"]);
    assert_eq!(manifest().commit, runtime["commit"]);
    assert_eq!(manifest().version, runtime["version"]);
    assert!(!manifest().packs.is_empty());
}

#[test]
fn pack_is_well_formed() {
    for (key, pack) in &manifest().packs {
        assert!(pack
            .url
            .starts_with("https://github.com/ggml-org/llama.cpp/releases/download/"));
        assert_eq!(pack.sha256.len(), 64);
        assert!(pack.sha256.chars().all(|c| c.is_ascii_hexdigit()));
        assert!(pack.compressed_bytes > 0);
        assert!(pack.installed_bytes > 0);
        assert!(matches!(pack.format.as_str(), "tar.gz" | "zip"));
        assert!(!pack.library.is_empty(), "{key}");
        assert!(pack.url.ends_with(&pack.asset));
    }
}

#[test]
fn device_lines_are_parsed_and_discrete_is_preferred() {
    let text = "Available devices:\n  Vulkan0: Intel(R) Iris(R) Xe Graphics (23859 MiB, 13809 MiB free)\n  Vulkan1: NVIDIA GeForce RTX 4060 (8188 MiB, 7000 MiB free)\n";
    let devices = parse_devices(text);
    assert_eq!(devices.len(), 2);
    assert_eq!(devices[0].index, 0);
    assert_eq!(devices[1].free_mb, 7000);
    assert_eq!(choose_device(&devices).map(|d| d.index), Some(1));
    assert_eq!(
        choose_device(&parse_devices("Available devices:\n  (none)\n")),
        None
    );
    assert!(devices[0].integrated.is_none());
    assert!(devices[1].integrated.is_none());
}

#[test]
fn pack_state_compat_preserves_integrated_flag() {
    let legacy: PackState = serde_json::from_str(
        r#"{"build":"b1","commit":"c1","version":"v1","backend":"vulkan","device":"GPU","installed_at":"2026-01-01T00:00:00Z"}"#,
    )
    .unwrap();
    assert_eq!(legacy.integrated, None);

    let modern = PackState {
        build: "b1".into(),
        commit: "c1".into(),
        version: "v1".into(),
        backend: "vulkan".into(),
        device: Some("GPU".into()),
        integrated: Some(true),
        installed_at: "2026-01-01T00:00:00Z".into(),
    };
    let decoded: PackState =
        serde_json::from_str(&serde_json::to_string(&modern).unwrap()).unwrap();
    assert_eq!(decoded.integrated, Some(true));
}

#[test]
fn vulkan_device_type_outranks_free_memory() {
    let text = "\
0.00.048.797 D ggml_vulkan: Found 2 Vulkan devices:
0.00.049.149 D ggml_vulkan: 0 = NVIDIA GeForce RTX 4060 (NVIDIA proprietary driver) | uma: 0 | rebar: 1 | fp16: 1
0.00.049.150 D ggml_vulkan: 1 = AMD Radeon(TM) Graphics (AMD proprietary driver) | uma: 1 | rebar: 1 | fp16: 1
Available devices:
  Vulkan0: NVIDIA GeForce RTX 4060 (7956 MiB, 7188 MiB free)
  Vulkan1: AMD Radeon(TM) Graphics (16200 MiB, 15390 MiB free)
";
    let devices = parse_devices(text);
    assert_eq!(devices[0].integrated, Some(false));
    assert_eq!(devices[1].integrated, Some(true));
    assert_eq!(choose_device(&devices).map(|d| d.index), Some(0));
    assert_eq!(choose_device(&devices[1..]).map(|d| d.index), Some(1));
}

#[test]
fn generic_radeon_name_is_not_discrete_without_type() {
    for name in [
        "AMD Radeon(TM) Graphics",
        "AMD Radeon Graphics (RADV RENOIR)",
    ] {
        let text = format!(
            "Available devices:\n  Vulkan0: NVIDIA GeForce RTX 4060 (7956 MiB, 7188 MiB free)\n  Vulkan1: {name} (16200 MiB, 15390 MiB free)\n"
        );
        let devices = parse_devices(&text);
        assert_eq!(choose_device(&devices).map(|d| d.index), Some(0), "{name}");
    }
}

#[test]
fn unsafe_archive_entries_are_rejected() {
    assert!(!archive::safe_entry("../evil"));
    assert!(!archive::safe_entry("/etc/passwd"));
    assert!(!archive::safe_entry("-rf"));
    assert!(archive::safe_entry("llama-b12182/libggml-vulkan.so"));
}

#[cfg(unix)]
#[test]
fn tar_extracts_only_the_backend_library() {
    let base = std::env::temp_dir().join(format!(
        "mr-gpu-tar-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let src = base.join("src/pkg");
    let dest = base.join("dest");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("libggml-vulkan.so"), b"vulkan-backend").unwrap();
    let archive = base.join("pack.tar.gz");
    let status = std::process::Command::new("tar")
        .args(["-czf"])
        .arg(&archive)
        .arg("-C")
        .arg(base.join("src"))
        .arg("pkg")
        .status()
        .unwrap();
    assert!(status.success());
    let path = archive::extract_library(&archive, "tar.gz", "libggml-vulkan.so", &dest)
        .expect("tar extraction");
    assert_eq!(std::fs::read(path).unwrap(), b"vulkan-backend");
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn zip_extracts_only_the_backend_library() {
    use std::io::Write;
    let base = std::env::temp_dir().join(format!(
        "mr-gpu-zip-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&base).unwrap();
    let archive = base.join("pack.zip");
    let file = std::fs::File::create(&archive).unwrap();
    let mut zip = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    zip.start_file("pkg/ggml-vulkan.dll", options).unwrap();
    zip.write_all(b"vulkan-backend").unwrap();
    zip.finish().unwrap();
    let dest = base.join("dest");
    let path = archive::extract_library(&archive, "zip", "ggml-vulkan.dll", &dest)
        .expect("zip extraction");
    assert_eq!(std::fs::read(path).unwrap(), b"vulkan-backend");
    let _ = std::fs::remove_dir_all(&base);
}
