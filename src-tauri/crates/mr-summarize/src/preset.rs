use std::borrow::Cow;

use serde::{Deserialize, Serialize};

use crate::error::SummaryError;

pub const CATALOG_VERSION: u32 = 2;
pub const PRESET_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PresetKind {
    #[default]
    Builtin,
    Methodology,
    Custom,
}

impl PresetKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => "builtin",
            Self::Methodology => "methodology",
            Self::Custom => "custom",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProtocolMode {
    #[default]
    Balanced,
    Qa,
    Strict,
}

impl ProtocolMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::Qa => "qa",
            Self::Strict => "strict",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SectionRole {
    Plain,
    Decision,
    Task,
    Status,
}

impl SectionRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Plain => "plain",
            Self::Decision => "decision",
            Self::Task => "task",
            Self::Status => "status",
        }
    }

    pub fn is_task(self) -> bool {
        matches!(self, Self::Task)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SectionSpec {
    pub id: Cow<'static, str>,
    pub title_ru: Cow<'static, str>,
    pub title_en: Cow<'static, str>,
    pub hint: Cow<'static, str>,
    pub role: SectionRole,
}

const fn sec(
    id: &'static str,
    ru: &'static str,
    en: &'static str,
    hint: &'static str,
    role: SectionRole,
) -> SectionSpec {
    SectionSpec {
        id: Cow::Borrowed(id),
        title_ru: Cow::Borrowed(ru),
        title_en: Cow::Borrowed(en),
        hint: Cow::Borrowed(hint),
        role,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preset {
    pub id: Cow<'static, str>,
    pub kind: PresetKind,
    pub label_ru: Cow<'static, str>,
    pub label_en: Cow<'static, str>,
    pub short_ru: Cow<'static, str>,
    pub short_en: Cow<'static, str>,
    pub caution_ru: Cow<'static, str>,
    pub caution_en: Cow<'static, str>,
    pub role: Cow<'static, str>,
    pub domain: Cow<'static, str>,
    pub protocol_mode: ProtocolMode,
    pub ignore_chatter: bool,
    pub hide_empty: bool,
    pub sensitive: bool,
    pub sections: Cow<'static, [SectionSpec]>,
    pub speaker_primary: Cow<'static, [Cow<'static, str>]>,
    pub speaker_secondary: Cow<'static, [Cow<'static, str>]>,
    pub prompt_version: Cow<'static, str>,
}

const MEETING_SECTIONS: &[SectionSpec] = &[
    sec(
        "brief",
        "Кратко",
        "Brief",
        "2–4 ключевых тезиса без повтора задач",
        SectionRole::Plain,
    ),
    sec(
        "decisions",
        "Решения",
        "Decisions",
        "Только явно согласованные договорённости",
        SectionRole::Decision,
    ),
    sec(
        "tasks",
        "Задачи",
        "Tasks",
        "Поручение, ответственный и срок",
        SectionRole::Task,
    ),
    sec(
        "questions",
        "Открытые вопросы",
        "Open questions",
        "Нерешённые развилки на будущее",
        SectionRole::Plain,
    ),
];
const SCRUM_SECTIONS: &[SectionSpec] = &[
    sec(
        "done",
        "Сделано",
        "Done",
        "Завершённые с прошлого стендапа дела",
        SectionRole::Status,
    ),
    sec(
        "in_progress",
        "В работе",
        "In progress",
        "Текущий фокус участников",
        SectionRole::Status,
    ),
    sec(
        "blockers",
        "Блокеры и риски",
        "Blockers and risks",
        "Что тормозит работу или требует помощи",
        SectionRole::Status,
    ),
    sec(
        "decisions",
        "Решения",
        "Decisions",
        "Согласованные изменения плана",
        SectionRole::Decision,
    ),
    sec(
        "tasks",
        "Задачи",
        "Tasks",
        "Новые поручения со сроком",
        SectionRole::Task,
    ),
];
const LEGAL_SECTIONS: &[SectionSpec] = &[
    sec(
        "substance",
        "Суть",
        "Substance",
        "Кратко: кто, что и по какому вопросу оспаривает",
        SectionRole::Plain,
    ),
    sec(
        "parties",
        "Стороны и роли",
        "Parties and roles",
        "Участники и их процессуальный статус",
        SectionRole::Plain,
    ),
    sec(
        "facts",
        "Факты и доводы",
        "Facts and arguments",
        "Отдельно позиции каждой стороны, не смешивая их",
        SectionRole::Plain,
    ),
    sec(
        "norms",
        "Нормы и ссылки",
        "Norms and references",
        "Статьи кодексов, номера актов и даты дословно",
        SectionRole::Plain,
    ),
    sec(
        "questions",
        "Вопросы к разбору",
        "Questions for review",
        "Что осталось уточнить или истребовать",
        SectionRole::Plain,
    ),
    sec(
        "next_steps",
        "Следующие шаги",
        "Next steps",
        "Назначенные даты заседаний, запросы и поручения",
        SectionRole::Task,
    ),
];
const LECTURE_SECTIONS: &[SectionSpec] = &[
    sec(
        "topic",
        "Тема и тезис",
        "Topic and thesis",
        "Основная тема и главная мысль лекции",
        SectionRole::Plain,
    ),
    sec(
        "concepts",
        "Ключевые понятия",
        "Key concepts",
        "Термины и их определения со слов лектора",
        SectionRole::Plain,
    ),
    sec(
        "structure",
        "Структура",
        "Structure",
        "Логические блоки и последовательность изложения",
        SectionRole::Plain,
    ),
    sec(
        "examples",
        "Примеры",
        "Examples",
        "Приведённые кейсы и иллюстрации",
        SectionRole::Plain,
    ),
    sec(
        "takeaways",
        "Что запомнить",
        "Takeaways",
        "Ключевые выводы материала",
        SectionRole::Plain,
    ),
    sec(
        "questions",
        "Вопросы",
        "Questions",
        "Заданные вопросы и открытые темы",
        SectionRole::Plain,
    ),
];
const PSYCHOLOGY_SECTIONS: &[SectionSpec] = &[
    sec(
        "topics",
        "Темы сессии",
        "Session topics",
        "Основные запросы и затронутые темы",
        SectionRole::Plain,
    ),
    sec(
        "client_words",
        "Слова клиента",
        "Client's words",
        "Ключевые формулировки и состояния со слов клиента",
        SectionRole::Plain,
    ),
    sec(
        "observations",
        "Наблюдения и гипотезы",
        "Observations and hypotheses",
        "Озвученные наблюдения и рабочие гипотезы",
        SectionRole::Plain,
    ),
    sec(
        "agreements",
        "Договорённости",
        "Agreements",
        "Согласованные рамки и договорённости",
        SectionRole::Decision,
    ),
    sec(
        "next_session",
        "К следующей сессии",
        "Next session",
        "Согласованные практики и дата следующего созвона",
        SectionRole::Task,
    ),
    sec(
        "open_topics",
        "Открытые темы",
        "Open topics",
        "Темы, оставленные на следующие встречи",
        SectionRole::Plain,
    ),
];
const PERSONAL_SECTIONS: &[SectionSpec] = &[
    sec(
        "about",
        "О чём запись",
        "About this recording",
        "Краткий контекст голосовой заметки",
        SectionRole::Plain,
    ),
    sec(
        "thoughts",
        "Мысли и выводы",
        "Thoughts and conclusions",
        "Основные рассуждения и личные выводы",
        SectionRole::Plain,
    ),
    sec(
        "decisions",
        "Решения",
        "Decisions",
        "Принятые для себя решения",
        SectionRole::Decision,
    ),
    sec(
        "todo",
        "Сделать",
        "To do",
        "Личные шаги и сроки",
        SectionRole::Task,
    ),
    sec(
        "questions",
        "Открытые вопросы",
        "Open questions",
        "Что нужно проверить или додумать",
        SectionRole::Plain,
    ),
];
const UNIVERSAL_SECTIONS: &[SectionSpec] = &[
    sec(
        "brief",
        "Кратко",
        "Brief",
        "2–4 главных тезиса разговора",
        SectionRole::Plain,
    ),
    sec(
        "main",
        "Главное",
        "Main points",
        "Ключевые факты и обсуждённые вопросы",
        SectionRole::Plain,
    ),
    sec(
        "decisions",
        "Решения и договорённости",
        "Decisions and agreements",
        "Явно согласованные договорённости",
        SectionRole::Decision,
    ),
    sec(
        "tasks",
        "Задачи",
        "Tasks",
        "Поручения, ответственные и сроки",
        SectionRole::Task,
    ),
    sec(
        "questions",
        "Открытые вопросы",
        "Open questions",
        "Что осталось невыясненным",
        SectionRole::Plain,
    ),
];
const SPIN_SECTIONS: &[SectionSpec] = &[
    sec(
        "situation",
        "S · Ситуация у клиента",
        "S · Situation",
        "Как устроен процесс сейчас, команда, инструменты и объёмы",
        SectionRole::Status,
    ),
    sec(
        "problem",
        "P · Проблемы и трудности",
        "P · Problem",
        "Только со слов клиента / собеседника: что тормозит работу",
        SectionRole::Plain,
    ),
    sec(
        "implication",
        "I · Последствия и потери",
        "I · Implication",
        "Время, деньги и риски при сохранении проблемы со слов собеседника",
        SectionRole::Plain,
    ),
    sec(
        "need_payoff",
        "N · Ожидаемая выгода",
        "N · Need-payoff",
        "Какой измеримый эффект хочет получить собеседник",
        SectionRole::Plain,
    ),
    sec(
        "next_steps",
        "Следующие шаги",
        "Next steps",
        "Договорённости, пилот, КП и ответственные со сроком",
        SectionRole::Task,
    ),
];
const STAR_SECTIONS: &[SectionSpec] = &[
    sec(
        "star_s",
        "S · Контекст и условия",
        "S · Situation",
        "Проект, масштаб и исходные ограничения кейса",
        SectionRole::Plain,
    ),
    sec(
        "star_t",
        "T · Поставленная задача",
        "T · Task",
        "Личная цель кандидата в том кейсе",
        SectionRole::Plain,
    ),
    sec(
        "star_a",
        "A · Личные действия",
        "A · Action",
        "Отделяй личный вклад («я») от командного («мы»)",
        SectionRole::Plain,
    ),
    sec(
        "star_r",
        "R · Результат и метрики",
        "R · Result",
        "Измеримый итог в цифрах и выводы без оценки личности",
        SectionRole::Plain,
    ),
];
const SOAP_SECTIONS: &[SectionSpec] = &[
    sec(
        "soap_s",
        "S · Жалобы и самочувствие",
        "S · Subjective",
        "Симптомы и длительность со слов пациента",
        SectionRole::Plain,
    ),
    sec(
        "soap_o",
        "O · Наблюдения и замеры",
        "O · Objective",
        "Озвученные замеры, осмотр и показатели дословно",
        SectionRole::Plain,
    ),
    sec(
        "soap_a",
        "A · Оценка специалиста",
        "A · Assessment",
        "Рабочая гипотеза, явно озвученная специалистом",
        SectionRole::Plain,
    ),
    sec(
        "soap_p",
        "P · План и контроль",
        "P · Plan",
        "Рекомендации и условия повторного визита",
        SectionRole::Plain,
    ),
];

pub static PRESETS: [Preset; 10] = [
    Preset {
        id: Cow::Borrowed("meeting"),
        kind: PresetKind::Builtin,
        label_ru: Cow::Borrowed("Встреча"),
        label_en: Cow::Borrowed("Meeting"),
        short_ru: Cow::Borrowed("Рабочая встреча"),
        short_en: Cow::Borrowed("Work meeting"),
        caution_ru: Cow::Borrowed("Проверьте имена, сроки и формулировки задач."),
        caution_en: Cow::Borrowed(
            "Check names, deadlines, and task wording against the linked utterances.",
        ),
        role: Cow::Borrowed("Ты — составитель протокола встречи."),
        domain: Cow::Borrowed("Сгруппируй обсуждение по темам, выдели решения, задачи и открытые вопросы; не пересказывай реплики подряд."),
        protocol_mode: ProtocolMode::Balanced,
        ignore_chatter: true,
        hide_empty: true,
        sensitive: false,
        sections: Cow::Borrowed(MEETING_SECTIONS),
        speaker_primary: Cow::Borrowed(&[]),
        speaker_secondary: Cow::Borrowed(&[]),
        prompt_version: Cow::Borrowed("meeting-v7"),
    },
    Preset {
        id: Cow::Borrowed("scrum"),
        kind: PresetKind::Builtin,
        label_ru: Cow::Borrowed("Скрам"),
        label_en: Cow::Borrowed("Scrum"),
        short_ru: Cow::Borrowed("Стендап и спринт"),
        short_en: Cow::Borrowed("Standup and sprint"),
        caution_ru: Cow::Borrowed("Сверьте статусы и блокеры."),
        caution_en: Cow::Borrowed("Verify statuses and blockers against the source utterances."),
        role: Cow::Borrowed("Ты — составитель протокола стендапа."),
        domain: Cow::Borrowed("Выдели выполненное, задачи в работе, реальные блокеры по проекту, принятые решения и новые задачи со сроками. Игнорируй проверку звука, ссылки на звонок и организационную болтовню."),
        protocol_mode: ProtocolMode::Balanced,
        ignore_chatter: true,
        hide_empty: true,
        sensitive: false,
        sections: Cow::Borrowed(SCRUM_SECTIONS),
        speaker_primary: Cow::Borrowed(&[]),
        speaker_secondary: Cow::Borrowed(&[]),
        prompt_version: Cow::Borrowed("scrum-v7"),
    },
    Preset {
        id: Cow::Borrowed("legal"),
        kind: PresetKind::Builtin,
        label_ru: Cow::Borrowed("Юридическая встреча"),
        label_en: Cow::Borrowed("Legal meeting"),
        short_ru: Cow::Borrowed("Заседание или консультация"),
        short_en: Cow::Borrowed("Hearing or consultation"),
        caution_ru: Cow::Borrowed("Это черновик, не юридическая консультация. Проверьте нормы, номера и формулировки."),
        caution_en: Cow::Borrowed("This is a draft, not legal advice. Verify norms, numbers, and wording against the source utterances."),
        role: Cow::Borrowed("Ты — составитель протокола юридического заседания или консультации."),
        domain: Cow::Borrowed("Фиксируй процессуальные позиции сторон, ходатайства, ссылки на статьи и акты, точные формулировки решений; слова судьи и юриста приоритетнее. Не путай заявленные требования сторон с вынесенным решением суда."),
        protocol_mode: ProtocolMode::Strict,
        ignore_chatter: true,
        hide_empty: true,
        sensitive: true,
        sections: Cow::Borrowed(LEGAL_SECTIONS),
        speaker_primary: Cow::Borrowed(&[
            Cow::Borrowed("судья"),
            Cow::Borrowed("юрист"),
            Cow::Borrowed("judge"),
            Cow::Borrowed("lawyer"),
        ]),
        speaker_secondary: Cow::Borrowed(&[]),
        prompt_version: Cow::Borrowed("legal-v7"),
    },
    Preset {
        id: Cow::Borrowed("lecture"),
        kind: PresetKind::Builtin,
        label_ru: Cow::Borrowed("Лекция"),
        label_en: Cow::Borrowed("Lecture"),
        short_ru: Cow::Borrowed("Лекция или вебинар"),
        short_en: Cow::Borrowed("Lecture or webinar"),
        caution_ru: Cow::Borrowed("Определения и примеры приведены по словам лектора."),
        caution_en: Cow::Borrowed("Definitions and examples follow the lecturer's words."),
        role: Cow::Borrowed("Ты — составитель конспекта лекции."),
        domain: Cow::Borrowed("Основной источник — лектор. Выдели главную тему, определения терминов и структуру материала; собери учебный конспект."),
        protocol_mode: ProtocolMode::Balanced,
        ignore_chatter: true,
        hide_empty: true,
        sensitive: false,
        sections: Cow::Borrowed(LECTURE_SECTIONS),
        speaker_primary: Cow::Borrowed(&[
            Cow::Borrowed("лектор"),
            Cow::Borrowed("преподаватель"),
            Cow::Borrowed("lecturer"),
            Cow::Borrowed("teacher"),
        ]),
        speaker_secondary: Cow::Borrowed(&[Cow::Borrowed("студент"), Cow::Borrowed("student")]),
        prompt_version: Cow::Borrowed("lecture-v7"),
    },
    Preset {
        id: Cow::Borrowed("psychology"),
        kind: PresetKind::Builtin,
        label_ru: Cow::Borrowed("Психологическая сессия"),
        label_en: Cow::Borrowed("Psychology session"),
        short_ru: Cow::Borrowed("Заметки о разговоре"),
        short_en: Cow::Borrowed("Conversation notes"),
        caution_ru: Cow::Borrowed("Это заметки о разговоре, не медицинская консультация и не диагноз. Проверьте формулировки."),
        caution_en: Cow::Borrowed("These are conversation notes, not medical advice or a diagnosis. Check the wording."),
        role: Cow::Borrowed("Ты — составитель заметок о психологической сессии."),
        domain: Cow::Borrowed("Фокус на состоянии, запросах и ключевых словах клиента, а также интервенциях и домашних заданиях терапевта."),
        protocol_mode: ProtocolMode::Strict,
        ignore_chatter: true,
        hide_empty: true,
        sensitive: true,
        sections: Cow::Borrowed(PSYCHOLOGY_SECTIONS),
        speaker_primary: Cow::Borrowed(&[Cow::Borrowed("клиент"), Cow::Borrowed("client")]),
        speaker_secondary: Cow::Borrowed(&[
            Cow::Borrowed("терапевт"),
            Cow::Borrowed("психолог"),
            Cow::Borrowed("therapist"),
            Cow::Borrowed("psychologist"),
        ]),
        prompt_version: Cow::Borrowed("psychology-v7"),
    },
    Preset {
        id: Cow::Borrowed("personal"),
        kind: PresetKind::Builtin,
        label_ru: Cow::Borrowed("Личные заметки"),
        label_en: Cow::Borrowed("Personal notes"),
        short_ru: Cow::Borrowed("Монолог или заметка"),
        short_en: Cow::Borrowed("Monologue or note"),
        caution_ru: Cow::Borrowed("Личные заметки. Проверьте, что смысл не искажён."),
        caution_en: Cow::Borrowed("Personal notes. Check that the meaning is not distorted."),
        role: Cow::Borrowed("Ты — составитель личных заметок."),
        domain: Cow::Borrowed("Сохрани ход мысли и личные выводы; это заметка, а не протокол встречи."),
        protocol_mode: ProtocolMode::Balanced,
        ignore_chatter: true,
        hide_empty: true,
        sensitive: false,
        sections: Cow::Borrowed(PERSONAL_SECTIONS),
        speaker_primary: Cow::Borrowed(&[]),
        speaker_secondary: Cow::Borrowed(&[]),
        prompt_version: Cow::Borrowed("personal-v7"),
    },
    Preset {
        id: Cow::Borrowed("universal"),
        kind: PresetKind::Builtin,
        label_ru: Cow::Borrowed("Универсальный"),
        label_en: Cow::Borrowed("Universal"),
        short_ru: Cow::Borrowed("Смешанный формат"),
        short_en: Cow::Borrowed("Mixed format"),
        caution_ru: Cow::Borrowed("Проверьте итоги."),
        caution_en: Cow::Borrowed("Check the summary against the linked utterances."),
        role: Cow::Borrowed("Ты — составитель протокола встречи."),
        domain: Cow::Borrowed("Сгруппируй материал по смыслу, выдели главное, решения и задачи."),
        protocol_mode: ProtocolMode::Balanced,
        ignore_chatter: true,
        hide_empty: true,
        sensitive: false,
        sections: Cow::Borrowed(UNIVERSAL_SECTIONS),
        speaker_primary: Cow::Borrowed(&[]),
        speaker_secondary: Cow::Borrowed(&[]),
        prompt_version: Cow::Borrowed("universal-v7"),
    },
    Preset {
        id: Cow::Borrowed("spin"),
        kind: PresetKind::Methodology,
        label_ru: Cow::Borrowed("SPIN-анализ продажи"),
        label_en: Cow::Borrowed("SPIN sales discovery"),
        short_ru: Cow::Borrowed("Ситуация, Проблема, Последствия, Выгода и шаги"),
        short_en: Cow::Borrowed("Situation, Problem, Implication, Need-payoff"),
        caution_ru: Cow::Borrowed("Проверьте, что проблемы и выгоды названы именно собеседником."),
        caution_en: Cow::Borrowed("Verify that problems and need-payoffs reflect the buyer's words."),
        role: Cow::Borrowed("Ты — аналитик B2B-переговоров по методике SPIN."),
        domain: Cow::Borrowed("Разбирает диалог с клиентом: Ситуация, Проблема, Последствия, Выгода и шаги."),
        protocol_mode: ProtocolMode::Qa,
        ignore_chatter: true,
        hide_empty: true,
        sensitive: false,
        sections: Cow::Borrowed(SPIN_SECTIONS),
        speaker_primary: Cow::Borrowed(&[]),
        speaker_secondary: Cow::Borrowed(&[]),
        prompt_version: Cow::Borrowed("spin-v1"),
    },
    Preset {
        id: Cow::Borrowed("star"),
        kind: PresetKind::Methodology,
        label_ru: Cow::Borrowed("STAR-разбор интервью"),
        label_en: Cow::Borrowed("STAR interview"),
        short_ru: Cow::Borrowed("Кейс кандидата: контекст, задача, действия, результат"),
        short_en: Cow::Borrowed("Behavioral interview: Situation, Task, Action, Result"),
        caution_ru: Cow::Borrowed("Черновик по словам кандидата. Без оценки личности — сверьте вклад и цифры."),
        caution_en: Cow::Borrowed("Draft summary of candidate statements only; no personality scoring."),
        role: Cow::Borrowed("Ты — секретарь структурированного интервью по методике STAR."),
        domain: Cow::Borrowed("Собирает кейс кандидата: контекст, задачу, личные действия и результат."),
        protocol_mode: ProtocolMode::Qa,
        ignore_chatter: true,
        hide_empty: true,
        sensitive: false,
        sections: Cow::Borrowed(STAR_SECTIONS),
        speaker_primary: Cow::Borrowed(&[]),
        speaker_secondary: Cow::Borrowed(&[]),
        prompt_version: Cow::Borrowed("star-v1"),
    },
    Preset {
        id: Cow::Borrowed("soap"),
        kind: PresetKind::Methodology,
        label_ru: Cow::Borrowed("SOAP-протокол приёма"),
        label_en: Cow::Borrowed("SOAP consultation"),
        short_ru: Cow::Borrowed("Жалобы, Объективно, Оценка, План"),
        short_en: Cow::Borrowed("Subjective, Objective, Assessment, Plan"),
        caution_ru: Cow::Borrowed("Это черновик протокола по схеме SOAP, а не медицинское заключение. Проверьте термины, показатели и назначения."),
        caution_en: Cow::Borrowed("This is a SOAP draft, not a medical record. Verify terms, measurements, and plan."),
        role: Cow::Borrowed("Ты — секретарь консультации в формате SOAP."),
        domain: Cow::Borrowed("Собирает черновик приёма по схеме Жалобы / Объективно / Оценка / План без постановки диагнозов от себя."),
        protocol_mode: ProtocolMode::Strict,
        ignore_chatter: true,
        hide_empty: true,
        sensitive: true,
        sections: Cow::Borrowed(SOAP_SECTIONS),
        speaker_primary: Cow::Borrowed(&[]),
        speaker_secondary: Cow::Borrowed(&[]),
        prompt_version: Cow::Borrowed("soap-v1"),
    },
];

pub fn all() -> &'static [Preset] {
    &PRESETS
}

pub fn get(id: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.id.as_ref() == id)
}

pub fn require(id: &str) -> Result<&'static Preset, SummaryError> {
    get(id).ok_or_else(|| SummaryError::InvalidPreset(id.to_owned()))
}

pub fn section<'a>(preset: &'a Preset, id: &str) -> Option<&'a SectionSpec> {
    preset.sections.iter().find(|s| s.id.as_ref() == id)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Detail {
    Short,
    Normal,
    Long,
}

impl Detail {
    pub const DEFAULT: Self = Self::Normal;

    pub fn parse(value: &str) -> Result<Self, SummaryError> {
        match value {
            "short" => Ok(Self::Short),
            "normal" => Ok(Self::Normal),
            "long" => Ok(Self::Long),
            other => Err(SummaryError::InvalidDetail(other.to_owned())),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Short => "short",
            Self::Normal => "normal",
            Self::Long => "long",
        }
    }

    pub fn max_tokens(self) -> u32 {
        match self {
            Self::Short => 768,
            Self::Normal => 1280,
            Self::Long => 1792,
        }
    }

    /// Возвращает `(всего_пунктов, лимит_кратко, лимит_вопросов)` с учётом длины записи.
    pub fn item_budget(self, transcript_chars: usize) -> (usize, usize, usize) {
        match self {
            Self::Short => (5, 4, 3),
            Self::Normal => {
                if transcript_chars >= 45_000 {
                    (18, 6, 4)
                } else if transcript_chars >= 25_000 {
                    (14, 5, 4)
                } else {
                    (10, 4, 3)
                }
            }
            Self::Long => {
                if transcript_chars >= 45_000 {
                    (28, 8, 5)
                } else if transcript_chars >= 25_000 {
                    (22, 7, 5)
                } else if transcript_chars >= 6_000 {
                    (18, 6, 4)
                } else {
                    (14, 5, 4)
                }
            }
        }
    }

    pub fn max_items(self) -> usize {
        self.item_budget(0).0
    }

    pub fn map_bullets(self) -> usize {
        match self {
            Self::Short => 3,
            Self::Normal => 5,
            Self::Long => 7,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seven_builtins_universal_last_plus_methodologies() {
        let builtins: Vec<_> = all()
            .iter()
            .filter(|p| p.kind == PresetKind::Builtin)
            .collect();
        assert_eq!(builtins.len(), 7);
        assert_eq!(builtins[6].id, "universal");
        assert_eq!(all().len(), 10);
        let mut ids: Vec<_> = all().iter().map(|p| p.id.as_ref()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 10);
    }

    #[test]
    fn sensitive_only_legal_psychology_and_soap() {
        for p in all() {
            assert_eq!(
                p.sensitive,
                matches!(p.id.as_ref(), "legal" | "psychology" | "soap"),
                "{}",
                p.id
            );
        }
    }

    #[test]
    fn sections_and_roles_follow_catalog() {
        let legal = get("legal").unwrap();
        assert_eq!(legal.sections[0].id, "substance");
        assert_eq!(legal.sections[0].role, SectionRole::Plain);
        assert_eq!(legal.sections[5].id, "next_steps");
        assert_eq!(legal.sections[5].role, SectionRole::Task);
        let lecture = get("lecture").unwrap();
        assert!(lecture
            .sections
            .iter()
            .all(|s| s.role == SectionRole::Plain));
        let scrum = get("scrum").unwrap();
        assert_eq!(scrum.sections[0].role, SectionRole::Status);
        assert_eq!(scrum.sections[3].role, SectionRole::Decision);
        assert_eq!(scrum.sections[4].role, SectionRole::Task);
        let star = get("star").unwrap();
        assert_eq!(star.kind, PresetKind::Methodology);
        assert!(star.sections.iter().all(|s| s.role == SectionRole::Plain));
    }

    #[test]
    fn prompt_versions_are_pinned() {
        for p in all() {
            assert!(p.prompt_version.starts_with(&format!("{}-v", p.id)));
            assert!(get(&p.id).is_some());
        }
        assert_eq!(get("meeting").unwrap().prompt_version, "meeting-v7");
        assert_eq!(get("universal").unwrap().prompt_version, "universal-v7");
        assert_eq!(get("legal").unwrap().prompt_version, "legal-v7");
        assert!(require("other").is_err());
    }

    #[test]
    fn detail_overrides_duration() {
        assert_eq!(Detail::Short.max_tokens(), 768);
        assert_eq!(Detail::Normal.max_tokens(), 1280);
        assert_eq!(Detail::Long.max_tokens(), 1792);
        assert!(matches!(Detail::parse("long"), Ok(Detail::Long)));
    }
}
