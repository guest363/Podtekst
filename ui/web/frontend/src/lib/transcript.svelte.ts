import type {
  ModelInfo,
  OkResponse,
  SpeakerInfo,
  SpeakerSample,
  SpeechMetrics,
  TranscriptData,
  Utterance,
} from './api'
import {
  baseName,
  encPath,
  fetchTranscriptMetrics,
  isCoreModel,
  isHttpStatus,
  isVideoPath,
  readJsonSafe,
  remainingMb,
} from './api'
import { errText, isAbortError, isTimeoutError, readLocal } from './guards.ts'
import { loadPeople } from './people.svelte.ts'
import { loadQueue, type QueueItem, queueState } from './queue.svelte.ts'
import { settings } from './settings.svelte.ts'
import { summaryStageText } from './summary-ui.ts'
import { toast } from './toast.svelte.ts'
import { emit, ui } from './ui.svelte.ts'

type TranscriptEditResponse = OkResponse & TranscriptData
type TranscribeStartResponse = OkResponse & {
  started?: boolean
  queued?: boolean
  position?: number
}
type ModelsResponse = { models?: ModelInfo[] }
type ModelCancelResponse = OkResponse & { cancelled?: boolean }
type EngineEvent = {
  type?: string
  file?: string
  pct?: number
  stage?: string
  message?: string
  done?: number
  total?: number
  model_id?: string
  ok?: boolean
  cancelled?: boolean
  error?: string
  queue?: QueueItem[]
  should_prompt_donate?: boolean
  phase?: string
  chunk?: number
  chunks?: number
}

export type NormalizedSpeaker = Omit<SpeakerInfo, 'samples'> & {
  key: string
  samples: SpeakerSample[]
}

type TranscriptState = {
  speakers: NormalizedSpeaker[]
  utterances: Utterance[]
  markdown: string
  rev: string
  hasText: boolean
  loading: boolean
  loadError: string
  extractVisible: boolean
  metrics: SpeechMetrics | null
  metricsLoading: boolean
  metricsError: string
}

export const transcript: TranscriptState = $state({
  speakers: [],
  utterances: [],
  markdown: '',
  rev: '',
  hasText: false,
  loading: false,
  loadError: '',
  extractVisible: false,
  metrics: null,
  metricsLoading: false,
  metricsError: '',
})

// Единственное состояние движка для всего UI (дека, модалка, настройки):
// ядро обрабатывает файлы по одному, поэтому прогресс и очередь должны
// выглядеть одинаково в любом месте интерфейса.
type EngineState = {
  running: boolean
  summaryRunning: boolean
  file: string
  msg: string
  pct: number
  summaryFile: string
  summaryMsg: string
  summaryPct: number
  downloading: Record<string, number>
}

export const engine: EngineState = $state({
  running: false,
  summaryRunning: false,
  file: '',
  msg: 'Обработка…',
  pct: 0,
  summaryFile: '',
  summaryMsg: '',
  summaryPct: 0,
  downloading: {},
})

let openSeq = 0
let openAbort: AbortController | null = null
let metricsToken = 0
let metricsAbort: AbortController | null = null

// Метрики идут секунды и не нужны, пока панель закрыта. Поэтому грузим их
// только по запросу панели, а поздний ответ не перебивает другой открытый файл.
const loadMetrics = async (rawPath: string): Promise<void> => {
  const token = ++metricsToken
  metricsAbort?.abort()
  const controller = new AbortController()
  metricsAbort = controller
  transcript.metricsLoading = true
  try {
    const metrics = await fetchTranscriptMetrics(rawPath, controller.signal)
    if (token !== metricsToken || rawPath !== ui.currentTranscriptPath) return
    transcript.metrics = metrics
    transcript.metricsError = ''
  } catch (e) {
    if (token !== metricsToken || isAbortError(e)) return
    transcript.metrics = null
    transcript.metricsError = isHttpStatus(e, 404)
      ? 'Для этой записи нет метрик.'
      : isTimeoutError(e)
        ? 'Сервер не ответил вовремя.'
        : errText(e)
  } finally {
    if (token === metricsToken) {
      transcript.metricsLoading = false
      if (metricsAbort === controller) metricsAbort = null
    }
  }
}

const resetMetrics = (): void => {
  metricsToken += 1
  metricsAbort?.abort()
  metricsAbort = null
  transcript.metrics = null
  transcript.metricsError = ''
  transcript.metricsLoading = false
}

export const ensureTranscriptMetrics = (): void => {
  if (!ui.currentTranscriptPath || transcript.metrics || transcript.metricsLoading) return
  void loadMetrics(ui.currentTranscriptPath)
}

export const reloadTranscriptMetrics = (): void => {
  if (ui.currentTranscriptPath) void loadMetrics(ui.currentTranscriptPath)
}

// Один человек — одна карточка: при слиянии/старых файлах склеиваем дубли
// и пересчитываем реплики по факту, чтобы шапка и панель совпадали мгновенно.
const normalizeSpeakers = (
  speakers: SpeakerInfo[],
  utterances: Utterance[],
): NormalizedSpeaker[] => {
  const byKey = new Map<string, { item: NormalizedSpeaker; aliases: Set<string> }>()
  for (const spk of speakers) {
    const rawName = (spk.name || '').trim()
    const matchedName = (spk.matched_name || '').trim()
    const key = (matchedName || rawName || 'Спикер').toLowerCase()
    let own = spk.samples?.length ? spk.samples : spk.sample ? [spk.sample] : []
    if (own.length === 0 && utterances.length > 0) {
      own = utterances
        .filter((u) => (u.speaker || '') === (spk.name || ''))
        .slice(0, 3)
        .map((u) => {
          const end = u.end ?? u.start
          return {
            start: u.start,
            end,
            dur: Math.max(0, end - u.start),
            text: u.text,
            full_text: u.text,
            channel: u.channel,
          }
        })
    }
    const existing = byKey.get(key)
    if (!existing) {
      const aliases = new Set<string>()
      if (rawName) aliases.add(rawName.toLowerCase())
      if (matchedName) aliases.add(matchedName.toLowerCase())
      byKey.set(key, {
        item: { ...spk, key, samples: [...own] },
        aliases,
      })
      continue
    }
    const { item: cur, aliases } = existing
    if (rawName) aliases.add(rawName.toLowerCase())
    if (matchedName) aliases.add(matchedName.toLowerCase())

    const seen = new Set(
      cur.samples.map((s) => (s.text || '').trim().toLowerCase()).filter(Boolean),
    )
    for (const s of own) {
      const text = (s.text || '').trim().toLowerCase()
      if (text && seen.has(text)) continue
      cur.samples.push(s)
      if (text) seen.add(text)
    }
    cur.utterances_count = (cur.utterances_count || 0) + (spk.utterances_count || 0)
    if (spk.matched) {
      cur.matched = true
      cur.matched_name = spk.matched_name || cur.matched_name
      cur.matched_pack_id = spk.matched_pack_id || cur.matched_pack_id
      cur.matched_pack_name = spk.matched_pack_name || cur.matched_pack_name
    }
    if (!cur.embedding && spk.embedding) cur.embedding = spk.embedding
    if ((!cur.candidates || cur.candidates.length === 0) && spk.candidates?.length) {
      cur.candidates = spk.candidates
    }
  }

  if (utterances.length > 0) {
    const uttCounts = new Map<string, number>()
    for (const u of utterances) {
      const spk = (u.speaker || 'Спикер').trim().toLowerCase()
      if (!spk) continue
      uttCounts.set(spk, (uttCounts.get(spk) ?? 0) + 1)
    }
    const out: NormalizedSpeaker[] = []
    for (const { item, aliases } of byKey.values()) {
      let count = 0
      for (const alias of aliases) {
        count += uttCounts.get(alias) ?? 0
      }
      if (count === 0) continue
      item.utterances_count = count
      out.push(item)
    }
    return out
  }

  return [...byKey.values()]
    .map((v) => v.item)
    .filter((spk) => (spk.utterances_count ?? 0) > 0 || spk.samples.length > 0)
}

export const openTranscriptFile = async (rawPath: string): Promise<void> => {
  const seq = ++openSeq
  openAbort?.abort()
  openAbort = new AbortController()
  transcript.speakers = []
  transcript.utterances = []
  transcript.markdown = ''
  transcript.rev = ''
  transcript.hasText = false
  transcript.loading = true
  transcript.loadError = ''
  transcript.extractVisible = isVideoPath(rawPath)
  resetMetrics()

  let d: TranscriptData
  try {
    const r = await fetch(`/api/transcript?file=${encPath(rawPath)}`, {
      signal: openAbort.signal,
    })
    if (seq !== openSeq) return
    if (!r.ok) {
      const e = await readJsonSafe<{ error?: string }>(r).catch(() => null)
      throw new Error(e?.error || `HTTP ${r.status}`)
    }
    d = await readJsonSafe<TranscriptData>(r)
  } catch (e) {
    if (seq !== openSeq || isAbortError(e)) return
    transcript.loading = false
    transcript.hasText = false
    transcript.loadError = `Не удалось загрузить расшифровку: ${errText(e)}`
    return
  }
  if (seq !== openSeq) return

  transcript.utterances = d.utterances || []
  transcript.speakers = normalizeSpeakers(d.speakers_info || [], transcript.utterances)
  transcript.markdown = d.markdown || ''
  transcript.rev = typeof d.rev === 'string' ? d.rev : ''
  transcript.hasText = Boolean(d.markdown?.trim() || transcript.utterances.length > 0)
  transcript.loading = false
}

// Сервер возвращает новое состояние расшифровки: применяем его сразу, без
// повторного GET, иначе текст в UI отстаёт на лишний запрос.
// `rawPath` обязателен: поздний ответ правки не должен подменить другую запись.
export const applyTranscriptState = (d: TranscriptData, rawPath: string): void => {
  if (rawPath !== ui.currentTranscriptPath) return
  const prevSpeakersCount = transcript.speakers.length
  if (Array.isArray(d.utterances)) transcript.utterances = d.utterances
  if (Array.isArray(d.speakers_info)) {
    transcript.speakers = normalizeSpeakers(d.speakers_info, transcript.utterances)
  } else if (Array.isArray(d.utterances)) {
    transcript.speakers = normalizeSpeakers(transcript.speakers, transcript.utterances)
  }
  if (typeof d.markdown === 'string') transcript.markdown = d.markdown
  if (typeof d.rev === 'string') transcript.rev = d.rev
  transcript.hasText = Boolean(transcript.markdown.trim() || transcript.utterances.length)
  resetMetrics()
  emit('transcript-edited')
  if (transcript.speakers.length !== prevSpeakersCount) {
    emit('recordings-changed')
  }
}

export const editTranscript = async (
  rawPath: string,
  change: { index?: number; text?: string; speaker?: string; old_speaker?: string },
): Promise<void> => {
  const r = await fetch('/api/transcript/edit', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ file: rawPath, rev: transcript.rev, ...change }),
  })
  const d = await readJsonSafe<TranscriptEditResponse>(r)
  if (r.status === 409) {
    // Правка относилась к прежней версии файла: показываем актуальный текст,
    // иначе следующая правка по индексу уйдёт не в ту реплику.
    if (rawPath === ui.currentTranscriptPath) await openTranscriptFile(rawPath)
    throw new Error(d.error || 'Расшифровка изменилась')
  }
  if (!r.ok || !d.ok) throw new Error(d.error || `HTTP ${r.status}`)
  applyTranscriptState(d, rawPath)
}

export const saveSpeakerVoiceprint = async (params: {
  oldName: string
  name: string
  embedding?: number[] | null
  sample?: { start: number; end: number; channel?: number | null }
  packId?: string
}): Promise<boolean> => {
  const finalName = params.name.trim()
  if (!finalName) {
    toast('Выберите человека из списка или впишите имя')
    return false
  }
  const path = ui.currentTranscriptPath
  try {
    const hasEmb = Boolean(params.embedding && params.embedding.length > 0)
    const r = await fetch('/api/voiceprints/save', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        name: finalName,
        pack_id: params.packId || undefined,
        embedding: hasEmb ? params.embedding : null,
        audio_file: path,
        old_name: params.oldName,
        sample_start: params.sample?.start,
        sample_end: params.sample ? Math.max(params.sample.start, params.sample.end) : undefined,
        sample_channel: params.sample?.channel,
      }),
    })
    const d = await readJsonSafe<
      TranscriptData & { ok?: boolean; error?: string; voiceprint_saved?: boolean }
    >(r)
    if (!d.ok) {
      toast(`Не удалось сохранить: ${d.error || 'неизвестная ошибка'}`, 'error')
      return false
    }
    if (d.voiceprint_saved || hasEmb) {
      toast(`Голос спикера «${params.oldName}» привязан к «${finalName}». Текст обновлён.`)
    } else {
      toast(`Спикер «${params.oldName}» переименован в «${finalName}». Участник сохранён.`)
    }
    if (Array.isArray(d.utterances)) applyTranscriptState(d, path)
    else if (path === ui.currentTranscriptPath) emit('transcript-reload')
    emit('voiceprints-changed')
    await loadPeople()
    return true
  } catch (e) {
    toast(`Сетевая ошибка: ${errText(e)}`, 'error')
    return false
  }
}

export const emptyHint = (): string => {
  // Критерий «ядра» — как в downloadAllCoreModels и app.svelte.
  const missingCore = settings.models.filter((m) => isCoreModel(m) && !m.is_installed)
  const base = ui.currentTranscriptIsVideo
    ? 'Расшифровка ещё не выполнялась. Звук из видео извлекается автоматически.'
    : 'Расшифровка ещё не выполнялась.'
  if (missingCore.length > 0) {
    return `${base} Для работы нужны модели: «Модели ИИ».`
  }
  return `${base} Нажмите «Запустить расшифровку».`
}

let evtSource: EventSource | null = null
let finishedAt = 0
let finishing = false

export const closeStreamIfIdle = (): void => {
  if (!engine.running && !engine.summaryRunning && Object.keys(engine.downloading).length === 0) {
    evtSource?.close()
    evtSource = null
  }
}

export const ensureStream = (): void => {
  if (evtSource) return
  if (!engine.running && !engine.summaryRunning && Object.keys(engine.downloading).length === 0)
    return
  evtSource = new EventSource('/api/transcribe_stream')
  evtSource.onmessage = (e: MessageEvent) => handleEngineEvent(e)
  evtSource.onerror = () => {
    // Если движок не работает, нет активных скачиваний и итогов — закрываем
    // стрим, чтобы браузер не крутил бесконечный реконнект каждые 3 секунды.
    if (!engine.running && !engine.summaryRunning && Object.keys(engine.downloading).length === 0) {
      evtSource?.close()
      evtSource = null
      return
    }
    // readyState CONNECTING — браузер переподключается сам, это не ошибка.
    // CLOSED — сервер недоступен окончательно.
    if (evtSource && evtSource.readyState === EventSource.CLOSED) {
      evtSource.close()
      evtSource = null
      if (engine.running) {
        engine.running = false
        toast('Соединение с движком потеряно. Повторите расшифровку.', 'error')
      }
      if (engine.summaryRunning) {
        engine.summaryRunning = false
      }
    }
  }
}

// Итог model-done по id: без него исчезновение прогресса неотличимо от успеха.
const downloadOutcome: Record<string, boolean> = {}
// Отмену храним отдельно от boolean-итога, чтобы пакетная очередь не шла к следующей модели.
const cancelledDownloads = new Set<string>()
const downloadWaiters = new Map<string, (ok: boolean) => void>()

export const wasDownloadCancelled = (modelId: string): boolean => cancelledDownloads.has(modelId)

export const cancelModelDownload = async (modelId: string): Promise<void> => {
  try {
    const r = await fetch('/api/models/cancel', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ model_id: modelId }),
    })
    const d = await readJsonSafe<ModelCancelResponse>(r)
    if (!r.ok || d.ok === false) {
      toast(`Не удалось отменить скачивание: ${d.error || `HTTP ${r.status}`}`, 'error')
      return
    }
    if (d.cancelled) cancelledDownloads.add(modelId)
  } catch (e) {
    toast(`Не удалось отменить скачивание: ${errText(e)}`, 'error')
  }
}

const handleEngineEvent = (e: MessageEvent): void => {
  let evt: EngineEvent
  try {
    evt = JSON.parse(e.data) as EngineEvent // SAFETY: контракт событий движка; поля проверяются по месту
  } catch {
    return
  }
  if (typeof evt.type === 'string' && evt.type.startsWith('summary-')) {
    if (evt.type === 'summary-stage') {
      if (!engine.summaryRunning) {
        engine.summaryPct = 0
        engine.summaryMsg = 'Собираю итоги…'
      }
      engine.summaryRunning = true
      engine.summaryFile = String(evt.file || engine.summaryFile || '')
      engine.summaryPct = Math.max(engine.summaryPct, Math.min(100, Number(evt.pct) || 0))
      engine.summaryMsg = summaryStageText(String(evt.phase || ''), evt.chunk, evt.chunks)
    } else if (evt.type === 'summary-done' || evt.type === 'summary-error') {
      engine.summaryRunning = false
      engine.summaryPct = 0
      engine.summaryMsg = ''
      engine.summaryFile = ''
    }
    emit('summary-event', evt)
    // Слушатель итогов снимает engine.summaryRunning синхронно; после
    // терминального события поток можно закрыть, если больше никто не работает.
    if (evt.type === 'summary-done' || evt.type === 'summary-error') closeStreamIfIdle()
    return
  }
  if (evt.type === 'queue') {
    if (Array.isArray(evt.queue)) {
      queueState.items = evt.queue
      queueState.total = queueState.running ? evt.queue.length + 1 : evt.queue.length
    }
    return
  }
  if (evt.type === 'stage' || evt.type === 'progress') {
    if (evt.stage === 'model-download') {
      if (evt.model_id && evt.pct !== undefined) {
        engine.downloading[evt.model_id] = Math.round(evt.pct)
      }
      return
    }
    if (evt.file && evt.file !== engine.file) {
      engine.file = evt.file
      engine.pct = 0
      queueState.currentFile = evt.file
    }
    engine.msg = evt.message || 'Обработка…'
    if (evt.pct !== undefined)
      engine.pct = Math.max(engine.pct, Math.max(5, Math.min(100, evt.pct)))
  } else if (evt.type === 'segment') {
    engine.msg = `Реплик распознано: ${evt.done || 0} из ${evt.total || 0}`
    if (evt.pct !== undefined) engine.pct = evt.pct
  } else if (evt.type === 'done') {
    finishEngine(String(evt.file || engine.file))
  } else if (evt.type === 'model-done') {
    const modelId = String(evt.model_id || '')
    const cancelled = !evt.ok && (evt.cancelled === true || cancelledDownloads.has(modelId))
    if (evt.ok) cancelledDownloads.delete(modelId)
    else if (cancelled) cancelledDownloads.add(modelId)
    downloadOutcome[modelId] = evt.ok === true
    delete engine.downloading[modelId]
    emit('models-changed')
    const model = settings.models.find((m) => m.id === modelId)
    const title = model?.title || modelId
    const quietPause =
      cancelled && downloadingCore.pausedForRecording && model !== undefined && isCoreModel(model)
    if (evt.ok) toast(`Модель «${title}» готова`)
    else if (cancelled && !quietPause) toast('Скачивание отменено')
    else if (!cancelled) {
      if (model && isCoreModel(model)) {
        downloadingCore.error = String(evt.error || '')
      }
      toast(`Ошибка модели: ${evt.error || ''}`, 'error')
    }
    closeStreamIfIdle()
    downloadWaiters.get(modelId)?.(evt.ok === true)
  } else if (evt.type === 'stats') {
    if (evt.should_prompt_donate) emit('support-changed')
  } else if (evt.type === 'error') {
    void loadQueue().then(() => {
      if (!queueState.running) {
        engine.running = false
        emit('transcription-idle')
        closeStreamIfIdle()
      }
    })
    toast(`Расшифровка прервана: ${evt.message || 'неизвестная ошибка'}`, 'error')
  }
}

const finishEngine = (donePath: string): void => {
  if (!engine.running || finishing) return
  finishing = true
  void loadQueue()
    .then(() => {
      if (!queueState.running) {
        engine.running = false
        engine.file = ''
        engine.pct = 100
        engine.msg = 'Расшифровка завершена'
        finishedAt = Date.now()
        closeStreamIfIdle()
        emit('transcription-idle')
      }
    })
    .finally(() => {
      finishing = false
    })
  emit('recordings-changed')
  emit('support-changed')
  if (!ui.transcriptOpen) toast(`Расшифровка «${baseName(donePath)}» завершена`)
  if (ui.transcriptOpen && donePath && donePath === ui.currentTranscriptPath) {
    void openTranscriptFile(donePath).then(() => emit('transcript-edited'))
  }
}

export const startTranscription = async (rawPath: string): Promise<void> => {
  try {
    const r = await fetch('/api/transcribe/start', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        file: rawPath,
        engine: 'auto',
      }),
    })
    const d = await readJsonSafe<TranscribeStartResponse>(r)
    if (!d.ok) throw new Error(d.error || 'движок отклонил запуск')
    if (d.started === false) {
      toast(
        d.queued
          ? `Запись добавлена в очередь (#${d.position})`
          : 'Эта запись уже расшифровывается',
      )
      await loadQueue()
      ensureStream()
      return
    }
  } catch (e) {
    toast(`Не удалось запустить расшифровку: ${errText(e)}`, 'error')
    return
  }
  engine.running = true
  engine.file = rawPath
  engine.msg = 'Подготовка к расшифровке…'
  engine.pct = 5
  await loadQueue()
  ensureStream()
}

/** Синхронизация с опросом /api/status: расшифровку могли запустить или
 *  завершить мимо этой страницы (авто-расшифровка после записи, CLI, IPC,
 *  сон телефона). 2 секунды после done игнорируем — флаг ядра снимается
 *  чуть позже самого события, иначе опрос «оживил» бы завершённую задачу. */
export const syncEngineFromStatus = (
  running: boolean,
  file: string,
  summary?: { active: boolean; file?: string; phase?: string; pct?: number },
): void => {
  if (summary?.active) {
    if (!engine.summaryRunning) {
      engine.summaryPct = 0
      engine.summaryMsg = 'Собираю итоги…'
    }
    engine.summaryRunning = true
    if (summary.file) engine.summaryFile = summary.file
    if (summary.pct !== undefined) {
      engine.summaryPct = Math.max(engine.summaryPct, Math.min(100, summary.pct))
    }
    if (summary.phase) {
      engine.summaryMsg = summaryStageText(summary.phase)
    }
    ensureStream()
  } else if (summary && !summary.active && engine.summaryRunning) {
    // Задача могла завершиться, пока SSE был потерян. Итоговый экран
    // обновится при следующем GET /api/summary.
    engine.summaryRunning = false
    engine.summaryPct = 0
    engine.summaryMsg = ''
    engine.summaryFile = ''
    closeStreamIfIdle()
  }
  if (running && !engine.running) {
    if (Date.now() - finishedAt < 2000) return
    engine.running = true
    engine.file = file
    engine.msg = 'Обработка…'
    if (engine.pct >= 100 || engine.pct === 0) engine.pct = 5
    void loadQueue()
    ensureStream()
  } else if (!running && engine.running) {
    finishEngine(engine.file)
  } else if (running && file && !engine.file) {
    engine.file = file
  }
}

type DownloadingCoreState = {
  active: boolean
  queued: string[]
  pausedByUser: boolean
  pausedForRecording: boolean
  failed: boolean
  error: string
  autoAttempted: boolean
  pendingTranscribeFile: string
}

const CORE_DL_PAUSED_KEY = 'mr_core_dl_paused'

export const downloadingCore: DownloadingCoreState = $state({
  active: false,
  queued: [],
  pausedByUser: typeof window !== 'undefined' && readLocal(CORE_DL_PAUSED_KEY) === '1',
  pausedForRecording: false,
  failed: false,
  error: '',
  autoAttempted: false,
  pendingTranscribeFile: '',
})

export const coreModelsProgress = (): {
  models: ModelInfo[]
  doneCount: number
  totalCount: number
  installed: boolean
  anyDownloading: boolean
  leftMb: number
  pct: number
} => {
  const models = settings.models.filter(isCoreModel)
  const totalCount = models.length
  const doneCount = models.filter((m) => m.is_installed).length
  const installed = totalCount > 0 && doneCount === totalCount
  const anyDownloading = models.some((m) => engine.downloading[m.id] !== undefined)
  const leftMb = models.reduce((s, m) => s + remainingMb(m), 0)
  let totalBytes = 0
  let doneBytes = 0
  let hasWeightedBytes = false
  for (const m of models) {
    const size = m.total_size_bytes || 0
    if (size > 0) {
      hasWeightedBytes = true
      totalBytes += size
      if (m.is_installed) {
        doneBytes += size
      } else {
        const dlPct = engine.downloading[m.id]
        const disk = Math.min(size, Math.max(0, m.on_disk_bytes || 0))
        doneBytes += dlPct !== undefined ? Math.max(disk, (size * dlPct) / 100) : disk
      }
    }
  }
  let pct = 0
  if (installed) {
    pct = 100
  } else if (hasWeightedBytes && totalBytes > 0) {
    pct = Math.min(99, Math.round((doneBytes / totalBytes) * 100))
  } else if (totalCount > 0) {
    let sum = 0
    for (const m of models) {
      if (m.is_installed) sum += 100
      else if (engine.downloading[m.id] !== undefined) sum += engine.downloading[m.id]
    }
    pct = Math.min(99, Math.round(sum / totalCount))
  }
  return { models, doneCount, totalCount, installed, anyDownloading, leftMb, pct }
}

const activeCoreIds = (): string[] =>
  Object.keys(engine.downloading).filter((id) => {
    const model = settings.models.find((m) => m.id === id)
    return model ? isCoreModel(model) : downloadingCore.queued.includes(id)
  })

export const pauseCoreDownloads = async (reason: 'user' | 'recording'): Promise<void> => {
  if (reason === 'user') {
    downloadingCore.pausedByUser = true
    try {
      localStorage.setItem(CORE_DL_PAUSED_KEY, '1')
    } catch {}
  } else {
    downloadingCore.pausedForRecording = true
  }
  const ids = activeCoreIds()
  await Promise.all(ids.map((id) => cancelModelDownload(id)))
  // Ждём освобождения серверного guard до старта записи, иначе бэкенд вернёт 409/гонку.
  const deadline = Date.now() + 2500
  while (Date.now() < deadline && (downloadingCore.active || activeCoreIds().length > 0)) {
    await new Promise<void>((resolve) => setTimeout(resolve, 100))
  }
}

export const resumeOrStartCoreDownloads = async (opts?: {
  auto?: boolean
  transcribeFile?: string
}): Promise<void> => {
  if (opts?.auto && (downloadingCore.pausedByUser || downloadingCore.active)) return
  if (!opts?.auto) {
    downloadingCore.pausedByUser = false
    try {
      localStorage.removeItem(CORE_DL_PAUSED_KEY)
    } catch {}
  }
  downloadingCore.pausedForRecording = false
  downloadingCore.failed = false
  downloadingCore.error = ''
  if (opts?.transcribeFile) {
    downloadingCore.pendingTranscribeFile = opts.transcribeFile
  }
  await downloadAllCoreModels()
}

export const downloadModel = async (m: ModelInfo): Promise<boolean> => {
  delete downloadOutcome[m.id]
  cancelledDownloads.delete(m.id)
  engine.downloading[m.id] = 0
  ensureStream()
  try {
    const r = await fetch('/api/models/update', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ model_id: m.id }),
    })
    const d = await readJsonSafe<OkResponse>(r)
    if (!d.ok) throw new Error(d.error || `HTTP ${r.status}`)
  } catch (e) {
    delete engine.downloading[m.id]
    closeStreamIfIdle()
    toast(`Не удалось запустить скачивание: ${errText(e)}`, 'error')
    return false
  }

  return new Promise<boolean>((resolve) => {
    let stall = 0
    let settled = false
    let pollTimer: ReturnType<typeof setTimeout> | undefined
    const lastPct = () => engine.downloading[m.id] ?? -1
    let prevPct = lastPct()
    const settle = (ok: boolean, notify = true): void => {
      if (settled) return
      settled = true
      if (pollTimer !== undefined) clearTimeout(pollTimer)
      downloadWaiters.delete(m.id)
      delete engine.downloading[m.id]
      delete downloadOutcome[m.id]
      closeStreamIfIdle()
      if (notify) emit('models-changed')
      resolve(ok)
    }
    downloadWaiters.set(m.id, (ok) => settle(ok, false))
    if (lastPct() === -1) {
      settle(downloadOutcome[m.id] === true, false)
      return
    }
    // Последовательный опрос вместо setInterval: при ответе дольше тика
    // интервалы наслаивались и счётчик «зависания» врал.
    const tick = async (): Promise<void> => {
      if (settled) return
      if (lastPct() === -1) {
        // Прогресс снят: итог пришёл событием model-done.
        settle(downloadOutcome[m.id] === true, false)
        return
      }
      if (lastPct() !== prevPct) {
        prevPct = lastPct()
        stall = 0
      } else if (++stall > 80) {
        // ~2 минуты без движения: отменяем на бэкенде, иначе следующая модель
        // стартует поверх живой загрузки.
        toast('Загрузка модели не отвечает: отменяю', 'error')
        // Отмена не должна сама подвесить загрузку: ждём её не дольше 3 с.
        let timedOut = false
        let timeoutId: ReturnType<typeof setTimeout> | undefined
        await Promise.race([
          cancelModelDownload(m.id),
          new Promise<void>((resolve) => {
            timeoutId = setTimeout(() => {
              timedOut = true
              resolve()
            }, 3000)
          }),
        ])
        if (timeoutId !== undefined) clearTimeout(timeoutId)
        // По таймауту тоже помечаем отмену, чтобы очередь не шла поверх зависшей загрузки.
        if (timedOut) cancelledDownloads.add(m.id)
        settle(false)
        return
      }
      try {
        const d = await readJsonSafe<ModelsResponse>(await fetch('/api/models'))
        if (settled) return
        const cur = (d.models || []).find((x) => x.id === m.id)
        if (cur?.is_installed && !cur.has_update && !cur.needs_reinstall) {
          settle(true)
          return
        }
      } catch {}
      if (!settled) pollTimer = setTimeout(() => void tick(), 1500)
    }
    pollTimer = setTimeout(() => void tick(), 1500)
  })
}

export const downloadAllCoreModels = async (): Promise<void> => {
  if (downloadingCore.active) return
  const allCore = settings.models.filter(isCoreModel)
  const core = allCore.filter((m) => !m.is_installed)
  if (core.length === 0) {
    if (allCore.length > 0 && downloadingCore.pendingTranscribeFile) {
      const file = downloadingCore.pendingTranscribeFile
      downloadingCore.pendingTranscribeFile = ''
      void startTranscription(file)
    }
    return
  }
  downloadingCore.active = true
  downloadingCore.queued = core.map((m) => m.id)
  let completedAll = true
  try {
    for (const m of core) {
      const fresh = settings.models.find((x) => x.id === m.id)
      if (fresh?.is_installed) {
        downloadingCore.queued = downloadingCore.queued.filter((id) => id !== m.id)
        continue
      }
      const ok = await downloadModel(m)
      downloadingCore.queued = downloadingCore.queued.filter((id) => id !== m.id)
      if (!ok) {
        completedAll = false
        if (!wasDownloadCancelled(m.id)) {
          downloadingCore.failed = true
        }
        break
      }
    }
  } finally {
    downloadingCore.active = false
    downloadingCore.queued = []
  }
  if (
    completedAll &&
    !downloadingCore.failed &&
    !downloadingCore.pausedByUser &&
    !downloadingCore.pausedForRecording &&
    downloadingCore.pendingTranscribeFile
  ) {
    const file = downloadingCore.pendingTranscribeFile
    downloadingCore.pendingTranscribeFile = ''
    void startTranscription(file)
  }
}
