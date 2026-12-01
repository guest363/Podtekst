// Production не импортирует: стенд включается только `?summary_mock=1`
// в dev-сборке, пока backend-маршруты /api/summary* ещё не подняты.

import type {
  SummaryClassification,
  SummaryGpuStatus,
  SummaryModelInfo,
  SummaryPreset,
  SummaryPresetSection,
  SummaryRecord,
  SummaryRerankerInfo,
  SummaryRole,
  SummarySettings,
} from './api'
import { isRecord } from './guards.ts'
import { emit } from './ui.svelte.ts'

const dsec = (
  id: string,
  title: string,
  role: SummaryRole = 'plain',
  hint = '',
): SummaryPresetSection => ({ id, title, role, hint })

const PRESETS: SummaryPreset[] = [
  {
    id: 'meeting',
    kind: 'builtin',
    editable: false,
    label: 'Встреча',
    short: 'Рабочая встреча, планёрка, созвон команды.',
    caution: 'Проверьте имена, сроки и формулировки задач.',
    domain: 'Сгруппируй обсуждение по темам, выдели решения, задачи и открытые вопросы.',
    protocol_mode: 'balanced',
    ignore_chatter: true,
    hide_empty: true,
    sections: ['brief', 'decisions', 'tasks', 'questions'],
    sections_detail: [
      {
        id: 'brief',
        title: 'Кратко',
        hint: '2–4 ключевых тезиса без повтора задач',
        role: 'plain',
      },
      {
        id: 'decisions',
        title: 'Решения',
        hint: 'Только явно согласованные договорённости',
        role: 'decision',
      },
      { id: 'tasks', title: 'Задачи', hint: 'Поручение, ответственный и срок', role: 'task' },
      {
        id: 'questions',
        title: 'Открытые вопросы',
        hint: 'Нерешённые развилки и вопросы',
        role: 'plain',
      },
    ],
    sensitive: false,
  },
  {
    id: 'scrum',
    kind: 'builtin',
    editable: false,
    label: 'Скрам',
    short: 'Короткая командная встреча: статус, блокеры, план.',
    caution: 'Сверьте статусы и блокеры.',
    protocol_mode: 'balanced',
    ignore_chatter: true,
    hide_empty: true,
    sections: ['done', 'in_progress', 'blockers', 'decisions', 'tasks'],
    sections_detail: [
      dsec('done', 'Сделано', 'status'),
      dsec('in_progress', 'В работе', 'status'),
      dsec('blockers', 'Блокеры', 'status'),
      dsec('decisions', 'Решения', 'decision'),
      dsec('tasks', 'Задачи', 'task'),
    ],
    sensitive: false,
  },
  {
    id: 'legal',
    kind: 'builtin',
    editable: false,
    label: 'Суд и юридическая консультация',
    short: 'Заседание, консультация или разбор дела.',
    caution: 'Это черновик, не юридическая консультация. Проверьте нормы, номера и формулировки.',
    protocol_mode: 'strict',
    ignore_chatter: true,
    hide_empty: true,
    sections: ['substance', 'parties', 'facts', 'norms', 'questions', 'next_steps'],
    sections_detail: [
      dsec('substance', 'Суть'),
      dsec('parties', 'Позиции сторон'),
      dsec('facts', 'Факты и доводы'),
      dsec('norms', 'Нормы и номера'),
      dsec('questions', 'Вопросы'),
      dsec('next_steps', 'Следующие шаги', 'task'),
    ],
    sensitive: true,
  },
  {
    id: 'lecture',
    kind: 'builtin',
    editable: false,
    label: 'Лекция',
    short: 'Учебное выступление, лекция или объяснение темы.',
    caution: 'Определения и примеры приведены по словам лектора.',
    protocol_mode: 'balanced',
    ignore_chatter: true,
    hide_empty: true,
    sections: ['topic', 'concepts', 'structure', 'examples', 'takeaways', 'questions'],
    sections_detail: [
      dsec('topic', 'Тема'),
      dsec('concepts', 'Определения и термины'),
      dsec('structure', 'Структура и аргументы'),
      dsec('examples', 'Примеры'),
      dsec('takeaways', 'Выводы'),
      dsec('questions', 'Вопросы'),
    ],
    sensitive: false,
  },
  {
    id: 'psychology',
    kind: 'builtin',
    editable: false,
    label: 'Психологическая сессия',
    short: 'Сессия или доверительный разговор.',
    caution:
      'Это заметки о разговоре, не медицинская консультация и не диагноз. Проверьте формулировки.',
    protocol_mode: 'balanced',
    ignore_chatter: true,
    hide_empty: true,
    sections: [
      'topics',
      'client_words',
      'observations',
      'agreements',
      'next_session',
      'open_topics',
    ],
    sections_detail: [
      dsec('topics', 'Темы разговора'),
      dsec('client_words', 'Слова и переживания'),
      dsec('observations', 'Наблюдения'),
      dsec('agreements', 'Договорённости'),
      dsec('next_session', 'На следующую встречу'),
      dsec('open_topics', 'Открытые вопросы'),
    ],
    sensitive: true,
  },
  {
    id: 'personal',
    kind: 'builtin',
    editable: false,
    label: 'Личные заметки',
    short: 'Монолог или заметка для себя: мысли, выводы, планы.',
    caution: 'Личные заметки. Проверьте, что смысл не искажён.',
    protocol_mode: 'balanced',
    ignore_chatter: true,
    hide_empty: true,
    sections: ['about', 'thoughts', 'decisions', 'todo', 'questions'],
    sections_detail: [
      dsec('about', 'О чём заметка'),
      dsec('thoughts', 'Мысли и выводы'),
      dsec('decisions', 'Решения', 'decision'),
      dsec('todo', 'Сделать', 'task'),
      dsec('questions', 'Открытые вопросы'),
    ],
    sensitive: false,
  },
  {
    id: 'universal',
    kind: 'builtin',
    editable: false,
    label: 'Универсальный',
    short: 'Если тип разговора непонятен или смешанный.',
    caution: 'Проверьте итоги.',
    protocol_mode: 'balanced',
    ignore_chatter: true,
    hide_empty: true,
    sections: ['brief', 'main', 'decisions', 'tasks', 'questions'],
    sections_detail: [
      dsec('brief', 'Кратко'),
      dsec('main', 'Главное'),
      dsec('decisions', 'Решения', 'decision'),
      dsec('tasks', 'Задачи', 'task'),
      dsec('questions', 'Открытые вопросы'),
    ],
    sensitive: false,
  },
  {
    id: 'spin',
    kind: 'methodology',
    editable: false,
    label: 'SPIN-анализ продажи',
    short: 'Разговор с клиентом: Ситуация, Проблема, Последствия, Выгода и шаги.',
    caution: 'Проверьте формулировки со слов клиента.',
    protocol_mode: 'qa',
    ignore_chatter: true,
    hide_empty: true,
    sections: ['situation', 'problem', 'implication', 'need_payoff', 'next_steps'],
    sections_detail: [
      {
        id: 'situation',
        title: 'S · Ситуация у клиента',
        hint: 'Текущий процесс и объёмы',
        role: 'status',
      },
      {
        id: 'problem',
        title: 'P · Проблемы и трудности',
        hint: 'Что тормозит работу',
        role: 'plain',
      },
      {
        id: 'implication',
        title: 'I · Последствия и потери',
        hint: 'Риски и потери времени',
        role: 'plain',
      },
      {
        id: 'need_payoff',
        title: 'N · Ожидаемая выгода',
        hint: 'Целевой результат клиента',
        role: 'plain',
      },
      { id: 'next_steps', title: 'Следующие шаги', hint: 'Договорённости и сроки', role: 'task' },
    ],
    sensitive: false,
  },
  {
    id: 'star',
    kind: 'methodology',
    editable: false,
    label: 'STAR-разбор интервью',
    short: 'Кейс собеседования: Контекст, Задача, Действия и Результат.',
    caution: 'Проверьте личный вклад кандидата.',
    protocol_mode: 'qa',
    ignore_chatter: true,
    hide_empty: true,
    sections: ['star_s', 'star_t', 'star_a', 'star_r'],
    sections_detail: [
      dsec('star_s', 'S · Контекст и условия', 'plain', 'Проект, масштаб и ограничения'),
      dsec('star_t', 'T · Поставленная задача', 'plain', 'Личная цель кандидата'),
      dsec('star_a', 'A · Личные действия', 'plain', 'Личный вклад без командного «мы»'),
      dsec('star_r', 'R · Результат и метрики', 'plain', 'Измеримый итог в цифрах'),
    ],
    sensitive: false,
  },
  {
    id: 'soap',
    kind: 'methodology',
    editable: false,
    label: 'SOAP-протокол приёма',
    short: 'Черновик приёма: Жалобы, Наблюдения, Оценка и План.',
    caution: 'Это черновик, не медицинское заключение.',
    protocol_mode: 'strict',
    ignore_chatter: true,
    hide_empty: true,
    sections: ['soap_s', 'soap_o', 'soap_a', 'soap_p'],
    sections_detail: [
      dsec('soap_s', 'S · Жалобы и самочувствие', 'plain', 'Со слов пациента'),
      dsec('soap_o', 'O · Наблюдения и замеры', 'plain', 'Замеры и показатели дословно'),
      dsec('soap_a', 'A · Оценка специалиста', 'plain', 'Озвученная гипотеза'),
      dsec('soap_p', 'P · План и контроль', 'plain', 'Рекомендации и контроль'),
    ],
    sensitive: true,
  },
]

const MODEL: SummaryModelInfo = {
  id: 'sum-ruadapt-qwen3-4b-instruct-q5km',
  kind: 'summary',
  title: 'RuadaptQwen3-4B Instruct (итоги, Q5_K_M)',
  version: '2507-q5km-1',
  installed_version: '2507-q5km-1',
  is_installed: true,
  total_size_bytes: 2878740608,
  on_disk_bytes: 2878740608,
  license: 'Apache-2.0',
  license_url: 'https://huggingface.co/RefalMachine/RuadaptQwen3-4B-Instruct-GGUF',
  source_url: 'https://huggingface.co/RefalMachine/RuadaptQwen3-4B-Instruct-GGUF',
  ram_mb: 5530,
  required_free_mb: 6656,
  context_tokens: 16384,
  min_system_ram_mb: 12288,
}

const RERANKER: SummaryRerankerInfo = {
  id: 'sum-bge-reranker-v2-m3-int8',
  kind: 'reranker',
  title: 'BGE-reranker-v2-m3 INT8 (сверка итогов)',
  version: '1.0-int8',
  installed_version: '1.0-int8',
  is_installed: true,
  total_size_bytes: 587809994,
  on_disk_bytes: 587809994,
  license: 'MIT',
  license_url: 'https://huggingface.co/BAAI/bge-reranker-v2-m3',
  source_url: 'https://huggingface.co/onnx-community/bge-reranker-v2-m3-ONNX',
  ram_mb: 900,
  required_free_mb: 1200,
  context_tokens: 8192,
  min_system_ram_mb: 4096,
}

const settings: SummarySettings = {
  auto_suggest: true,
  default_preset: null,
  detail: 'normal',
  gpu: 'auto',
}
const mocks: { gpu: SummaryGpuStatus } = {
  gpu: {
    supported: true,
    bundled: false,
    backend: 'vulkan',
    title: 'Vulkan (Intel, AMD, NVIDIA)',
    description: 'Ускорение итогов через Vulkan.',
    pack_id: 'linux-x86_64-vulkan',
    installed: false,
    has_update: false,
    device: 'Mock GPU',
    reason: 'not_installed',
    compressed_bytes: 35871160,
    installed_bytes: 41209848,
    min_free_mb: 256,
    license: 'MIT',
    license_url: 'https://github.com/ggml-org/llama.cpp/blob/master/LICENSE',
    installing: false,
    pct: 0,
    stage: '',
    error: null,
    error_code: null,
    cancelled: false,
  },
}
let record: SummaryRecord | null = null
let seq = 0
let job: {
  id: string
  file: string
  phase: string
  pct: number
  timers: number[]
  cancelled: boolean
} | null = null

const classification = (): SummaryClassification => {
  return {
    preset_id: 'meeting',
    confidence: 'high',
    alternatives: ['scrum', 'lecture'],
    signals: ['tasks', 'deadlines', 'decisions', 'multiple_speakers'],
    ambiguous: false,
    style: 'multi-party',
    language: 'ru',
    source_rev: 'mock-rev-1',
    classified_at: new Date().toISOString(),
    heuristic_version: 1,
    spec_version: 'classify-spec.v1',
    user_override: false,
  }
}

const buildMarkdown = (preset: SummaryPreset): string => {
  return [
    '# Итоги встречи',
    '',
    `**Шаблон:** «${preset.label}» · **Дата:** ${new Date().toLocaleString('ru-RU')} · **Модель:** ${MODEL.title}`,
    '',
    '## Кратко',
    '- Обсудили сроки запуска.',
    '',
    '## Решения',
    '- Запуск переносится на следующую неделю.',
    '',
    '## Задачи',
    '- Подготовить отчёт. — не назначен, до среды',
    '',
    'Итоги собраны локальной моделью. Проверьте имена, сроки и решения.',
  ].join('\n')
}

const buildRecord = (presetId: string, file: string): SummaryRecord => {
  const preset = PRESETS.find((p) => p.id === presetId) ?? PRESETS[0]
  return {
    id: `mock-summary-${seq}`,
    job_id: job?.id || `mock-job-${seq}`,
    file,
    preset_id: preset.id,
    preset_label: preset.label,
    model_id: MODEL.id,
    model_title: MODEL.title,
    created_at: new Date().toISOString(),
    duration_ms: 38000,
    source_rev: 'mock-rev-1',
    detail: settings.detail,
    language: 'ru',
    output_language: 'ru',
    sections: [
      {
        id: 'brief',
        title: 'Кратко',
        role: 'plain',
        items: [
          {
            text: 'Обсудили сроки запуска.',
            role: 'plain',
          },
        ],
      },
      {
        id: 'decisions',
        title: 'Решения',
        role: 'decision',
        items: [
          {
            text: 'Запуск переносится на следующую неделю.',
            role: 'decision',
            source_turns: [0, 1],
          },
        ],
      },
      {
        id: 'tasks',
        title: 'Задачи',
        role: 'task',
        items: [
          {
            text: 'Подготовить отчёт.',
            role: 'task',
            source_turns: [2],
            task: {
              assignee: null,
              deadline: 'до среды',
              deadline_source: 'extracted',
            },
          },
        ],
      },
    ],
    markdown: buildMarkdown(preset),
    truncated: false,
    warnings: [],
    schema: 'podtekst.summary/v1',
    schema_minor: 1,
  }
}

const clearJob = (): void => {
  if (job) for (const timer of job.timers) clearTimeout(timer)
  job = null
}

const emitStage = (phase: string, pct: number, chunk?: number, chunks?: number): void => {
  if (!job || job.cancelled) return
  job.phase = phase
  job.pct = pct
  emit('summary-event', {
    type: 'summary-stage',
    job_id: job.id,
    file: job.file,
    phase,
    pct,
    ...(chunk ? { chunk, chunks } : {}),
  })
}

const startJob = (file: string, presetId: string): { job_id: string; started: boolean } => {
  clearJob()
  seq += 1
  const id = `mock-job-${seq}`
  const timers: number[] = []
  job = { id, file, phase: 'load', pct: 0, timers, cancelled: false }
  const later = (ms: number, fn: () => void) => timers.push(window.setTimeout(fn, ms))
  later(120, () => emitStage('load', 8))
  later(600, () => emitStage('prepare', 18))
  later(1200, () => emitStage('map', 45, 1, 2))
  later(2000, () => emitStage('map', 62, 2, 2))
  later(2700, () => emitStage('reduce', 78))
  later(3200, () => emitStage('verify', 92))
  later(3800, () => {
    if (!job || job.cancelled) return
    record = buildRecord(presetId, file)
    const done = { type: 'summary-done', job_id: job.id, file, ok: true, summary_id: record.id }
    clearJob()
    emit('summary-event', done)
  })
  return { job_id: id, started: true }
}

const summaryResponse = (_file: string): unknown => {
  const active = job
    ? {
        job_id: job.id,
        file: job.file,
        phase: job.phase,
        pct: job.pct,
        elapsed_sec: 3,
      }
    : null
  return {
    ok: true,
    state: record ? 'fresh' : 'missing',
    source_rev: 'mock-rev-1',
    summary: record,
    classification: settings.auto_suggest ? classification() : null,
    settings,
    model: MODEL,
    reranker: RERANKER,
    busy: null,
    active,
    capabilities: { summary_supported: true, runtime: 'sidecar', classifier: 'heuristic' },
    limits: {
      max_chars: 180000,
      max_seconds: 7200,
      min_free_ram_mb: 6656,
      min_system_ram_mb: 12288,
      warn_chars: 400,
    },
    block_reason: null,
  }
}

const parseBody = (init?: RequestInit): Record<string, unknown> => {
  try {
    const parsed: unknown = JSON.parse(String(init?.body || '{}'))
    return isRecord(parsed) ? parsed : {}
  } catch {
    return {}
  }
}

export const request = async (path: string, init?: RequestInit): Promise<unknown> => {
  const url = new URL(path, 'http://mock.local')
  if (url.pathname === '/api/summary') {
    return summaryResponse(url.searchParams.get('file') || '')
  }
  if (url.pathname === '/api/summary/presets') {
    return { ok: true, catalog_version: 2, presets: PRESETS }
  }
  if (url.pathname === '/api/summary/templates') {
    if ((init?.method || 'GET') === 'DELETE') {
      const id = url.searchParams.get('id') || String(parseBody(init).id || '')
      const idx = PRESETS.findIndex((p) => p.id === id && p.editable)
      if (idx >= 0) PRESETS.splice(idx, 1)
      if (settings.default_preset === id) settings.default_preset = null
      return { ok: true, presets: PRESETS }
    }
    const body = parseBody(init)
    const id = typeof body.id === 'string' && body.id ? body.id : `custom-${Date.now()}`
    const sectionsRaw = Array.isArray(body.sections) ? body.sections : []
    const sections = sectionsRaw.filter(isRecord).map((s, i) => {
      const role: SummaryRole =
        s.role === 'decision' || s.role === 'task' || s.role === 'status' ? s.role : 'plain'
      return {
        id: typeof s.id === 'string' && s.id ? s.id : `sec_${i + 1}`,
        title: String(s.title || `Раздел ${i + 1}`),
        hint: String(s.hint || ''),
        role,
      }
    })
    const next: SummaryPreset = {
      id,
      kind: 'custom',
      editable: true,
      label: String(body.label || 'Новый шаблон'),
      short: String(body.short || body.domain || 'Пользовательский шаблон'),
      caution: String(body.caution || ''),
      domain: String(body.domain || ''),
      protocol_mode:
        body.protocol_mode === 'qa' || body.protocol_mode === 'strict'
          ? body.protocol_mode
          : 'balanced',
      ignore_chatter: body.ignore_chatter !== false,
      hide_empty: body.hide_empty !== false,
      sensitive: body.sensitive === true,
      sections: sections.map((s) => s.id),
      sections_detail: sections,
    }
    const pos = PRESETS.findIndex((p) => p.id === id)
    if (pos >= 0) PRESETS[pos] = next
    else PRESETS.push(next)
    return { ok: true, preset: next, presets: PRESETS }
  }
  if (url.pathname === '/api/summary/settings') {
    if ((init?.method || 'GET') === 'POST') {
      const body = parseBody(init)
      if (typeof body.auto_suggest === 'boolean') settings.auto_suggest = body.auto_suggest
      if (body.default_preset === null || typeof body.default_preset === 'string') {
        settings.default_preset = body.default_preset
      }
      if (body.detail === 'short' || body.detail === 'normal' || body.detail === 'long') {
        settings.detail = body.detail
      }
      if (body.gpu === 'auto' || body.gpu === 'off') settings.gpu = body.gpu
    }
    return {
      ok: true,
      settings,
      presets: PRESETS,
      model: MODEL,
      reranker: RERANKER,
      capabilities: { summary_supported: true, runtime: 'sidecar', classifier: 'heuristic' },
      gpu: mocks.gpu,
    }
  }
  if (url.pathname === '/api/summary/gpu') {
    return { ok: true, ...mocks.gpu }
  }
  if (url.pathname === '/api/summary/gpu/install') {
    mocks.gpu.installed = true
    mocks.gpu.reason = null
    return { ok: true, started: true }
  }
  if (url.pathname === '/api/summary/gpu/cancel') {
    return { ok: true, cancelled: false }
  }
  if (url.pathname === '/api/summary/gpu/remove') {
    mocks.gpu.installed = false
    return { ok: true, ...mocks.gpu }
  }
  if (url.pathname === '/api/summary/classify') {
    return {
      ok: true,
      classification: classification(),
      source_rev: 'mock-rev-1',
      cache_hit: false,
    }
  }
  if (url.pathname === '/api/summary/generate') {
    const body = parseBody(init)
    return { ok: true, ...startJob(String(body.file || ''), String(body.preset_id || 'meeting')) }
  }
  if (url.pathname === '/api/summary/cancel') {
    if (!job) return { ok: true, cancelled: false }
    const current = job
    current.cancelled = true
    clearJob()
    emit('summary-event', {
      type: 'summary-error',
      job_id: current.id,
      file: current.file,
      code: 'cancelled',
      phase: current.phase,
      retryable: false,
    })
    return { ok: true, cancelled: true }
  }
  return { ok: false, code: 'internal', error: 'mock: unknown route' }
}
