//! Разрешения macOS: проверяем значения, а не наличие подстрок — `<false/>` в
//! Entitlements и пустое описание доступа дают отказ TCC и реджект нотаризации.

/// Сравнение по значению, а не по подстроке: `<false/>` содержит тот же ключ.
fn plist_value<'a>(plist: &'a str, key: &str) -> Option<&'a str> {
    let marker = format!("<key>{key}</key>");
    let rest = plist.split_once(&marker)?.1;
    let rest = rest.trim_start();
    let (open, close) = if rest.starts_with("<string>") {
        ("<string>", "</string>")
    } else if rest.starts_with("<true/>") {
        return Some("true");
    } else if rest.starts_with("<false/>") {
        return Some("false");
    } else {
        return None;
    };
    let value = rest.strip_prefix(open)?;
    let (value, _) = value.split_once(close)?;
    Some(value)
}

/// `<dict>`/`<array>` в plist обязаны быть закрыты — иначе файл не читается.
fn plist_balanced(plist: &str) -> bool {
    for tag in ["dict", "array"] {
        let open = plist.matches(&format!("<{tag}>")).count();
        let close = plist.matches(&format!("</{tag}>")).count();
        if open != close {
            return false;
        }
    }
    true
}

#[test]
fn info_plist_declares_microphone_and_screen_capture() {
    let plist = include_str!("../Info.plist");
    assert!(plist_balanced(plist), "Info.plist: незакрытые dict/array");
    for key in [
        "NSMicrophoneUsageDescription",
        "NSScreenCaptureUsageDescription",
    ] {
        let value = plist_value(plist, key).unwrap_or_default();
        assert!(
            value.trim().chars().count() > 10,
            "{key}: пустое описание доступа"
        );
    }
}

#[test]
fn tauri_config_targets_13_4_with_entitlements() {
    let conf: serde_json::Value =
        serde_json::from_str(include_str!("../tauri.conf.json")).expect("tauri.conf.json: JSON");
    let minimum = conf
        .pointer("/bundle/macOS/minimumSystemVersion")
        .and_then(serde_json::Value::as_str);
    assert_eq!(minimum, Some("13.4"), "minimumSystemVersion");
    let entitlements = conf
        .pointer("/bundle/macOS/entitlements")
        .and_then(serde_json::Value::as_str);
    assert_eq!(entitlements, Some("Entitlements.plist"), "entitlements");
}

#[test]
fn entitlements_grant_audio_input() {
    let entitlements = include_str!("../Entitlements.plist");
    assert!(
        plist_balanced(entitlements),
        "Entitlements.plist: битый plist"
    );
    assert_eq!(
        plist_value(entitlements, "com.apple.security.device.audio-input"),
        Some("true"),
        "без audio-input macOS не даст микрофон"
    );
}
