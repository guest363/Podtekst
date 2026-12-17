//! Обёртка над словарём `mr-ml` и встроенные тематические пресеты (P3).

use serde::Serialize;

pub(crate) const MAX_HOTWORDS: usize = mr_ml::hotwords::MAX_HOTWORDS;

#[derive(Debug, Clone, Copy, Serialize)]
pub(crate) struct HotwordPreset {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub terms: &'static [&'static str],
}

const PRESETS: [HotwordPreset; 4] = [
    HotwordPreset {
        id: "it",
        name: "IT и разработка",
        description: "Архитектура, инфраструктура, Git, разработка",
        terms: &[
            "рест апи => REST API",
            "апи => API",
            "си ай си ди => CI/CD",
            "докер => Docker",
            "кубернетес => Kubernetes",
            "кубер => Kubernetes",
            "постгрес => PostgreSQL",
            "кликхаус => ClickHouse",
            "клик хаус => ClickHouse",
            "редис => Redis",
            "кафка => Kafka",
            "граф кью эль => GraphQL",
            "вебсокет => WebSocket",
            "джи ар пи си => gRPC",
            "эскуэль => SQL",
            "гитхаб => GitHub",
            "гит хаб => GitHub",
            "гитлаб => GitLab",
            "гит лаб => GitLab",
            "джира => Jira",
            "пул реквест => Pull Request",
            "мердж реквест => Merge Request",
            "код ревью => Code Review",
            "девопс => DevOps",
            "тайпскрипт => TypeScript",
            "джаваскрипт => JavaScript",
            "пайтон => Python",
            "джейсон => JSON",
            "кью эй => QA",
            "фича флаг => фича-флаг",
            "рефакторинг",
            "онбординг",
            "троттлинг",
            "профайлинг",
            "фреймворк",
            "микросервис",
            "эндпоинт",
            "пайплайн",
            "хотфикс",
            "оркестратор",
            "постгресс => PostgreSQL",
            "постгрис => PostgreSQL",
            "а п и => API",
            "эс кью эль => SQL",
            "си кью эль => SQL",
            "графкьюэль => GraphQL",
            "пулреквест => Pull Request",
            "пэ эр => PR",
            "гит => Git",
            "джи эс => JS",
            "пэ эйч пи => PHP",
            "си шарп => C#",
            "ю эр эл => URL",
            "дэ эн эс => DNS",
            "эс эс эйч => SSH",
            "ямл => YAML",
            "зум => Zoom",
            "слак => Slack",
            "клод => Claude",
            "антигравити => Antigravity",
            "самари => саммари",
            "джанго => Django",
            "монга => MongoDB",
            "асап => ASAP",
            "инциндент => инцидент",
            "диф => дифф",
            "кеш => кэш",
            "эндпойнт => эндпоинт",
            "беклог => бэклог",
            "мерж => мердж",
            "стендап",
            "ретро",
            "бэклог",
            "локалка",
            "джун",
            "сеньор",
            "тимлид",
            "фулстак",
            "тестировщик",
            "автотесты",
            "юнит тесты => юнит-тесты",
            "роллбек",
            "стейджинг",
            "легаси",
            "монолит",
            "графана => Grafana",
            "дашборд",
            "деплой",
            "билд",
            "ретрай",
            "алерт",
            "инстанс",
            "воркер",
            "конфиг",
        ],
    },
    HotwordPreset {
        id: "marketing",
        name: "Маркетинг и продажи",
        description: "Метрики, реклама, воронка, аналитика",
        terms: &[
            "ки пи ай => KPI",
            "кипиай => KPI",
            "рои => ROI",
            "роми => ROMI",
            "роас => ROAS",
            "эл ти ви => LTV",
            "элтиви => LTV",
            "си ти ар => CTR",
            "ситиар => CTR",
            "си пи си => CPC",
            "си пи эм => CPM",
            "си пи эй => CPA",
            "эй би тест => A/B-тест",
            "си ар эм => CRM",
            "црм => CRM",
            "би ту би => B2B",
            "битуби => B2B",
            "би ту си => B2C",
            "битуси => B2C",
            "эн пи эс => NPS",
            "ю ти эм => UTM",
            "эс и о => SEO",
            "эс эм эм => SMM",
            "си джей эм => CJM",
            "ерид => ERID",
            "о эр дэ => ОРД",
            "ретаргетинг",
            "маркетплейс",
            "мерчандайзинг",
            "бенчмаркинг",
            "франчайзинг",
            "дропшиппинг",
            "коллтрекинг",
            "аутсорсинг",
            "краудфандинг",
            "сторителлинг",
            "ребрендинг",
            "брендбук",
            "амбассадор",
            "инфлюенсер",
        ],
    },
    HotwordPreset {
        id: "law",
        name: "Право и договоры",
        description: "Договоры, кодексы, реестры, документооборот",
        terms: &[
            "эн ди эй => NDA",
            "эндиэй => NDA",
            "эс эл эй => SLA",
            "эсэлэй => SLA",
            "дью дилидженс => Due Diligence",
            "кей уай си => KYC",
            "эй эм эл => AML",
            "ай пи => IP",
            "форс мажор => форс-мажор",
            "ноу хау => ноу-хау",
            "де юре => де-юре",
            "де факто => де-факто",
            "контр агент => контрагент",
            "контрогент => контрагент",
            "суб подряд => субподряд",
            "суб аренда => субаренда",
            "доп соглашение => допсоглашение",
            "гос пошлина => госпошлина",
            "гос услуги => Госуслуги",
            "гос закупки => госзакупки",
            "эскроу счет => эскроу-счёт",
            "эн дэ эс => НДС",
            "эн дэ фэ эл => НДФЛ",
            "игрюл => ЕГРЮЛ",
            "игрип => ЕГРИП",
            "укеп => УКЭП",
            "правопреемник",
            "бенефициар",
            "индоссамент",
            "коносамент",
            "аккредитив",
            "сервитут",
            "овердрафт",
            "лизингодатель",
            "правообладатель",
            "соисполнитель",
            "грузополучатель",
        ],
    },
    HotwordPreset {
        id: "court",
        name: "Суды и процессы",
        description: "Заседания, иски, кодексы, банкротство",
        terms: &[
            "гэ пэ ка => ГПК",
            "а пэ ка => АПК",
            "у пэ ка => УПК",
            "ка а эс => КАС",
            "ко ап => КоАП",
            "каап => КоАП",
            "эр эф => РФ",
            "вэ эс эр эф => ВС РФ",
            "эс ка => СК",
            "ф эс эс пэ => ФССП",
            "о о о => ООО",
            "инн => ИНН",
            "снилс => СНИЛС",
            "е гэ эр эн => ЕГРН",
            "мрот => МРОТ",
            "у дэ о => УДО",
            "дэ эн ка => ДНК",
            "сизо => СИЗО",
            "эф зэ => ФЗ",
            "гэ ка => ГК",
            "у ка => УК",
        ],
    },
];

pub(crate) fn sanitize(raw: &[String]) -> Vec<String> {
    mr_ml::hotwords::sanitize_hotwords(raw)
}

pub(crate) fn presets() -> &'static [HotwordPreset] {
    &PRESETS
}

pub(crate) fn sanitize_preset_ids(raw: &[String]) -> Vec<String> {
    PRESETS
        .iter()
        .filter(|preset| raw.iter().any(|id| id == preset.id))
        .map(|preset| preset.id.to_string())
        .collect()
}

pub(crate) fn merge_with_presets(personal: &[String], active_preset_ids: &[String]) -> Vec<String> {
    let mut combined: Vec<String> = personal.to_vec();
    for preset in PRESETS
        .iter()
        .filter(|preset| active_preset_ids.iter().any(|id| id == preset.id))
    {
        combined.extend(preset.terms.iter().map(|term| (*term).to_string()));
    }
    mr_ml::hotwords::sanitize_effective_hotwords(&combined)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn presets_are_disjoint() {
        let mut unique = HashSet::new();
        for preset in presets() {
            assert!(!preset.terms.is_empty(), "пресет {}", preset.id);
            for term in preset.terms {
                assert!(unique.insert(*term), "дубль термина в пресетах: {term}");
            }
        }
    }

    #[test]
    fn merge_keeps_presets_beyond_500_and_prefers_personal() {
        let mut personal: Vec<String> = (0..499).map(|i| format!("личный{i}")).collect();
        personal.push("докер => docker".to_string());
        let active = vec![
            "law".to_string(),
            "it".to_string(),
            "marketing".to_string(),
            "court".to_string(),
        ];
        let sanitized_ids = sanitize_preset_ids(&active);
        assert_eq!(sanitized_ids, vec!["it", "marketing", "law", "court"]);

        let mut expected_unique: HashSet<String> = personal
            .iter()
            .map(|t| mr_ml::hotwords::normalize_term(t))
            .collect();
        for preset in presets() {
            for term in preset.terms {
                expected_unique.insert(mr_ml::hotwords::normalize_term(term));
            }
        }
        let merged = merge_with_presets(&personal, &sanitized_ids);
        assert_eq!(merged.len(), expected_unique.len());
        assert!(merged.iter().any(|t| t == "докер => docker"));
        assert!(!merged.iter().any(|t| t == "докер => Docker"));
        assert!(merged.iter().any(|t| t == "грузополучатель"));
    }
}
