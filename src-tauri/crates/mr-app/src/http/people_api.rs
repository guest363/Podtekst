use mr_packs as packs;
use serde_json::json;

use super::people::{
    handle_people_add, handle_people_move, handle_voiceprint_delete,
    handle_voiceprint_learn_sample, handle_voiceprint_sample_delete, handle_voiceprint_save,
    load_all_voiceprints, load_external_people, lock_people, read_people_list, remove_person,
    same_name, save_external_people, serve_voiceprint_detail, update_people,
};
use super::{json_response, read_body_to_json};
use crate::config::app_data_dir;

pub(super) fn dispatch(
    mut request: tiny_http::Request,
    method: &tiny_http::Method,
    path: &str,
    query: &str,
) {
    match (method, path) {
        (tiny_http::Method::Get, "/api/people") => {
            let payload = {
                let _people = lock_people();
                let mut people: Vec<serde_json::Value> = vec![];
                let mut seen = std::collections::HashSet::new();
                let packs_list = packs::list_packs(&app_data_dir()).unwrap_or_default();
                for pack in &packs_list {
                    let pf = pack.path.join("people.json");
                    for mut p in read_people_list(&pf).unwrap_or_default() {
                        let name = p
                            .get("name")
                            .and_then(|x| x.as_str())
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        if name.is_empty() || !seen.insert(name.to_lowercase()) {
                            continue;
                        }
                        p["pack_id"] = serde_json::json!(pack.id);
                        p["pack_name"] = serde_json::json!(pack.name);
                        p["pack_enabled"] = serde_json::json!(pack.enabled);
                        p["domain"] = serde_json::json!(pack.id);
                        if p.get("is_external").is_none() {
                            p["is_external"] = serde_json::json!(false);
                        }
                        people.push(p);
                    }
                }
                let mut external = load_external_people();
                for ext in &external {
                    let name = ext
                        .get("name")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if name.is_empty() || !seen.insert(name.to_lowercase()) {
                        continue;
                    }
                    people.push(json!({
                        "name": ext.get("name"),
                        "role": ext.get("role").and_then(|x| x.as_str()).unwrap_or("Гость"),
                        "pack_id": "default",
                        "pack_name": "Основной профиль",
                        "pack_enabled": true,
                        "domain": "default",
                        "is_external": true
                    }));
                }
                let vp_list = load_all_voiceprints();
                let mut ext_to_sync = Vec::new();
                for vp in &vp_list {
                    let name = vp
                        .get("name")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    if name.is_empty() || !seen.insert(name.to_lowercase()) {
                        continue;
                    }
                    let pack_id = vp
                        .get("pack_id")
                        .and_then(|x| x.as_str())
                        .unwrap_or("default");
                    let pack_name = vp
                        .get("pack_name")
                        .and_then(|x| x.as_str())
                        .unwrap_or("Основной профиль");
                    let item = json!({
                        "name": name,
                        "role": "Участник",
                        "pack_id": pack_id,
                        "pack_name": pack_name,
                        "pack_enabled": true,
                        "domain": pack_id,
                        "is_external": true
                    });
                    people.push(item.clone());
                    ext_to_sync.push(item);
                }
                if !ext_to_sync.is_empty() {
                    let mut changed = false;
                    for item in ext_to_sync {
                        let name = item.get("name").and_then(|x| x.as_str()).unwrap_or("");
                        if !external.iter().any(|p| {
                            same_name(p.get("name").and_then(|x| x.as_str()).unwrap_or(""), name)
                        }) {
                            external.push(item);
                            changed = true;
                        }
                    }
                    if changed {
                        save_external_people(&external);
                    }
                }
                let vp_names: Vec<String> = vp_list
                    .iter()
                    .filter_map(|p| {
                        p.get("name")
                            .and_then(|x| x.as_str())
                            .map(|s| s.to_string())
                    })
                    .collect();
                json!({"people": people, "external": external, "voiceprints": vp_names, "packs": packs_list})
            };
            json_response(request, payload, 200);
        }
        (tiny_http::Method::Get, "/api/voiceprints") => {
            let summary: Vec<serde_json::Value> = load_all_voiceprints()
                        .iter()
                        .map(|p| {
                            let total_dur: f64 = p
                                .get("prototypes")
                                .and_then(|x| x.as_array())
                                .map(|arr| {
                                    arr.iter()
                                        .filter_map(|pr| {
                                            pr.get("duration_sec").and_then(|d| d.as_f64())
                                        })
                                        .sum()
                                })
                                .unwrap_or(0.0);
                            json!({
                                "name": p.get("name"),
                                "samples_count": p.get("samples_count").and_then(|x| x.as_u64()).unwrap_or(1),
                                "total_duration_sec": (total_dur * 10.0).round() / 10.0,
                                "updated_at": p.get("updated_at"),
                            })
                        })
                        .collect();
            json_response(request, json!({"ok": true, "voiceprints": summary}), 200);
        }
        (tiny_http::Method::Post, "/api/people/add_external") => {
            let body = read_body_to_json(&mut request);
            let name = body
                .get("name")
                .and_then(|m| m.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let role = body
                .get("role")
                .and_then(|m| m.as_str())
                .unwrap_or("Гость")
                .trim()
                .to_string();
            if name.is_empty() {
                json_response(
                    request,
                    json!({"ok": false, "error": "Имя не может быть пустым"}),
                    400,
                );
            } else {
                let _people = lock_people();
                let mut list = load_external_people();
                if !list.iter().any(|p| {
                    p.get("name")
                        .and_then(|x| x.as_str())
                        .unwrap_or("")
                        .trim()
                        .to_lowercase()
                        == name.to_lowercase()
                }) {
                    list.push(json!({"name": name, "role": role, "is_external": true}));
                    save_external_people(&list);
                }
                json_response(request, json!({"ok": true}), 200);
            }
        }
        (tiny_http::Method::Post, "/api/people/remove_external") => {
            let body = read_body_to_json(&mut request);
            let name = body
                .get("name")
                .and_then(|m| m.as_str())
                .unwrap_or("")
                .trim()
                .to_lowercase();
            let _people = lock_people();
            let mut list = load_external_people();
            let before = list.len();
            list.retain(|p| {
                p.get("name")
                    .and_then(|x| x.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_lowercase()
                    != name
            });
            if list.len() != before {
                save_external_people(&list);
            }
            json_response(request, json!({"ok": true}), 200);
        }
        (tiny_http::Method::Post, "/api/people/add") => {
            let body = read_body_to_json(&mut request);
            handle_people_add(request, body);
        }
        (tiny_http::Method::Post, "/api/people/move") => {
            let body = read_body_to_json(&mut request);
            handle_people_move(request, body);
        }
        (tiny_http::Method::Post, "/api/people/update") => {
            let body = read_body_to_json(&mut request);
            let old = body
                .get("old_name")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let name = body
                .get("name")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            let role = body
                .get("role")
                .and_then(|x| x.as_str())
                .map(|s| s.trim().to_string());
            let pack_id = body
                .get("pack_id")
                .or_else(|| body.get("target_pack_id"))
                .or_else(|| body.get("to_pack_id"))
                .and_then(|x| x.as_str())
                .map(|s| s.trim().to_string());
            let from_pack_id = body
                .get("from_pack_id")
                .and_then(|x| x.as_str())
                .map(|s| s.trim().to_string());
            if old.is_empty() || name.is_empty() {
                json_response(
                    request,
                    json!({"ok": false, "error": "Укажите имя участника"}),
                    400,
                );
            } else if [pack_id.as_deref(), from_pack_id.as_deref()]
                .into_iter()
                .flatten()
                .filter(|id| !id.is_empty())
                .any(|id| mr_packs::validate_pack_id(id).is_err())
            {
                json_response(
                    request,
                    json!({"ok": false, "error": "Недопустимый идентификатор пакета"}),
                    400,
                );
            } else {
                let ok = update_people(
                    &old,
                    &name,
                    role.as_deref(),
                    pack_id.as_deref(),
                    from_pack_id.as_deref(),
                );
                json_response(
                    request,
                    json!({"ok": ok, "error": if ok { "" } else { "Участник не найден" } }),
                    if ok { 200 } else { 404 },
                );
            }
        }
        (tiny_http::Method::Post, "/api/people/remove") => {
            let body = read_body_to_json(&mut request);
            let name = body
                .get("name")
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .trim()
                .to_string();
            // Одноимённые участники в разных пакетах — разные люди, поэтому
            // без pack_id удаление идёт по всем пакетам (старый контракт).
            let pack_id = body
                .get("pack_id")
                .and_then(|x| x.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if name.is_empty() {
                json_response(
                    request,
                    json!({"ok": false, "error": "Имя не может быть пустым"}),
                    400,
                );
            } else {
                let ok = remove_person(&name, pack_id.as_deref());
                json_response(
                    request,
                    json!({"ok": ok, "error": if ok { "" } else { "Участник не найден" } }),
                    if ok { 200 } else { 404 },
                );
            }
        }
        (tiny_http::Method::Post, "/api/voiceprints/save") => {
            let body = read_body_to_json(&mut request);
            handle_voiceprint_save(request, body);
        }
        (tiny_http::Method::Post, "/api/voiceprints/learn_sample") => {
            let body = read_body_to_json(&mut request);
            handle_voiceprint_learn_sample(request, body);
        }
        (tiny_http::Method::Post, "/api/voiceprints/delete") => {
            let body = read_body_to_json(&mut request);
            handle_voiceprint_delete(request, body);
        }
        (tiny_http::Method::Get, "/api/voiceprints/detail") => {
            serve_voiceprint_detail(request, query);
        }
        (tiny_http::Method::Post, "/api/voiceprints/delete_sample") => {
            let body = read_body_to_json(&mut request);
            handle_voiceprint_sample_delete(request, body);
        }
        _ => {
            let resp = tiny_http::Response::from_string("Not Found").with_status_code(404);
            let _ = request.respond(resp);
        }
    }
}
