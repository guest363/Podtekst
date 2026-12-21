use super::*;

#[test]
fn device_lines_are_parsed_and_discrete_is_preferred() {
    let text = "Available devices:\n  Vulkan0: Intel(R) Iris(R) Xe Graphics (23859 MiB, 13809 MiB free)\n  Vulkan1: NVIDIA GeForce RTX 4060 (8188 MiB, 7000 MiB free)\n";
    let devices = parse_devices(text);
    assert_eq!(devices.len(), 2);
    assert_eq!(devices[0].index, 0);
    assert_eq!(devices[0].id, "Vulkan0");
    assert_eq!(devices[1].id, "Vulkan1");
    assert_eq!(devices[1].free_mb, 7000);
    assert_eq!(choose_device(&devices).map(|d| d.index), Some(1));
    assert_eq!(
        choose_device(&parse_devices("Available devices:\n  (none)\n")),
        None
    );
    assert!(devices[0].integrated.is_none());
    assert!(devices[1].integrated.is_none());

    let cuda_text =
        "Available devices:\n  CUDA0: NVIDIA GeForce RTX 3080 (10239 MiB, 8900 MiB free)\n";
    let cuda_devices = parse_devices(cuda_text);
    assert_eq!(cuda_devices.len(), 1);
    assert_eq!(cuda_devices[0].id, "CUDA0");
    assert_eq!(cuda_devices[0].integrated, Some(false));
    assert_eq!(
        choose_device(&cuda_devices).map(|d| d.id.as_str()),
        Some("CUDA0")
    );
}

#[test]
fn pack_state_compat_preserves_integrated_flag() {
    let legacy: PackState = serde_json::from_str(
        r#"{"build":"b1","commit":"c1","version":"v1","backend":"vulkan","device":"GPU","installed_at":"2026-01-01T00:00:00Z"}"#,
    )
    .unwrap();
    assert_eq!(legacy.integrated, None);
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

fn temp_dir(tag: &str) -> std::path::PathBuf {
    let base = std::env::temp_dir().join(format!(
        "mr-gpu-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&base).unwrap();
    base
}

fn write_tar_gz(
    path: &std::path::Path,
    build: impl FnOnce(&mut tar::Builder<flate2::write::GzEncoder<std::fs::File>>),
) {
    let file = std::fs::File::create(path).unwrap();
    let mut builder = tar::Builder::new(flate2::write::GzEncoder::new(
        file,
        flate2::Compression::default(),
    ));
    build(&mut builder);
    builder.into_inner().unwrap().finish().unwrap();
}

#[test]
fn tar_extracts_only_the_backend_library() {
    let base = temp_dir("tar");
    let dest = base.join("dest");
    let archive = base.join("pack.tar.gz");
    let payload = b"vulkan-backend";
    write_tar_gz(&archive, |builder| {
        let mut header = tar::Header::new_gnu();
        header.set_size(payload.len() as u64);
        header.set_mode(0o644);
        builder
            .append_data(&mut header, "pkg/libggml-vulkan.so", &payload[..])
            .unwrap();
    });
    let path = archive::extract_library(&archive, "tar.gz", "libggml-vulkan.so", &dest)
        .expect("tar extraction");
    assert_eq!(std::fs::read(path).unwrap(), payload);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn tar_rejects_symlink_and_path_traversal() {
    let base = temp_dir("tar-unsafe");
    let dest = base.join("dest");

    let symlink = base.join("symlink.tar.gz");
    write_tar_gz(&symlink, |builder| {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Symlink);
        header.set_size(0);
        header.set_link_name("pkg/real.so").unwrap();
        header.set_path("pkg/libggml-vulkan.so").unwrap();
        header.set_cksum();
        builder.append(&header, &[][..]).unwrap();
    });
    let err = archive::extract_library(&symlink, "tar.gz", "libggml-vulkan.so", &dest).unwrap_err();
    assert!(err.contains("симлинк"), "{err}");
    assert!(!dest.join("libggml-vulkan.so").exists());
    assert!(!dest.join("libggml-vulkan.so.part").exists());

    let hardlink = base.join("hardlink.tar.gz");
    write_tar_gz(&hardlink, |builder| {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Link);
        header.set_size(0);
        header.set_link_name("pkg/real.so").unwrap();
        header.set_path("pkg/libggml-vulkan.so").unwrap();
        header.set_cksum();
        builder.append(&header, &[][..]).unwrap();
    });
    let err =
        archive::extract_library(&hardlink, "tar.gz", "libggml-vulkan.so", &dest).unwrap_err();
    assert!(err.contains("жёсткая ссылка"), "{err}");
    assert!(!dest.join("libggml-vulkan.so.part").exists());

    let traversal = base.join("traversal.tar.gz");
    write_tar_gz(&traversal, |builder| {
        let mut header = tar::Header::new_gnu();
        let name = b"../libggml-vulkan.so";
        header.as_old_mut().name[..name.len()].copy_from_slice(name);
        header.set_size(4);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append(&header, &b"evil"[..]).unwrap();
    });
    let err =
        archive::extract_library(&traversal, "tar.gz", "libggml-vulkan.so", &dest).unwrap_err();
    assert!(err.contains("нет libggml-vulkan.so"), "{err}");
    assert!(!dest.join("libggml-vulkan.so").exists());
    assert!(!dest.join("libggml-vulkan.so.part").exists());

    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn tar_and_zip_reject_oversized_library() {
    let base = temp_dir("limit");
    let dest = base.join("dest");
    std::fs::create_dir_all(&dest).unwrap();

    let declared = base.join("declared.tar.gz");
    write_tar_gz(&declared, |builder| {
        let mut header = tar::Header::new_gnu();
        header.set_size(archive::MAX_LIBRARY_BYTES + 1);
        header.set_mode(0o644);
        builder
            .append_data(&mut header, "pkg/libggml-vulkan.so", &[][..])
            .unwrap();
    });
    let err =
        archive::extract_library(&declared, "tar.gz", "libggml-vulkan.so", &dest).unwrap_err();
    assert!(err.contains("лимит"), "{err}");
    assert!(!dest.join("libggml-vulkan.so").exists());
    assert!(!dest.join("libggml-vulkan.so.part").exists());

    let streamed = base.join("stream.part");
    let err = archive::copy_limited(&b"12345"[..], &streamed, "lib.so", None, 4).unwrap_err();
    assert!(err.contains("лимит"), "{err}");
    assert!(!streamed.exists());
    archive::copy_limited(&b"1234"[..], &streamed, "lib.so", None, 4).unwrap();
    assert_eq!(std::fs::read(&streamed).unwrap(), b"1234");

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
