use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use super::{
    packs_root_dir, safe_snippet_rel, validate_pack_id, voiceprint_parts, voiceprints_v3,
    write_json_atomic, PacksError, Result,
};

fn same_name(a: &str, b: &str) -> bool {
    a.trim().to_lowercase() == b.trim().to_lowercase()
}

fn read_people_file(file: &Path) -> Result<Vec<Value>> {
    match fs::read_to_string(file) {
        Ok(text) => Ok(serde_json::from_str(&text)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(vec![]),
        Err(error) => Err(error.into()),
    }
}

fn upsert_person(list: &mut Vec<Value>, mut person: Value) -> Result<()> {
    let name = person
        .get("name")
        .and_then(|x| x.as_str())
        .map(|s| s.trim())
        .unwrap_or("");
    if name.is_empty() {
        return Err(PacksError::Other("Укажите имя участника".to_string()));
    }
    let mut found = false;
    for p in list.iter_mut() {
        if same_name(p.get("name").and_then(|x| x.as_str()).unwrap_or(""), name) {
            if let Some(role) = person.get("role") {
                p["role"] = role.clone();
            }
            found = true;
            break;
        }
    }
    if !found {
        if person.get("role").is_none() {
            person["role"] = json!("Участник");
        }
        list.push(person);
    }
    Ok(())
}

pub fn add_person_to_pack(app_data: &Path, pack_id: &str, person: Value) -> Result<()> {
    let pack_id = validate_pack_id(pack_id)?;
    let dir = packs_root_dir(app_data).join(pack_id);
    if !dir.is_dir() {
        return Err(PacksError::NotFound(pack_id.to_string()));
    }
    let file = dir.join("people.json");
    let mut list = read_people_file(&file)?;
    upsert_person(&mut list, person)?;
    write_json_atomic(&file, &list)
}

pub fn remove_person_from_pack(app_data: &Path, pack_id: &str, name: &str) -> Result<bool> {
    let pack_id = validate_pack_id(pack_id)?;
    let dir = packs_root_dir(app_data).join(pack_id);
    if !dir.is_dir() {
        return Ok(false);
    }
    let file = dir.join("people.json");
    let list = read_people_file(&file)?;
    let before = list.len();
    let kept: Vec<Value> = list
        .into_iter()
        .filter(|p| !same_name(p.get("name").and_then(|x| x.as_str()).unwrap_or(""), name))
        .collect();
    if kept.len() != before {
        write_json_atomic(&file, &kept)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Профиль, вынутый из файла пакета в памяти: на диск ничего не пишется,
/// пока цель не приняла данные — иначе сбой на цели теряет источник.
struct PackProfile {
    file: PathBuf,
    kept: Vec<Value>,
    space: String,
    profile: Value,
}

fn take_profile(dir: &Path, name: &str) -> Result<Option<PackProfile>> {
    let file = dir.join("voiceprints.json");
    let text = match fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let value: Value = serde_json::from_str(&text)?;
    let (profiles, space) = voiceprint_parts(&value)?;
    let mut profile = None;
    let kept = profiles
        .into_iter()
        .filter(|p| {
            if profile.is_none()
                && same_name(p.get("name").and_then(|x| x.as_str()).unwrap_or(""), name)
            {
                profile = Some(p.clone());
                false
            } else {
                true
            }
        })
        .collect();
    let Some(profile) = profile else {
        return Ok(None);
    };
    Ok(Some(PackProfile {
        file,
        kept,
        space,
        profile,
    }))
}

pub fn move_person_pack(
    app_data: &Path,
    name: &str,
    from_pack_id: &str,
    to_pack_id: &str,
) -> Result<()> {
    let from_id = validate_pack_id(from_pack_id)?;
    let to_id = validate_pack_id(to_pack_id)?;
    if from_id == to_id {
        return Ok(());
    }
    let from_dir = packs_root_dir(app_data).join(from_id);
    let to_dir = packs_root_dir(app_data).join(to_id);
    if !from_dir.is_dir() {
        return Err(PacksError::NotFound(from_id.to_string()));
    }
    if !to_dir.is_dir() {
        return Err(PacksError::NotFound(to_id.to_string()));
    }

    let from_people_file = from_dir.join("people.json");
    let from_people = read_people_file(&from_people_file)?;
    let mut moved_person = None;
    let kept_people: Vec<Value> = from_people
        .into_iter()
        .filter(|p| {
            if same_name(p.get("name").and_then(|x| x.as_str()).unwrap_or(""), name) {
                moved_person = Some(p.clone());
                false
            } else {
                true
            }
        })
        .collect();

    let mut source = take_profile(&from_dir, name)?;
    if source.is_none() && from_id != "default" {
        source = take_profile(&packs_root_dir(app_data).join("default"), name)?;
    }

    // Цель валидируем до любых изменений: иначе ошибка на voiceprints оставит
    // в пакете-цели нового человека и скопированные сниппеты.
    let to_people_file = to_dir.join("people.json");
    let mut to_people = read_people_file(&to_people_file)?;
    let person_val = moved_person.unwrap_or_else(|| json!({"name": name, "role": "Участник"}));
    upsert_person(&mut to_people, person_val)?;
    let target_vp = match &source {
        Some(source) => {
            let to_vp_file = to_dir.join("voiceprints.json");
            let mut to_profiles = vec![];
            // Пространство — только из файлов: неизвестное остаётся пустым (поле
            // не пишется), иначе миграция сочтёт пакет чужим и сотрёт отпечатки.
            let mut to_space = String::new();
            match fs::read_to_string(&to_vp_file) {
                Ok(text) => {
                    let v: Value = serde_json::from_str(&text)?;
                    let (profiles, space) = voiceprint_parts(&v)?;
                    to_profiles = profiles;
                    to_space = space;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            if !to_space.is_empty() && !source.space.is_empty() && to_space != source.space {
                return Err(PacksError::Io(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!(
                        "несовместимые пространства отпечатков: {} vs {}",
                        source.space, to_space
                    ),
                )));
            }
            if to_space.is_empty() {
                to_space = source.space.clone();
            }
            to_profiles
                .retain(|p| !same_name(p.get("name").and_then(|x| x.as_str()).unwrap_or(""), name));
            to_profiles.push(source.profile.clone());
            Some((to_vp_file, voiceprints_v3(to_profiles, &to_space)))
        }
        None => None,
    };

    let same_vp_file = target_vp
        .as_ref()
        .zip(source.as_ref())
        .is_some_and(|((file, _), source)| file == &source.file);

    // Сниппеты копируем, а не переносим: до успешной записи цели источник обязан
    // оставаться целым. Оригиналы уберём последним шагом, и только если на них
    // не ссылается оставшийся профиль.
    let mut snippet_remap: Vec<(String, String)> = Vec::new();
    let mut copied_snippets: Vec<PathBuf> = Vec::new();
    let mut written_snippets: Vec<crate::transfer::TempGuard> = Vec::new();
    if let Some(profile) = source.as_ref().filter(|_| !same_vp_file) {
        if let (Some(protos), Some(source_dir)) = (
            profile.profile.get("prototypes").and_then(|x| x.as_array()),
            profile.file.parent(),
        ) {
            let root = source_dir.canonicalize().ok();
            let kept_refs: HashSet<PathBuf> = profile
                .kept
                .iter()
                .filter_map(|p| p.get("prototypes").and_then(|x| x.as_array()))
                .flatten()
                .filter_map(|proto| proto.get("snippet_relpath").and_then(|x| x.as_str()))
                .filter_map(safe_snippet_rel)
                .filter_map(|rel_path| source_dir.join(rel_path).canonicalize().ok())
                .collect();
            let mut seen: HashSet<PathBuf> = HashSet::new();
            let mut aliases: Vec<(String, String)> = Vec::new();
            let mut blobs = Vec::new();
            for proto in protos {
                let Some(rel) = proto.get("snippet_relpath").and_then(|x| x.as_str()) else {
                    continue;
                };
                let Some(rel_path) = safe_snippet_rel(rel) else {
                    continue;
                };
                let Some(real) = source_dir.join(rel_path).canonicalize().ok() else {
                    continue;
                };
                if !root.as_ref().is_some_and(|root| real.starts_with(root)) {
                    continue;
                }
                let name = real
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_default();
                let canon_rel = format!("snippets/{name}");
                if rel != canon_rel && !aliases.iter().any(|(orig, _)| orig == rel) {
                    aliases.push((rel.to_string(), canon_rel));
                }
                if !seen.insert(real.clone()) {
                    continue;
                }
                blobs.push((name, fs::read(&real)?));
                if !kept_refs.contains(&real) {
                    copied_snippets.push(real);
                }
            }
            if !blobs.is_empty() {
                let snippets_dir = to_dir.join("snippets");
                fs::create_dir_all(&snippets_dir)?;
                let (planned, remap) = crate::transfer::plan_snippets(&snippets_dir, blobs);
                for (name, blob) in planned {
                    let guard = crate::transfer::TempGuard::file(snippets_dir.join(name));
                    fs::write(guard.path(), blob)?;
                    written_snippets.push(guard);
                }
                snippet_remap = remap;
                for (orig, canon) in aliases {
                    let target_rel = snippet_remap
                        .iter()
                        .find(|(old, _)| old == &canon)
                        .map(|(_, new)| new.clone())
                        .unwrap_or(canon);
                    snippet_remap.push((orig, target_rel));
                }
            }
        }
    }

    write_json_atomic(&to_people_file, &to_people)?;
    if let Some((to_vp_file, mut value)) = target_vp {
        apply_snippet_remap(&mut value, name, &snippet_remap);
        write_json_atomic(&to_vp_file, &value)?;
    }
    for guard in &mut written_snippets {
        guard.disarm();
    }

    // Только теперь убираем из источника: сбой выше оставит дубликат, а не потерю.
    write_json_atomic(&from_people_file, &kept_people)?;
    if let Some(source) = &source {
        // Один и тот же файл уже записан с перенесённым профилем выше.
        if !same_vp_file {
            write_json_atomic(
                &source.file,
                &voiceprints_v3(source.kept.clone(), &source.space),
            )?;
        }
    }
    for snippet in copied_snippets {
        let _ = fs::remove_file(snippet);
    }

    Ok(())
}

/// Переписывает ссылки на сниппеты только у перенесённого профиля: чужие
/// профили в пакете-цели не должны сменить файл.
fn apply_snippet_remap(vp: &mut Value, name: &str, remap: &[(String, String)]) {
    if remap.is_empty() {
        return;
    }
    let Some(profile) = vp
        .get_mut("profiles")
        .and_then(Value::as_array_mut)
        .and_then(|profiles| {
            profiles
                .iter_mut()
                .find(|p| same_name(p.get("name").and_then(|x| x.as_str()).unwrap_or(""), name))
        })
    else {
        return;
    };
    crate::transfer::remap_profile_snippets(profile, remap);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::create_pack;
    use crate::testutil::tmp_app;

    #[test]
    fn move_keeps_snippets_inside_pack() {
        let (_g, app) = tmp_app("move-snippet-traversal");
        let p1 = create_pack(&app, "Отдел 1", "").unwrap();
        let p2 = create_pack(&app, "Отдел 2", "").unwrap();
        add_person_to_pack(&app, &p1.id, json!({"name": "Инженер 2"})).unwrap();

        let absolute = app.join("absolute.txt");
        let relative = app.join("packs").join("relative.txt");
        fs::write(&absolute, b"keep").unwrap();
        fs::write(&relative, b"keep").unwrap();
        let vp = voiceprints_v3(
            vec![json!({
                "name": "Инженер 2",
                "prototypes": [
                    {"id": "p1", "embedding": [], "snippet_relpath": absolute.to_string_lossy()},
                    {"id": "p2", "embedding": [], "snippet_relpath": "../relative.txt"},
                    {"id": "p3", "embedding": [], "snippet_relpath": "manifest.json"},
                    {"id": "p4", "embedding": [], "snippet_relpath": "voiceprints.json"}
                ]
            })],
            "test-space-192d",
        );
        fs::write(
            app.join("packs").join(&p1.id).join("voiceprints.json"),
            serde_json::to_string(&vp).unwrap(),
        )
        .unwrap();

        move_person_pack(&app, "Инженер 2", &p1.id, &p2.id).unwrap();

        assert!(absolute.exists());
        assert!(relative.exists());
        let source_manifest = app.join("packs").join(&p1.id).join("manifest.json");
        assert!(
            serde_json::from_str::<Value>(&fs::read_to_string(&source_manifest).unwrap()).is_ok()
        );
        let source_vp = app.join("packs").join(&p1.id).join("voiceprints.json");
        assert!(serde_json::from_str::<Value>(&fs::read_to_string(&source_vp).unwrap()).is_ok());
    }

    #[test]
    fn corrupt_people_json_is_not_overwritten() {
        let (_g, app) = tmp_app("corrupt-people");
        let pack = create_pack(&app, "Отдел", "").unwrap();
        let file = app.join("packs").join(&pack.id).join("people.json");
        fs::write(&file, "{ broken").unwrap();

        assert!(add_person_to_pack(&app, &pack.id, json!({"name": "Новый"})).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "{ broken");
    }

    #[test]
    fn corrupt_target_voiceprints_blocks_move() {
        let (_g, app) = tmp_app("corrupt-target-vp");
        let p1 = create_pack(&app, "Отдел 1", "").unwrap();
        let p2 = create_pack(&app, "Отдел 2", "").unwrap();
        add_person_to_pack(&app, &p1.id, json!({"name": "Инженер 3"})).unwrap();
        let vp = voiceprints_v3(
            vec![json!({"name": "Инженер 3", "prototypes": []})],
            "test-space-192d",
        );
        fs::write(
            app.join("packs").join(&p1.id).join("voiceprints.json"),
            serde_json::to_string(&vp).unwrap(),
        )
        .unwrap();
        let target = app.join("packs").join(&p2.id).join("voiceprints.json");
        fs::write(&target, "{ broken").unwrap();

        assert!(move_person_pack(&app, "Инженер 3", &p1.id, &p2.id).is_err());
        assert_eq!(fs::read_to_string(&target).unwrap(), "{ broken");
        let source_vp = app.join("packs").join(&p1.id).join("voiceprints.json");
        assert!(
            fs::read_to_string(&source_vp)
                .unwrap()
                .contains("Инженер 3"),
            "сбой на цели не должен вырезать профиль из источника"
        );
        let source_people = app.join("packs").join(&p1.id).join("people.json");
        assert!(
            fs::read_to_string(&source_people)
                .unwrap()
                .contains("Инженер 3"),
            "сбой на цели не должен вырезать человека из источника"
        );
        let target_people = app.join("packs").join(&p2.id).join("people.json");
        assert!(
            !fs::read_to_string(&target_people)
                .unwrap()
                .contains("Инженер 3"),
            "сбой валидации не должен добавлять человека в цель"
        );
    }

    #[test]
    fn corrupt_people_json_blocks_move() {
        let (_g, app) = tmp_app("corrupt-move");
        let p1 = create_pack(&app, "Отдел 1", "").unwrap();
        let p2 = create_pack(&app, "Отдел 2", "").unwrap();
        let file = app.join("packs").join(&p1.id).join("people.json");
        fs::write(&file, "{ broken").unwrap();

        assert!(move_person_pack(&app, "Новый", &p1.id, &p2.id).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "{ broken");
    }

    #[test]
    fn move_into_pack_without_voiceprints_keeps_profiles_and_invents_no_space() {
        let (_g, app) = tmp_app("move-space");
        let p1 = create_pack(&app, "Отдел 1", "").unwrap();
        let p2 = create_pack(&app, "Отдел 2", "").unwrap();
        add_person_to_pack(&app, &p1.id, json!({"name": "Инженер 4"})).unwrap();
        let vp = json!({
            "version": 3,
            "profiles": [{
                "name": "Инженер 4",
                "prototypes": [{"id": "p1", "embedding": [0.1, 0.2]}]
            }]
        });
        let source = app.join("packs").join(&p1.id).join("voiceprints.json");
        fs::write(&source, serde_json::to_string(&vp).unwrap()).unwrap();

        move_person_pack(&app, "Инженер 4", &p1.id, &p2.id).unwrap();

        let target: Value = serde_json::from_str(
            &fs::read_to_string(app.join("packs").join(&p2.id).join("voiceprints.json")).unwrap(),
        )
        .unwrap();
        assert!(
            target.get("embedding_space").is_none(),
            "пространство нельзя выдумывать: {target}"
        );
        assert_eq!(target["profiles"].as_array().unwrap().len(), 1);

        let left: Value = serde_json::from_str(&fs::read_to_string(&source).unwrap()).unwrap();
        assert!(left["profiles"].as_array().unwrap().is_empty(), "{left}");
    }

    #[test]
    fn add_and_move_person_between_packs() {
        let (_g, app) = tmp_app("move-person");
        let p1 = create_pack(&app, "Отдел 1", "").unwrap();
        let p2 = create_pack(&app, "Отдел 2", "").unwrap();

        add_person_to_pack(
            &app,
            &p1.id,
            json!({"name": "Инженер 1", "role": "Разработчик"}),
        )
        .unwrap();

        let pf1 = app.join("packs").join(&p1.id).join("people.json");
        let t1 = fs::read_to_string(&pf1).unwrap();
        assert!(t1.contains("Инженер 1"));

        move_person_pack(&app, "Инженер 1", &p1.id, &p2.id).unwrap();

        let t1_after = fs::read_to_string(&pf1).unwrap();
        assert!(!t1_after.contains("Инженер 1"));

        let pf2 = app.join("packs").join(&p2.id).join("people.json");
        let t2 = fs::read_to_string(&pf2).unwrap();
        assert!(t2.contains("Инженер 1"));
    }

    #[test]
    fn move_rejects_mismatched_embedding_spaces() {
        let (_g, app) = tmp_app("move-space-mismatch");
        let p1 = create_pack(&app, "Пакет 1", "").unwrap();
        let p2 = create_pack(&app, "Пакет 2", "").unwrap();
        add_person_to_pack(&app, &p1.id, json!({"name": "Спикер 1"})).unwrap();
        fs::write(
            app.join("packs").join(&p1.id).join("voiceprints.json"),
            serde_json::to_string(&json!({
                "version": 3,
                "embedding_space": "space-a",
                "profiles": [{"name": "Спикер 1", "embedding": [1.0]}]
            }))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            app.join("packs").join(&p2.id).join("voiceprints.json"),
            serde_json::to_string(&json!({
                "version": 3,
                "embedding_space": "space-b",
                "profiles": []
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(move_person_pack(&app, "Спикер 1", &p1.id, &p2.id).is_err());
        let src_people =
            fs::read_to_string(app.join("packs").join(&p1.id).join("people.json")).unwrap();
        assert!(src_people.contains("Спикер 1"));
    }

    #[test]
    fn move_remaps_colliding_snippets_and_preserves_shared() {
        let (_g, app) = tmp_app("move-snippet-collision");
        let p1 = create_pack(&app, "Пакет 1", "").unwrap();
        let p2 = create_pack(&app, "Пакет 2", "").unwrap();
        let p1_snip = app.join("packs").join(&p1.id).join("snippets");
        let p2_snip = app.join("packs").join(&p2.id).join("snippets");
        fs::create_dir_all(&p1_snip).unwrap();
        fs::create_dir_all(&p2_snip).unwrap();
        fs::write(p1_snip.join("shared.wav"), b"shared").unwrap();
        fs::write(p1_snip.join("own.wav"), b"moved-own").unwrap();
        fs::write(p2_snip.join("own.wav"), b"target-own").unwrap();

        add_person_to_pack(&app, &p1.id, json!({"name": "Спикер 1"})).unwrap();
        add_person_to_pack(&app, &p1.id, json!({"name": "Спикер 2"})).unwrap();
        fs::write(
            app.join("packs").join(&p1.id).join("voiceprints.json"),
            serde_json::to_string(&voiceprints_v3(
                vec![
                    json!({
                        "name": "Спикер 1",
                        "prototypes": [
                            {"id": "a", "embedding": [], "snippet_relpath": "snippets/./shared.wav"},
                            {"id": "b", "embedding": [], "snippet_relpath": "snippets/own.wav"},
                            {"id": "c", "embedding": [], "snippet_relpath": "snippets/./own.wav"}
                        ]
                    }),
                    json!({
                        "name": "Спикер 2",
                        "prototypes": [
                            {"id": "d", "embedding": [], "snippet_relpath": "snippets/shared.wav"}
                        ]
                    }),
                ],
                "test-space-192d",
            ))
            .unwrap(),
        )
        .unwrap();
        fs::write(
            app.join("packs").join(&p2.id).join("voiceprints.json"),
            serde_json::to_string(&voiceprints_v3(
                vec![json!({
                    "name": "Спикер 3",
                    "prototypes": [
                        {"id": "e", "embedding": [], "snippet_relpath": "snippets/own.wav"}
                    ]
                })],
                "test-space-192d",
            ))
            .unwrap(),
        )
        .unwrap();

        move_person_pack(&app, "Спикер 1", &p1.id, &p2.id).unwrap();

        assert!(
            p1_snip.join("shared.wav").is_file(),
            "общий сниппет остался в источнике"
        );
        assert!(
            !p1_snip.join("own.wav").exists(),
            "личный сниппет убран из источника"
        );
        assert_eq!(fs::read(p2_snip.join("own.wav")).unwrap(), b"target-own");
        assert_eq!(fs::read(p2_snip.join("own-2.wav")).unwrap(), b"moved-own");
        assert!(
            !p2_snip.join("own-3.wav").exists(),
            "дубль с ./ не должен копироваться дважды"
        );
        assert_eq!(fs::read(p2_snip.join("shared.wav")).unwrap(), b"shared");

        let target: Value = serde_json::from_str(
            &fs::read_to_string(app.join("packs").join(&p2.id).join("voiceprints.json")).unwrap(),
        )
        .unwrap();
        let moved = target["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "Спикер 1")
            .unwrap();
        let protos = moved["prototypes"].as_array().unwrap();
        assert_eq!(protos[0]["snippet_relpath"], "snippets/shared.wav");
        assert_eq!(protos[1]["snippet_relpath"], "snippets/own-2.wav");
        assert_eq!(protos[2]["snippet_relpath"], "snippets/own-2.wav");
        let existing = target["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "Спикер 3")
            .unwrap();
        assert_eq!(
            existing["prototypes"][0]["snippet_relpath"],
            "snippets/own.wav"
        );
    }

    #[test]
    fn move_custom_to_default_keeps_fallback_profile_and_snippets() {
        let (_g, app) = tmp_app("move-same-vp");
        crate::manifest::ensure_default_pack(&app).unwrap();
        let custom = create_pack(&app, "Пакет 1", "").unwrap();
        add_person_to_pack(&app, &custom.id, json!({"name": "Спикер 1"})).unwrap();
        let def_dir = app.join("packs").join("default");
        fs::create_dir_all(def_dir.join("snippets")).unwrap();
        fs::write(def_dir.join("snippets/s1.wav"), b"keep").unwrap();
        fs::write(
            def_dir.join("voiceprints.json"),
            serde_json::to_string(&voiceprints_v3(
                vec![json!({
                    "name": "Спикер 1",
                    "prototypes": [{
                        "id": "p1",
                        "embedding": [1.0],
                        "snippet_relpath": "snippets/s1.wav"
                    }]
                })],
                "test-space-192d",
            ))
            .unwrap(),
        )
        .unwrap();

        move_person_pack(&app, "Спикер 1", &custom.id, "default").unwrap();

        assert!(def_dir.join("snippets/s1.wav").is_file());
        let vp: Value =
            serde_json::from_str(&fs::read_to_string(def_dir.join("voiceprints.json")).unwrap())
                .unwrap();
        assert_eq!(vp["profiles"].as_array().unwrap().len(), 1);
        assert!(fs::read_to_string(def_dir.join("people.json"))
            .unwrap()
            .contains("Спикер 1"));
        assert!(
            !fs::read_to_string(app.join("packs").join(&custom.id).join("people.json"))
                .unwrap()
                .contains("Спикер 1")
        );
    }

    #[test]
    fn move_without_snippets_creates_no_snippets_dir() {
        let (_g, app) = tmp_app("move-no-snips");
        let p1 = create_pack(&app, "Пакет 1", "").unwrap();
        let p2 = create_pack(&app, "Пакет 2", "").unwrap();
        add_person_to_pack(&app, &p1.id, json!({"name": "Спикер 1"})).unwrap();
        fs::write(
            app.join("packs").join(&p1.id).join("voiceprints.json"),
            serde_json::to_string(&voiceprints_v3(
                vec![json!({"name": "Спикер 1", "prototypes": []})],
                "test-space-192d",
            ))
            .unwrap(),
        )
        .unwrap();

        let p2_snippets = app.join("packs").join(&p2.id).join("snippets");
        let _ = fs::remove_dir_all(&p2_snippets);
        move_person_pack(&app, "Спикер 1", &p1.id, &p2.id).unwrap();

        assert!(!p2_snippets.exists());
    }
}
