use std::borrow::Cow;
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

use mr_summarize::preset::{self, Preset, PresetKind, ProtocolMode, SectionRole, SectionSpec};
use mr_summarize::prompt::sanitize_field;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::ApiError;

const STORE_VERSION: u32 = 1;
const MAX_TEMPLATES: usize = 64;
const MAX_SECTIONS: usize = 8;
const MAX_HINT_CHARS: usize = 600;

static TEMPLATES_LOCK: Mutex<()> = Mutex::new(());

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct TemplateStore {
    version: u32,
    templates: Vec<CustomTemplate>,
}

impl Default for TemplateStore {
    fn default() -> Self {
        Self {
            version: STORE_VERSION,
            templates: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CustomSection {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub hint: String,
    pub role: SectionRole,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CustomTemplate {
    pub id: String,
    pub label: String,
    #[serde(default)]
    pub short: String,
    #[serde(default)]
    pub caution: String,
    #[serde(default)]
    pub role: String,
    #[serde(default)]
    pub domain: String,
    #[serde(default)]
    pub protocol_mode: ProtocolMode,
    #[serde(default = "default_true")]
    pub ignore_chatter: bool,
    #[serde(default = "default_true")]
    pub hide_empty: bool,
    #[serde(default)]
    pub sensitive: bool,
    pub sections: Vec<CustomSection>,
}

fn default_true() -> bool {
    true
}

fn store_path() -> PathBuf {
    crate::config::app_data_dir().join("summary_templates.json")
}

fn lock_store() -> MutexGuard<'static, ()> {
    TEMPLATES_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn read_store_locked() -> Result<TemplateStore, ApiError> {
    let path = store_path();
    let bytes = match std::fs::read(&path) {
        Ok(data) => data,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(TemplateStore::default())
        }
        Err(err) => {
            log::warn!(
                "summary templates read failed ({}): {err}",
                crate::logging::file_token(&path)
            );
            return Err(ApiError::new(
                500,
                "templates_read_failed",
                "Не удалось прочитать файл пользовательских шаблонов.",
            ));
        }
    };
    let store: TemplateStore = serde_json::from_slice(&bytes).map_err(|err| {
        log::warn!(
            "summary templates invalid JSON ({}): {err}",
            crate::logging::file_token(&path)
        );
        ApiError::new(
            500,
            "templates_corrupt",
            "Файл пользовательских шаблонов повреждён.",
        )
    })?;
    if store.version != STORE_VERSION {
        return Err(ApiError::new(
            500,
            "templates_corrupt",
            "Неподдерживаемая версия файла пользовательских шаблонов.",
        ));
    }
    Ok(store)
}

fn write_store_locked(store: &TemplateStore) -> Result<(), ApiError> {
    let json = serde_json::to_vec_pretty(store).map_err(|_| {
        ApiError::new(
            500,
            "templates_write_failed",
            "Не удалось сериализовать пользовательские шаблоны.",
        )
    })?;
    crate::fsutil::write_atomic_private(&store_path(), &json).map_err(|err| {
        log::warn!("summary templates write failed: {err}");
        ApiError::new(
            500,
            "templates_write_failed",
            "Не удалось сохранить пользовательские шаблоны.",
        )
    })
}

fn invalid(msg: &str) -> ApiError {
    ApiError::new(400, "invalid_template", msg)
}

fn clean_text(
    raw: &str,
    max_chars: usize,
    field: &str,
    required: bool,
) -> Result<String, ApiError> {
    let clean = sanitize_field(raw);
    if clean.is_empty() && required {
        return Err(invalid(&format!("Поле «{field}» не должно быть пустым.")));
    }
    if clean.chars().count() > max_chars {
        return Err(invalid(&format!(
            "Поле «{field}» длиннее {max_chars} символов."
        )));
    }
    Ok(clean)
}

fn opt_str<'a>(obj: &'a serde_json::Map<String, Value>, key: &str) -> Result<&'a str, ApiError> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(""),
        Some(Value::String(s)) => Ok(s.as_str()),
        Some(_) => Err(invalid(&format!("Поле «{key}» должно быть строкой."))),
    }
}

fn opt_bool(
    obj: &serde_json::Map<String, Value>,
    key: &str,
    default: bool,
) -> Result<bool, ApiError> {
    match obj.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(v)) => Ok(*v),
        Some(_) => Err(invalid(&format!(
            "Поле «{key}» должно быть логическим значением."
        ))),
    }
}

fn valid_id(id: &str, max_len: usize) -> bool {
    !id.is_empty()
        && id.len() <= max_len
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn normalize_title(title: &str) -> String {
    title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
        .replace('ё', "е")
}

fn parse_role(raw: &str) -> Result<SectionRole, ApiError> {
    match raw.trim() {
        "" | "plain" => Ok(SectionRole::Plain),
        "decision" => Ok(SectionRole::Decision),
        "task" => Ok(SectionRole::Task),
        "status" => Ok(SectionRole::Status),
        _ => Err(invalid("Неизвестная роль раздела.")),
    }
}

fn parse_protocol_mode(raw: &str) -> Result<ProtocolMode, ApiError> {
    match raw.trim() {
        "" | "balanced" => Ok(ProtocolMode::Balanced),
        "qa" => Ok(ProtocolMode::Qa),
        "strict" => Ok(ProtocolMode::Strict),
        _ => Err(invalid("Неизвестный режим фиксации.")),
    }
}

fn preview_text(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let prefix: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    format!("{prefix}…")
}

fn parse_template(body: &Value) -> Result<CustomTemplate, ApiError> {
    let obj = body
        .as_object()
        .ok_or_else(|| invalid("Ожидается JSON-объект шаблона."))?;
    let raw_id = opt_str(obj, "id")?.trim();
    if !raw_id.is_empty() {
        if preset::get(raw_id).is_some() {
            return Err(ApiError::new(
                409,
                "builtin_immutable",
                "Встроенный шаблон нельзя изменить или перезаписать.",
            ));
        }
        if !valid_id(raw_id, 64) {
            return Err(invalid("Некорректный идентификатор шаблона."));
        }
    }
    let id = if raw_id.is_empty() {
        format!("custom-{}", &super::id::new_job_id()[..12])
    } else {
        raw_id.to_string()
    };
    let label = clean_text(opt_str(obj, "label")?, 80, "Название", true)?;
    let domain_raw = clean_text(opt_str(obj, "domain")?, 260, "Домен", false)?;
    let domain = if domain_raw.is_empty() {
        "Пользовательский шаблон".to_string()
    } else {
        domain_raw
    };
    let short_raw = clean_text(opt_str(obj, "short")?, 120, "Краткое описание", false)?;
    let short = if short_raw.is_empty() {
        preview_text(&domain, 72)
    } else {
        short_raw
    };
    let role_raw = clean_text(opt_str(obj, "role")?, 120, "Фокус", false)?;
    let role = if role_raw.is_empty() {
        "Ты — составитель протокола разговора.".to_string()
    } else {
        role_raw
    };
    let protocol_mode = parse_protocol_mode(opt_str(obj, "protocol_mode")?)?;
    let caution_raw = clean_text(opt_str(obj, "caution")?, 160, "Предупреждение", false)?;
    let caution = if caution_raw.is_empty() && protocol_mode == ProtocolMode::Strict {
        "Черновик протокола: сверьте точные даты, номера и формулировки со стенограммой."
            .to_string()
    } else {
        caution_raw
    };
    let ignore_chatter = opt_bool(obj, "ignore_chatter", true)?;
    let hide_empty = opt_bool(obj, "hide_empty", true)?;
    let sensitive = opt_bool(obj, "sensitive", false)?;
    let raw_sections = obj
        .get("sections")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("Поле «sections» должно быть массивом."))?;
    if raw_sections.is_empty() || raw_sections.len() > MAX_SECTIONS {
        return Err(invalid("В шаблоне должно быть от 1 до 8 разделов."));
    }
    let mut seen_ids = HashSet::new();
    let mut seen_titles = HashSet::new();
    let mut sections = Vec::with_capacity(raw_sections.len());
    for (idx, item) in raw_sections.iter().enumerate() {
        let s_obj = item
            .as_object()
            .ok_or_else(|| invalid("Раздел должен быть объектом."))?;
        let raw_sid = opt_str(s_obj, "id")?.trim();
        let sid = if raw_sid.is_empty() {
            let mut n = idx + 1;
            while seen_ids.contains(&format!("sec_{n}")) {
                n += 1;
            }
            format!("sec_{n}")
        } else {
            if !valid_id(raw_sid, 40) {
                return Err(invalid("Некорректный ID раздела."));
            }
            raw_sid.to_string()
        };
        if !seen_ids.insert(sid.clone()) {
            return Err(invalid("Идентификаторы разделов повторяются."));
        }
        let title = clean_text(opt_str(s_obj, "title")?, 60, "Название раздела", true)?;
        if !seen_titles.insert(normalize_title(&title)) {
            return Err(invalid(
                "Названия разделов внутри шаблона должны различаться.",
            ));
        }
        let hint = clean_text(opt_str(s_obj, "hint")?, MAX_HINT_CHARS, "Ориентир", false)?;
        let s_role = parse_role(opt_str(s_obj, "role")?)?;
        sections.push(CustomSection {
            id: sid,
            title,
            hint,
            role: s_role,
        });
    }
    Ok(CustomTemplate {
        id,
        label,
        short,
        caution,
        role,
        domain,
        protocol_mode,
        ignore_chatter,
        hide_empty,
        sensitive,
        sections,
    })
}

fn prompt_hash(t: &CustomTemplate) -> String {
    let mut hasher = Sha256::new();
    // Общие промпты тоже меняют итог шаблона: без варианта в хеше старые итоги остаются fresh.
    hasher.update(mr_summarize::prompt::PROMPT_VARIANT.as_bytes());
    for field in [&t.label, &t.role, &t.domain] {
        hasher.update(field.as_bytes());
        hasher.update([0u8]);
    }
    hasher.update(t.protocol_mode.as_str().as_bytes());
    hasher.update([
        t.ignore_chatter as u8,
        t.hide_empty as u8,
        t.sensitive as u8,
    ]);
    for sec in &t.sections {
        for part in [
            sec.id.as_str(),
            sec.title.as_str(),
            sec.hint.as_str(),
            sec.role.as_str(),
        ] {
            hasher.update(part.as_bytes());
            hasher.update([0u8]);
        }
    }
    let hex: String = hasher.finalize()[..6]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    format!("custom-v1-{hex}")
}

fn to_preset(t: CustomTemplate) -> Preset {
    let version = prompt_hash(&t);
    let sections: Vec<SectionSpec> = t
        .sections
        .into_iter()
        .map(|s| SectionSpec {
            id: Cow::Owned(s.id),
            title_ru: Cow::Owned(s.title.clone()),
            title_en: Cow::Owned(s.title),
            hint: Cow::Owned(s.hint),
            role: s.role,
        })
        .collect();
    Preset {
        id: Cow::Owned(t.id),
        kind: PresetKind::Custom,
        label_ru: Cow::Owned(t.label.clone()),
        label_en: Cow::Owned(t.label),
        short_ru: Cow::Owned(t.short.clone()),
        short_en: Cow::Owned(t.short),
        caution_ru: Cow::Owned(t.caution.clone()),
        caution_en: Cow::Owned(t.caution),
        role: Cow::Owned(t.role),
        domain: Cow::Owned(t.domain),
        protocol_mode: t.protocol_mode,
        ignore_chatter: t.ignore_chatter,
        hide_empty: t.hide_empty,
        sensitive: t.sensitive,
        sections: Cow::Owned(sections),
        speaker_primary: Cow::Borrowed(&[]),
        speaker_secondary: Cow::Borrowed(&[]),
        prompt_version: Cow::Owned(version),
    }
}

fn presets_from_store(store: &TemplateStore) -> Vec<Preset> {
    preset::all()
        .iter()
        .cloned()
        .chain(store.templates.iter().cloned().map(to_preset))
        .collect()
}

pub fn load_presets() -> Vec<Preset> {
    let _guard = lock_store();
    let store = read_store_locked().unwrap_or_default();
    presets_from_store(&store)
}

pub fn find_preset(id: &str) -> Option<Preset> {
    if let Some(builtin) = preset::get(id) {
        return Some(builtin.clone());
    }
    let _guard = lock_store();
    read_store_locked()
        .ok()
        .and_then(|s| s.templates.into_iter().find(|t| t.id == id))
        .map(to_preset)
}

pub fn upsert(body: &Value) -> Result<(Preset, Vec<Preset>), ApiError> {
    let tpl = parse_template(body)?;
    let _guard = lock_store();
    let mut store = read_store_locked()?;
    if let Some(pos) = store
        .templates
        .iter()
        .position(|existing| existing.id == tpl.id)
    {
        store.templates[pos] = tpl.clone();
    } else {
        if store.templates.len() >= MAX_TEMPLATES {
            return Err(ApiError::new(
                409,
                "limit_reached",
                "Достигнут лимит пользовательских шаблонов (64).",
            ));
        }
        store.templates.push(tpl.clone());
    }
    write_store_locked(&store)?;
    let list = presets_from_store(&store);
    Ok((to_preset(tpl), list))
}

pub fn delete(id: &str) -> Result<Vec<Preset>, ApiError> {
    let id = id.trim();
    if id.is_empty() {
        return Err(ApiError::new(
            400,
            "invalid_template",
            "Не указан ID шаблона.",
        ));
    }
    if preset::get(id).is_some() {
        return Err(ApiError::new(
            409,
            "builtin_immutable",
            "Встроенный шаблон нельзя удалить.",
        ));
    }
    let _guard = lock_store();
    let mut store = read_store_locked()?;
    let before = store.templates.len();
    store.templates.retain(|t| t.id != id);
    if store.templates.len() == before {
        return Err(ApiError::new(
            404,
            "not_found",
            "Пользовательский шаблон не найден.",
        ));
    }
    write_store_locked(&store)?;
    Ok(presets_from_store(&store))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn prompt_hash_tracks_prompt_fields_and_section_order() {
        let mut t = CustomTemplate {
            id: "c1".into(),
            label: "Суд".into(),
            short: "s1".into(),
            caution: String::new(),
            role: "секретарь".into(),
            domain: "Право".into(),
            protocol_mode: ProtocolMode::Strict,
            ignore_chatter: true,
            hide_empty: false,
            sensitive: false,
            sections: vec![
                CustomSection {
                    id: "a".into(),
                    title: "Доводы".into(),
                    hint: String::new(),
                    role: SectionRole::Plain,
                },
                CustomSection {
                    id: "b".into(),
                    title: "Определения".into(),
                    hint: "даты".into(),
                    role: SectionRole::Decision,
                },
            ],
        };
        let h1 = prompt_hash(&t);
        assert!(h1.starts_with("custom-v1-"));
        assert_eq!(h1.len(), "custom-v1-".len() + 12);
        t.short = "другой подзаголовок".into();
        assert_eq!(prompt_hash(&t), h1);
        t.sections.swap(0, 1);
        assert_ne!(prompt_hash(&t), h1);
    }

    #[test]
    fn parse_template_rejects_builtin_collisions_and_duplicate_sections() {
        let builtin = parse_template(&json!({
            "id": "meeting",
            "label": "Подмена",
            "sections": [{"title": "Тезисы", "role": "plain"}]
        }));
        assert_eq!(builtin.unwrap_err().code, "builtin_immutable");

        let dup = parse_template(&json!({
            "label": "Мой шаблон",
            "sections": [
                {"title": "Главное", "role": "plain"},
                {"title": " главное ", "role": "task"}
            ]
        }));
        assert_eq!(dup.unwrap_err().code, "invalid_template");
    }

    #[test]
    fn parse_template_accepts_extended_hint_limit() {
        let ok = parse_template(&json!({
            "label": "Мой шаблон",
            "sections": [{"title": "Главное", "hint": "я".repeat(MAX_HINT_CHARS)}]
        }))
        .expect("увеличенный лимит ориентира");
        assert_eq!(ok.sections[0].hint.chars().count(), MAX_HINT_CHARS);

        let multiline = parse_template(&json!({
            "label": "Мой шаблон",
            "sections": [{"title": "Главное", "hint": "строка один\nстрока два"}]
        }))
        .unwrap();
        assert_eq!(multiline.sections[0].hint, "строка один строка два");

        let long = parse_template(&json!({
            "label": "Мой шаблон",
            "sections": [{"title": "Главное", "hint": "я".repeat(MAX_HINT_CHARS + 1)}]
        }));
        assert_eq!(long.unwrap_err().code, "invalid_template");
    }
}
