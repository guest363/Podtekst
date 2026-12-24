use super::*;
use mr_packs as packs;
use serde_json::json;

use super::lists::{ensure_person_in_pack, resolve_target_pack};
#[cfg(feature = "onnx")]
use super::transcript_names::rename_speaker_in_files;
use super::voiceprints::{
    prototypes_centroid, remove_prototype, store_voiceprint, PrototypeSample,
};
use crate::config::app_data_dir;
use crate::voiceprints::{l2_normalize, EMBEDDING_DIM, MAX_PROTOTYPES};

fn profile_with(two: bool) -> serde_json::Value {
    let a: Vec<f64> = (0..EMBEDDING_DIM).map(|_| 1.0).collect();
    let b: Vec<f64> = (0..EMBEDDING_DIM).map(|_| 0.5).collect();
    let mut protos = vec![json!({
        "id": "p1", "embedding": a, "duration_sec": 1.0,
        "quality": 1.0, "created_at": "", "snippet_relpath": null,
    })];
    if two {
        protos.push(json!({
            "id": "p2", "embedding": b, "duration_sec": 2.0,
            "quality": 1.0, "created_at": "", "snippet_relpath": null,
        }));
    }
    json!({"name": "Тест-Голос", "embedding": vec![0.1; EMBEDDING_DIM], "samples_count": 2, "prototypes": protos})
}

#[test]
fn remove_prototype_recomputes_centroid_and_handles_last() {
    let mut p = profile_with(true);
    let (sn, empty) = remove_prototype(&mut p, "p1").expect("p1 обязан найтись");
    assert!(sn.is_none() && !empty);
    assert_eq!(p["samples_count"], 1);
    let emb: Vec<f64> = serde_json::from_value(p["embedding"].clone()).unwrap();
    assert_eq!(emb.len(), EMBEDDING_DIM);
    // Остался один прототип из 0.5: центроид — его нормаль, а не старое среднее.
    let norm: f64 = emb.iter().map(|x| x * x).sum::<f64>().sqrt();
    assert!((norm - 1.0).abs() < 1e-9);
    assert!((emb[0] - emb[100]).abs() < 1e-12);

    let mut single = profile_with(false);
    assert!(remove_prototype(&mut single, "p1").expect("p1").1);
    assert!(remove_prototype(&mut single, "nope").is_none());
}

#[test]
fn store_voiceprint_centroid_follows_retained_prototypes() {
    let _env = crate::TempDataDir::new("vp-centroid");
    let name = "Тест-Дрейф";
    for i in 0..15 {
        let mut v = vec![1.0; EMBEDDING_DIM];
        v[i] = 20.0;
        store_voiceprint(
            name,
            Some("default"),
            l2_normalize(&v),
            PrototypeSample {
                start: Some(1.0),
                end: Some(3.0),
                ..Default::default()
            },
        )
        .expect("прототип сохраняется");
    }
    let vp = load_all_voiceprints()
        .into_iter()
        .find(|v| same_name(v["name"].as_str().unwrap_or(""), name))
        .expect("профиль сохранён");
    let protos = vp["prototypes"].as_array().expect("prototypes");
    assert_eq!(protos.len(), MAX_PROTOTYPES);
    assert_eq!(vp["samples_count"], MAX_PROTOTYPES as u64);
    assert!((protos[0]["duration_sec"].as_f64().unwrap() - 2.0).abs() < 1e-9);
    let stored: Vec<f64> = serde_json::from_value(vp["embedding"].clone()).unwrap();
    let (expected, count) = prototypes_centroid(protos);
    assert_eq!(count, MAX_PROTOTYPES);
    for (a, b) in stored.iter().zip(expected.iter()) {
        assert!((a - b).abs() < 1e-12, "центроид не совпал: {a} vs {b}");
    }
}

#[test]
fn snippet_path_never_escapes_pack() {
    let env = crate::TempDataDir::new("snippet-path");
    let dir = env.path();
    std::fs::create_dir_all(dir.join("snippets")).unwrap();
    std::fs::write(dir.join("snippets/a.wav"), b"x").unwrap();
    assert!(packs::safe_snippet_path(dir, "snippets/a.wav").is_some());
    assert!(packs::safe_snippet_path(dir, "../a.wav").is_none());
    assert!(packs::safe_snippet_path(dir, "/etc/passwd").is_none());
}

#[test]
fn voiceprint_outlier_is_rejected() {
    let _env = crate::TempDataDir::new("vp-outlier");
    let name = "Тест-Выброс";
    for i in 0..3 {
        let mut v = vec![0.0; EMBEDDING_DIM];
        v[i] = 1.0;
        store_voiceprint(name, Some("default"), v, PrototypeSample::default())
            .expect("свой прототип");
    }
    let mut alien = vec![0.0; EMBEDDING_DIM];
    alien[100] = 1.0;
    let error = store_voiceprint(name, Some("default"), alien, PrototypeSample::default())
        .expect_err("чужой голос должен быть отклонён");
    assert!(error.contains("другой голос"), "{error}");
    let vp = load_all_voiceprints()
        .into_iter()
        .find(|v| same_name(v["name"].as_str().unwrap_or(""), name))
        .expect("профиль");
    assert_eq!(vp["prototypes"].as_array().map(Vec::len), Some(3));
}

#[test]
fn target_pack_routing_and_people_sync() {
    let env = crate::TempDataDir::new("pack-routing");
    let dir = env.path();

    let custom = packs::create_pack(dir, "Команда Альфа", "").unwrap();
    ensure_person_in_pack("Инженер 1", Some("Разработчик"), &custom.id);

    assert_eq!(resolve_target_pack("Инженер 1", None), custom.id);
    assert_eq!(resolve_target_pack("Новый", None), "default");
    assert_eq!(resolve_target_pack("Новый", Some(&custom.id)), custom.id);
    assert_eq!(
        resolve_target_pack("Новый", Some(&dir.to_string_lossy())),
        "default"
    );
    assert_eq!(resolve_target_pack("Новый", Some("../evil")), "default");

    let custom2 = packs::create_pack(dir, "Команда Бета", "").unwrap();
    assert!(update_people(
        "Инженер 1",
        "Инженер 1 (Старший)",
        Some("Лид"),
        Some(&custom2.id),
        Some(&custom.id),
    ));
    assert_eq!(resolve_target_pack("Инженер 1 (Старший)", None), custom2.id);
    let t1 = std::fs::read_to_string(dir.join("packs").join(&custom.id).join("people.json"))
        .unwrap_or_default();
    assert!(!t1.contains("Инженер 1"));
    let t2 = std::fs::read_to_string(dir.join("packs").join(&custom2.id).join("people.json"))
        .unwrap_or_default();
    assert!(t2.contains("Инженер 1 (Старший)") && t2.contains("Лид"));
}

#[test]
fn remove_person_deletes_voiceprints_and_prevents_resurrection() {
    let env = crate::TempDataDir::new("remove-person");
    let person_name = "Участник 1";
    ensure_person_in_pack(person_name, Some("Спикер"), "default");
    let emb = l2_normalize(
        &(0..EMBEDDING_DIM)
            .map(|i| (i + 1) as f64)
            .collect::<Vec<_>>(),
    );
    store_voiceprint(
        person_name,
        Some("default"),
        emb,
        PrototypeSample::default(),
    )
    .expect("голос сохраняется");
    assert!(load_all_voiceprints()
        .iter()
        .any(|v| same_name(v["name"].as_str().unwrap_or(""), person_name)));
    assert!(remove_person(person_name, None));
    assert!(!load_all_voiceprints()
        .iter()
        .any(|v| same_name(v["name"].as_str().unwrap_or(""), person_name)));
    let text =
        std::fs::read_to_string(env.path().join("packs/default/people.json")).unwrap_or_default();
    assert!(!text.contains(person_name));
}

#[test]
fn remove_person_in_one_pack_keeps_same_name_in_other_pack() {
    let _env = crate::TempDataDir::new("people-scoped-remove");
    let first = packs::create_pack(&app_data_dir(), "Пакет 1", "")
        .unwrap()
        .id;
    let second = packs::create_pack(&app_data_dir(), "Пакет 2", "")
        .unwrap()
        .id;
    let person_name = "Одноимённый участник";
    ensure_person_in_pack(person_name, Some("Участник"), &first);
    ensure_person_in_pack(person_name, Some("Участник"), &second);

    assert!(remove_person(person_name, Some(&first)));

    let root = packs::packs_root_dir(&app_data_dir());
    assert_eq!(
        read_people_list(&root.join(&first).join("people.json"))
            .unwrap_or_default()
            .len(),
        0
    );
    assert_eq!(
        read_people_list(&root.join(&second).join("people.json"))
            .unwrap_or_default()
            .len(),
        1
    );
}

#[test]
fn store_voiceprint_evicts_lowest_quality_prototype() {
    let _env = crate::TempDataDir::new("vp-evict");
    let name = "Тест-Вытеснение";
    for i in 0..10 {
        let mut v = vec![1.0; EMBEDDING_DIM];
        v[i] = 10.0;
        store_voiceprint(
            name,
            Some("default"),
            l2_normalize(&v),
            PrototypeSample {
                start: Some(0.0),
                end: Some(4.0),
                quality: Some(1.0),
                ..Default::default()
            },
        )
        .expect("прототип");
    }
    let mut low = vec![1.0; EMBEDDING_DIM];
    low[10] = 10.0;
    store_voiceprint(
        name,
        Some("default"),
        l2_normalize(&low),
        PrototypeSample {
            start: Some(0.0),
            end: Some(1.0),
            quality: Some(0.3),
            ..Default::default()
        },
    )
    .expect("слабый прототип");

    let vp = load_all_voiceprints()
        .into_iter()
        .find(|v| same_name(v["name"].as_str().unwrap_or(""), name))
        .expect("профиль");
    let protos = vp["prototypes"].as_array().expect("prototypes");
    assert_eq!(protos.len(), MAX_PROTOTYPES);
    assert!(
        protos
            .iter()
            .all(|p| (p["quality"].as_f64().unwrap_or(0.0) - 1.0).abs() < 1e-6),
        "слабый прототип должен быть вытеснен первым"
    );
}

#[test]
fn corrupt_or_foreign_voiceprints_block_save_without_wipe() {
    let env = crate::TempDataDir::new("vp-guard");
    let vp_file = env.path().join("packs/default/voiceprints.json");
    store_voiceprint(
        "Тест-Сохранение",
        Some("default"),
        l2_normalize(&vec![1.0; EMBEDDING_DIM]),
        PrototypeSample {
            start: Some(0.0),
            end: Some(2.0),
            quality: Some(1.0),
            ..Default::default()
        },
    )
    .expect("первый профиль");
    std::fs::write(&vp_file, "{ broken").unwrap();
    let err = store_voiceprint(
        "Тест-Новый",
        Some("default"),
        l2_normalize(&vec![0.5; EMBEDDING_DIM]),
        PrototypeSample::default(),
    )
    .expect_err("битый файл обязан блокировать запись");
    assert!(err.contains("повреждён"), "{err}");
    assert_eq!(std::fs::read_to_string(&vp_file).unwrap(), "{ broken");

    let foreign = json!({
        "version": 3,
        "embedding_space": "other-space",
        "profiles": [{"name": "Старый Голос", "embedding": []}],
    });
    std::fs::write(&vp_file, serde_json::to_string(&foreign).unwrap()).unwrap();
    let err = store_voiceprint(
        "Тест-Новый",
        Some("default"),
        l2_normalize(&vec![0.5; EMBEDDING_DIM]),
        PrototypeSample::default(),
    )
    .expect_err("чужое пространство обязано блокировать запись");
    assert!(err.contains("другой моделью"), "{err}");
    assert!(std::fs::read_to_string(&vp_file)
        .unwrap()
        .contains("Старый Голос"));
}

#[cfg(feature = "onnx")]
#[test]
fn rename_updates_both_cards_and_skips_missing_source() {
    let env = crate::TempDataDir::new("rename");
    let dir = env.path();
    let audio = dir.join("meeting.wav");
    std::fs::write(&audio, b"").unwrap();
    let missing_src = json!({
        "meta": {"speakers": ["А"], "speakers_info": [{"name": "А"}]},
        "utterances": [{"start": 0.0, "end": 1.0, "text": "раз", "speaker": "А", "channel": 0}],
        "stats": {}
    });
    let before = serde_json::to_string_pretty(&missing_src).unwrap();
    std::fs::write(dir.join("meeting.transcript.json"), &before).unwrap();
    assert!(rename_speaker_in_files(&audio, "Б", None).is_none());
    assert_eq!(
        std::fs::read_to_string(dir.join("meeting.transcript.json")).unwrap(),
        before
    );

    let data = json!({
        "meta": {
            "speakers": ["Собеседник 1", "Сергей Золотов"],
            "speakers_info": [
                {"name": "Собеседник 1", "matched": true, "matched_name": "Сергей Золотов"},
                {"name": "Сергей Золотов", "matched": true, "matched_name": "Сергей Золотов"}
            ]
        },
        "utterances": [
            {"start": 0.0, "end": 1.0, "text": "раз", "speaker": "Собеседник 1", "channel": 1},
            {"start": 1.0, "end": 2.0, "text": "два", "speaker": "Сергей Золотов", "channel": 1}
        ],
        "stats": {}
    });
    std::fs::write(
        dir.join("meeting.transcript.json"),
        serde_json::to_string_pretty(&data).unwrap(),
    )
    .unwrap();
    let state = rename_speaker_in_files(&audio, "Сергей Петров", Some("Сергей Золотов"))
        .expect("состояние");
    let speakers: Vec<&str> = state["utterances"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["speaker"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(speakers, vec!["Сергей Петров", "Сергей Петров"]);
    let cards = state["speakers_info"].as_array().unwrap();
    assert_eq!(cards.len(), 1);
    assert_eq!(cards[0]["name"], "Сергей Петров");
    assert_eq!(cards[0]["utterances_count"], 2);
    let md = std::fs::read_to_string(dir.join("meeting.md")).unwrap();
    assert!(
        md.contains("Сергей Петров") && !md.contains("Собеседник 1"),
        "{md}"
    );
}

#[cfg(feature = "onnx")]
#[test]
fn rename_merges_three_unrecognized_into_two_recognized() {
    let env = crate::TempDataDir::new("rename-3-to-2");
    let dir = env.path();
    let audio = dir.join("meeting.wav");
    std::fs::write(&audio, b"").unwrap();
    let data = json!({
        "meta": {
            "speakers": ["Собеседник 1", "Собеседник 2", "Собеседник 3"],
            "speakers_info": [
                {
                    "name": "Собеседник 1",
                    "matched": false,
                    "utterances_count": 1,
                    "total_speech_sec": 2.0,
                    "samples": [{"start": 0.0, "end": 2.0, "dur": 2.0, "text": "фраза один", "channel": 1}]
                },
                {
                    "name": "Собеседник 2",
                    "matched": false,
                    "utterances_count": 1,
                    "total_speech_sec": 3.0,
                    "samples": [
                        {"start": 2.0, "end": 5.0, "dur": 3.0, "text": "фраза два", "channel": 1},
                        {"start": 0.0, "end": 2.0, "dur": 2.0, "text": "фраза один", "channel": 1}
                    ]
                },
                {
                    "name": "Собеседник 3",
                    "matched": false,
                    "utterances_count": 1,
                    "total_speech_sec": 4.0,
                    "samples": [{"start": 5.0, "end": 9.0, "dur": 4.0, "text": "фраза три", "channel": 0}]
                }
            ]
        },
        "utterances": [
            {"start": 0.0, "end": 2.0, "text": "фраза один", "speaker": "Собеседник 1", "channel": 1},
            {"start": 2.0, "end": 5.0, "text": "фраза два", "speaker": "Собеседник 2", "channel": 1},
            {"start": 5.0, "end": 9.0, "text": "фраза три", "speaker": "Собеседник 3", "channel": 0}
        ],
        "stats": {}
    });
    std::fs::write(
        dir.join("meeting.transcript.json"),
        serde_json::to_string_pretty(&data).unwrap(),
    )
    .unwrap();

    let state = rename_speaker_in_files(&audio, "Участник 1", Some("Собеседник 1"))
        .expect("первое переименование");
    assert_eq!(state["speakers_info"].as_array().unwrap().len(), 3);

    let state = rename_speaker_in_files(&audio, "Участник 1", Some("Собеседник 2"))
        .expect("слияние двух кластеров");
    assert_eq!(state["speakers_info"].as_array().unwrap().len(), 2);

    let state = rename_speaker_in_files(&audio, "Участник 2", Some("Собеседник 3"))
        .expect("третий кластер");
    let cards = state["speakers_info"].as_array().unwrap();
    assert_eq!(cards.len(), 2);
    assert!(cards.iter().all(|c| c["matched"] == true));
    assert_eq!(cards[0]["name"], "Участник 1");
    assert_eq!(cards[0]["utterances_count"], 2);
    assert_eq!(cards[0]["total_speech_sec"], 5.0);
    assert_eq!(cards[0]["samples"].as_array().unwrap().len(), 2);
    assert_eq!(cards[1]["name"], "Участник 2");
    assert_eq!(cards[1]["utterances_count"], 1);
    assert_eq!(cards[1]["total_speech_sec"], 4.0);

    let saved: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(dir.join("meeting.transcript.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        saved["meta"]["speakers"],
        json!(["Участник 1", "Участник 2"])
    );
}

#[test]
fn count_unique_speakers_dedupes_and_skips_empty_cards() {
    let dupes = json!({
        "meta": {
            "speakers": ["Участник 1", "Участник 2"],
            "speakers_info": [
                {"name": "Участник 1", "matched": true, "matched_name": "Участник 1", "utterances_count": 2},
                {"name": "Спикер 2", "matched": true, "matched_name": "Участник 1", "utterances_count": 1},
                {"name": "Участник 2", "matched": false, "utterances_count": 1}
            ]
        },
        "utterances": [
            {"start": 0.0, "end": 1.0, "speaker": "Участник 1", "text": "а"}
        ]
    });
    assert_eq!(super::count_unique_speakers(&dupes), 2);

    let with_empty = json!({
        "meta": {
            "speakers_info": [
                {"name": "Участник 1", "utterances_count": 2},
                {"name": "Пустой", "utterances_count": 0},
                {"name": "Участник 2", "utterances_count": 1}
            ]
        },
        "utterances": [
            {"start": 0.0, "end": 1.0, "speaker": "Участник 1", "text": "а"}
        ]
    });
    assert_eq!(super::count_unique_speakers(&with_empty), 2);

    let speakers_only = json!({
        "meta": {"speakers": ["Участник 1", "участник 1", "Участник 2"]},
        "utterances": []
    });
    assert_eq!(super::count_unique_speakers(&speakers_only), 2);

    let utts_only = json!({
        "meta": {},
        "utterances": [
            {"speaker": "Участник 1", "text": "а"},
            {"speaker": "участник 1", "text": "б"},
            {"speaker": "Участник 2", "text": "в"}
        ]
    });
    assert_eq!(super::count_unique_speakers(&utts_only), 2);
}

#[test]
fn failed_move_in_update_people_preserves_person_in_source_pack() {
    let env = crate::TempDataDir::new("move-fail");
    let dir = env.path();
    let p1 = packs::create_pack(dir, "Пакет 1", "").unwrap();
    let p2 = packs::create_pack(dir, "Пакет 2", "").unwrap();
    ensure_person_in_pack("Спикер 1", Some("Участник"), &p1.id);
    // Битый целевой people.json провоцирует сбой move_person_pack.
    std::fs::write(
        dir.join("packs").join(&p2.id).join("people.json"),
        "{not-json",
    )
    .unwrap();
    assert!(!update_people(
        "Спикер 1",
        "Спикер 1",
        None,
        Some(&p2.id),
        Some(&p1.id)
    ));
    assert!(
        std::fs::read_to_string(dir.join("packs").join(&p1.id).join("people.json"))
            .unwrap()
            .contains("Спикер 1")
    );
}

#[test]
fn rename_voiceprint_preserves_foreign_space_and_skips_collision() {
    let env = crate::TempDataDir::new("vp-rename-space");
    let dir = env.path();
    let pack = packs::create_pack(dir, "Пакет 1", "").unwrap();
    let vp_path = dir.join("packs").join(&pack.id).join("voiceprints.json");
    std::fs::write(
        &vp_path,
        serde_json::to_string(&json!({
            "version": 3,
            "embedding_space": "foreign-space-v0",
            "profiles": [
                {"name": "Спикер 1", "embedding": vec![0.1; EMBEDDING_DIM]},
                {"name": "Занято", "embedding": vec![0.2; EMBEDDING_DIM]}
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    assert!(!super::transcript_names::rename_voiceprint_names_scoped(
        "Спикер 1",
        "Занято",
        None
    ));
    assert!(super::transcript_names::rename_voiceprint_names_scoped(
        "Спикер 1",
        "Спикер 2",
        None
    ));
    let saved: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&vp_path).unwrap()).unwrap();
    assert_eq!(saved["embedding_space"], "foreign-space-v0");
    assert!(saved["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["name"] == "Спикер 2"));
}

#[test]
fn store_voiceprint_persists_and_aggregates_f0_median_hz() {
    let _env = crate::TempDataDir::new("vp-f0");
    let mut v1 = vec![0.0; EMBEDDING_DIM];
    v1[0] = 1.0;
    let mut v2 = vec![0.0; EMBEDDING_DIM];
    v2[1] = 1.0;
    store_voiceprint(
        "Спикер-F0",
        Some("default"),
        v1,
        PrototypeSample {
            start: Some(0.0),
            end: Some(2.0),
            f0_median_hz: Some(204.24),
            ..Default::default()
        },
    )
    .expect("первый прототип с F0");
    store_voiceprint(
        "Спикер-F0",
        Some("default"),
        v2,
        PrototypeSample {
            start: Some(2.5),
            end: Some(4.5),
            f0_median_hz: Some(216.04),
            ..Default::default()
        },
    )
    .expect("второй прототип с F0");

    let vp = load_all_voiceprints()
        .into_iter()
        .find(|v| same_name(v["name"].as_str().unwrap_or(""), "Спикер-F0"))
        .expect("профиль");
    assert_eq!(vp["f0_median_hz"].as_f64(), Some(210.1));
    let protos = vp["prototypes"].as_array().expect("prototypes");
    assert_eq!(protos[0]["f0_median_hz"].as_f64(), Some(204.2));
    assert_eq!(protos[1]["f0_median_hz"].as_f64(), Some(216.0));
}
