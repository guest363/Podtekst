import type { SummaryPresetsResponse, SummaryResponse, SummarySettingsResponse } from './api'
import { encPath } from './api'
import { isAbortError, isTimeoutError } from './guards.ts'
import { settings } from './settings.svelte.ts'
import { apiJson, isMockMode, SummaryApiError } from './summary-api.ts'
import { summaryState } from './summary-state.svelte.ts'
import { summaryErrorText, summaryExpectedError, summaryStageText } from './summary-ui.ts'
import { toast } from './toast.svelte.ts'
import { closeStreamIfIdle, engine, ensureStream, transcript } from './transcript.svelte.ts'
import { on } from './ui.svelte.ts'

let loadSeq = 0
let abort: AbortController | null = null
let ticker: ReturnType<typeof setInterval> | null = null
/// Сколько загрузок состояния ещё не завершилось: тикер не должен абортить их.
let inFlightLoads = 0

const stopTicker = (): void => {
  if (ticker) clearInterval(ticker)
  ticker = null
}

export const stopSummaryPolling = (): void => {
  stopTicker()
}

export const startTicker = (): void => {
  stopTicker()
  ticker = setInterval(() => {
    if (!summaryState.generating) return stopTicker()
    summaryState.elapsedSec += 1
    // Терминальное SSE-событие могло потеряться при переподключении:
    // раз в 3 секунды сверяемся с сохранённым состоянием.
    if (summaryState.elapsedSec % 3 === 0 && summaryState.file && inFlightLoads === 0) {
      void loadSummary(summaryState.file, { silent: true })
    }
  }, 1000)
}

export const finishGenerating = (): void => {
  summaryState.generating = false
  engine.summaryRunning = false
  engine.summaryPct = 0
  engine.summaryMsg = ''
  engine.summaryFile = ''
  stopTicker()
  if (!isMockMode()) closeStreamIfIdle()
}

const resetForFile = (): void => {
  stopTicker()
  summaryState.phase = 'loading'
  summaryState.record = null
  summaryState.classification = null
  summaryState.chosenPresetId = ''
  summaryState.pendingPresetId = ''
  summaryState.pendingDowngrade = false
  summaryState.pendingForce = false
  summaryState.stale = false
  summaryState.generating = false
  summaryState.jobId = ''
  summaryState.stage = ''
  summaryState.pct = 0
  summaryState.elapsedSec = 0
  summaryState.note = ''
  summaryState.notice = ''
  summaryState.error = null
  summaryState.blockReason = null
  summaryState.stateName = 'missing'
  summaryState.sourceRev = transcript.rev
}

const applyResponse = (d: SummaryResponse): void => {
  const wasGenerating = summaryState.generating
  const prevJobId = summaryState.jobId
  summaryState.settings = d.settings
  summaryState.model = d.model
  summaryState.reranker = d.reranker ?? summaryState.reranker
  summaryState.capabilities = d.capabilities
  summaryState.limits = d.limits
  summaryState.blockReason = d.state === 'unsupported' ? 'unsupported' : d.block_reason
  summaryState.stateName = d.state
  // d.source_rev приходит с диска и точнее transcript.rev, который мог устареть при переключении.
  summaryState.sourceRev = d.source_rev || transcript.rev || summaryState.sourceRev
  summaryState.record = d.summary
  summaryState.classification = d.classification
  summaryState.note = ''

  if (
    d.active &&
    (d.active.job_id === summaryState.jobId ||
      !d.active.file ||
      sameRecording(d.active.file, summaryState.file))
  ) {
    summaryState.phase = 'generating'
    summaryState.generating = true
    summaryState.jobId = d.active.job_id
    summaryState.stage = summaryStageText(d.active.phase, d.active.chunk, d.active.chunks)
    summaryState.pct = Math.max(summaryState.pct, Math.min(100, Number(d.active.pct) || 0))
    summaryState.elapsedSec = Math.max(0, Number(d.active.elapsed_sec) || 0)
    engine.summaryRunning = true
    engine.summaryPct = summaryState.pct
    engine.summaryMsg = summaryState.stage
    engine.summaryFile = d.active.file || summaryState.file
    if (!isMockMode()) ensureStream()
    if (!ticker) startTicker()
    return
  }

  if (d.active) {
    // Идёт сборка для другой записи: поток и глобальный флаг не трогаем.
    summaryState.generating = false
    summaryState.jobId = ''
    stopTicker()
    engine.summaryRunning = true
    engine.summaryPct = Math.max(0, Math.min(100, Number(d.active.pct) || 0))
    engine.summaryMsg = summaryStageText(d.active.phase, d.active.chunk, d.active.chunks)
    engine.summaryFile = d.active.file || ''
    if (!isMockMode()) ensureStream()
  } else {
    finishGenerating()
    if (wasGenerating && d.last_error && (!prevJobId || d.last_error.job_id === prevJobId)) {
      summaryState.phase = 'error'
      summaryState.jobId = ''
      summaryState.note = ''
      summaryState.error = {
        code: d.last_error.code,
        message: summaryErrorText(d.last_error.code),
        scope: 'generate',
      }
      return
    }
  }
  if (d.summary) {
    summaryState.phase = 'result'
    summaryState.notice = ''
    summaryState.stale = d.summary.source_rev !== (d.source_rev || summaryState.sourceRev)
    summaryState.chosenPresetId = d.summary.preset_id
    return
  }

  summaryState.phase = 'suggest'
  summaryState.stale = false
  if (wasGenerating) summaryState.notice = 'Сборка остановлена.'
  const suggested =
    d.capabilities.classifier === 'heuristic' && d.settings.auto_suggest
      ? d.classification?.preset_id || ''
      : ''
  summaryState.chosenPresetId = suggested || d.settings.default_preset || ''
}

export const loadSummary = async (
  file: string,
  opts: { openResult?: boolean; silent?: boolean } = {},
): Promise<void> => {
  if (!file) {
    summaryState.file = ''
    summaryState.phase = 'idle'
    return
  }
  const id = ++loadSeq
  abort?.abort()
  abort = new AbortController()
  inFlightLoads += 1
  const freshFile = summaryState.file !== file
  summaryState.file = file
  if (freshFile) resetForFile()
  else summaryState.sourceRev = transcript.rev || summaryState.sourceRev
  if (!opts.silent && !summaryState.record && summaryState.phase !== 'generating') {
    summaryState.phase = 'loading'
  }
  if (!opts.silent || summaryState.presets.length === 0) void loadSummaryPresets()
  try {
    const d = await apiJson<SummaryResponse>(`/api/summary?file=${encPath(file)}`, {
      signal: abort.signal,
    })
    if (id !== loadSeq) return
    applyResponse(d)
  } catch (e) {
    if (id !== loadSeq || isAbortError(e)) return
    const code = e instanceof SummaryApiError ? e.code : 'internal'
    if (code === 'summary_disabled') {
      settings.summaryFeature = false
      summaryState.phase = 'idle'
      return
    }
    if (summaryState.generating) {
      summaryState.note = 'Не удалось обновить состояние сборки. Повторяю…'
      return
    }
    summaryState.phase = 'error'
    summaryState.error = {
      code,
      message: summaryExpectedError(
        code,
        isTimeoutError(e)
          ? 'Сервер не ответил вовремя.'
          : e instanceof SummaryApiError
            ? e.message
            : undefined,
      ),
      scope: 'load',
    }
  } finally {
    inFlightLoads = Math.max(0, inFlightLoads - 1)
  }
}

export const loadSummaryPresets = async (force = false): Promise<void> => {
  if (!force && summaryState.presets.length > 0) return
  try {
    const d = await apiJson<SummaryPresetsResponse>('/api/summary/presets')
    if (Array.isArray(d.presets)) summaryState.presets = d.presets
  } catch {
    /* шаблоны догрузятся в настройках или при повторном открытии */
  }
}

export const loadSummarySettings = async (): Promise<void> => {
  const d = await apiJson<SummarySettingsResponse>('/api/summary/settings')
  summaryState.settings = d.settings
  summaryState.presets = Array.isArray(d.presets) ? d.presets : summaryState.presets
  summaryState.model = d.model
  summaryState.models = Array.isArray(d.models) ? d.models : []
  summaryState.reranker = d.reranker ?? null
  summaryState.capabilities = d.capabilities
  summaryState.gpu = d.gpu
  summaryState.qualitySupported = Boolean(d.quality_supported)
}

const pathKey = (file: string): string => {
  return file.replace(/\\/g, '/').replace(/^\/+|\/+$/g, '')
}

// Бэкенд отдаёт путь относительно save_dir, а UI открывает запись абсолютным
// путём из /api/recordings. Сравниваем хвост пути, пока job_id ещё неизвестен.
export const sameRecording = (a?: string | null, b?: string | null): boolean => {
  if (!a || !b) return false
  if (a === b) return true
  const x = pathKey(a)
  const y = pathKey(b)
  return x === y || x.endsWith(`/${y}`) || y.endsWith(`/${x}`)
}

const jobMatches = (evt: { job_id?: string; file?: string }): boolean => {
  if (evt.job_id && summaryState.jobId) return evt.job_id === summaryState.jobId
  return sameRecording(evt.file, summaryState.file)
}

const handleSummaryEvent = (evt: unknown): void => {
  // SAFETY: событие приходит от движка; поля читаются защитно ниже.
  const e = evt as {
    type?: string
    job_id?: string
    file?: string
    phase?: string
    pct?: number
    chunk?: number
    chunks?: number
    code?: string
  }
  if (!e || typeof e.type !== 'string') return
  if (e.type === 'summary-stage') {
    if (!jobMatches(e)) return
    if (!summaryState.jobId && e.job_id) summaryState.jobId = e.job_id
    if (summaryState.phase !== 'generating') {
      summaryState.phase = 'generating'
      summaryState.generating = true
      startTicker()
    }
    summaryState.stage = summaryStageText(e.phase || '', e.chunk, e.chunks)
    summaryState.pct = Math.max(summaryState.pct, Math.min(100, Number(e.pct) || 0))
    return
  }
  const mine = jobMatches(e)
  if (e.type === 'summary-done') {
    if (!mine) {
      toast('Итоги готовы')
      return
    }
    const wasOpen = summaryState.panelOpen
    finishGenerating()
    summaryState.jobId = ''
    void loadSummary(summaryState.file, { openResult: true }).then(() => {
      if (!wasOpen) toast('Итоги готовы')
    })
    return
  }
  if (e.type === 'summary-error') {
    if (!mine) {
      toast(summaryErrorText(e.code || 'internal'), 'error')
      return
    }
    finishGenerating()
    summaryState.jobId = ''
    if (e.code === 'cancelled') {
      summaryState.phase = summaryState.record ? 'result' : 'suggest'
      summaryState.notice = 'Сборка остановлена.'
      summaryState.error = null
      summaryState.note = ''
      return
    }
    summaryState.phase = 'error'
    summaryState.note = ''
    summaryState.error = {
      code: e.code || 'internal',
      message: summaryErrorText(e.code || 'internal'),
      scope: 'generate',
    }
  }
}

const markStaleFromTranscript = (): void => {
  if (transcript.rev) summaryState.sourceRev = transcript.rev
  else summaryState.sourceRev = ''
  if (
    summaryState.file &&
    (summaryState.blockReason === 'no_text' ||
      summaryState.blockReason === 'too_short' ||
      summaryState.blockReason === 'transcribing')
  ) {
    void loadSummary(summaryState.file, { silent: true })
    return
  }
  if (summaryState.record) {
    summaryState.stale = true
    return
  }
  if (
    summaryState.file &&
    summaryState.capabilities?.classifier === 'heuristic' &&
    summaryState.settings?.auto_suggest !== false
  ) {
    void loadSummary(summaryState.file, { silent: true })
  }
}

// Модульные слушатели регистрируются один раз: панель может перемонтироваться,
// а SSE-события и правки расшифровки обязаны доходить до одного состояния.
on('summary-event', handleSummaryEvent)
on('transcript-edited', markStaleFromTranscript)
on('transcription-idle', () => {
  if (summaryState.file && summaryState.blockReason === 'transcribing') {
    void loadSummary(summaryState.file, { silent: true })
  }
})
on('models-changed', () => {
  if (settings.summaryFeature === true) {
    void loadSummarySettings().catch(() => {})
  }
  if (!summaryState.file) return
  if (
    summaryState.blockReason === 'model_missing' ||
    summaryState.blockReason === 'model_download' ||
    summaryState.model?.is_installed === false ||
    summaryState.reranker?.is_installed === false
  ) {
    void loadSummary(summaryState.file, { silent: true })
  }
})
