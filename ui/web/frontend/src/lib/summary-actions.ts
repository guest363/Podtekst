import type {
  SummaryCancelResponse,
  SummaryClassifyResponse,
  SummaryDetail,
  SummaryGenerateResponse,
  SummaryGpuStatus,
  SummaryPreset,
  SummarySettings,
  SummaryTemplatePayload,
} from './api'
import { baseName } from './api'
import { buildComposedMarkdown, downloadMarkdown } from './export.ts'
import { errText } from './guards.ts'
import { apiJson, isMockMode, SummaryApiError } from './summary-api.ts'
import { finishGenerating, loadSummary, loadSummaryPresets, startTicker } from './summary-load.ts'
import { summaryState } from './summary-state.svelte.ts'
import { summaryErrorText, summaryPreset } from './summary-ui.ts'
import { copyText, toast, toastConfirm } from './toast.svelte.ts'
import { downloadModel, engine, ensureStream } from './transcript.svelte.ts'

export const saveSummarySettings = async (patch: Partial<SummarySettings>): Promise<void> => {
  const d = await apiJson<{ ok: boolean; settings: SummarySettings }>('/api/summary/settings', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(patch),
  })
  summaryState.settings = d.settings
  if (summaryState.file && summaryState.phase === 'suggest') {
    await loadSummary(summaryState.file, { silent: true })
  }
}

export const refreshSummaryGpu = async (): Promise<void> => {
  const d = await apiJson<SummaryGpuStatus>('/api/summary/gpu')
  summaryState.gpu = d
}

export const installSummaryGpu = async (): Promise<void> => {
  await apiJson('/api/summary/gpu/install', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: '{}',
  })
  await refreshSummaryGpu()
}

export const cancelSummaryGpu = async (): Promise<void> => {
  await apiJson('/api/summary/gpu/cancel', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: '{}',
  })
  await refreshSummaryGpu()
}

export const removeSummaryGpu = async (): Promise<void> => {
  const d = await apiJson<SummaryGpuStatus & { ok: boolean }>('/api/summary/gpu/remove', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: '{}',
  })
  summaryState.gpu = d
}

export const classifySummary = async (force = false): Promise<void> => {
  if (!summaryState.file || summaryState.capabilities?.classifier !== 'heuristic') return
  const d = await apiJson<SummaryClassifyResponse>('/api/summary/classify', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ file: summaryState.file, force }),
  })
  summaryState.classification = d.classification
  summaryState.sourceRev = d.source_rev || summaryState.sourceRev
}

const detail = (): SummaryDetail => {
  return summaryState.settings?.detail || 'normal'
}

const presetFor = (id: string): SummaryPreset | null => {
  return summaryPreset(id, summaryState.presets)
}

export const pickPreset = async (id: string): Promise<void> => {
  summaryState.pendingDowngrade = false
  summaryState.pendingForce = false
  summaryState.manualChoice = true
  summaryState.chosenPresetId = id
  summaryState.error = null
  if (
    engine.running ||
    (summaryState.blockReason &&
      summaryState.blockReason !== 'model_missing' &&
      summaryState.blockReason !== 'model_download')
  ) {
    summaryState.phase = summaryState.record ? 'result' : 'suggest'
    summaryState.expanded = true
    return
  }
  if (summaryState.model && !summaryState.model.is_installed) {
    summaryState.phase = 'suggest'
    summaryState.expanded = true
    return
  }
  const preset = presetFor(id)
  if (preset?.sensitive) {
    summaryState.pendingPresetId = id
    summaryState.pendingForce = Boolean(summaryState.record)
    summaryState.phase = 'confirm-sensitive'
    summaryState.expanded = true
    return
  }
  await generateSummary(id, { replace: false })
}

export const confirmSensitive = (): void => {
  const id = summaryState.pendingPresetId
  if (!id) return
  const allowDowngrade = summaryState.pendingDowngrade
  const force = summaryState.pendingForce
  summaryState.pendingPresetId = ''
  summaryState.pendingDowngrade = false
  summaryState.pendingForce = false
  void generateSummary(id, {
    confirmSensitive: true,
    allowDowngrade,
    replace: Boolean(summaryState.record),
    // Повторная сборка чувствительного шаблона обязана идти с force, иначе
    // свежий кэш того же шаблона сразу вернёт старый результат.
    force: force || Boolean(summaryState.record) || summaryState.stale || allowDowngrade,
  })
}

export const cancelSensitive = (): void => {
  summaryState.pendingPresetId = ''
  summaryState.pendingDowngrade = false
  summaryState.pendingForce = false
  summaryState.phase = summaryState.record ? 'result' : 'suggest'
  summaryState.expanded = true
}

export const generateSummary = async (
  presetId: string,
  opts: {
    force?: boolean
    confirmSensitive?: boolean
    replace?: boolean
    allowDowngrade?: boolean
    detail?: SummaryDetail
  } = {},
): Promise<void> => {
  const file = summaryState.file
  if (!file || summaryState.phase === 'generating') return
  const hardBlock = summaryState.blockReason
  const allowUnsupported = opts.allowDowngrade === true && hardBlock === 'unsupported'
  if (
    engine.running ||
    (hardBlock &&
      hardBlock !== 'model_missing' &&
      hardBlock !== 'model_download' &&
      !allowUnsupported)
  ) {
    summaryState.phase = summaryState.record ? 'result' : 'suggest'
    summaryState.expanded = true
    return
  }
  if (!summaryState.presets.length) await loadSummaryPresets()
  const preset = presetFor(presetId)
  if (!preset) {
    summaryState.phase = 'error'
    summaryState.error = {
      code: 'invalid_preset',
      message: summaryErrorText('invalid_preset'),
      scope: 'generate',
    }
    return
  }
  if (preset.sensitive && !opts.confirmSensitive) {
    summaryState.pendingPresetId = presetId
    summaryState.pendingForce = opts.force === true || Boolean(summaryState.record)
    summaryState.chosenPresetId = presetId
    summaryState.phase = 'confirm-sensitive'
    summaryState.expanded = true
    return
  }
  if (summaryState.record && !opts.replace && !opts.confirmSensitive) {
    toastConfirm(
      `Собрать итоги заново по шаблону «${preset.label}»? Текущий текст заменится.`,
      'Собрать',
      () => {
        void generateSummary(presetId, { force: true, replace: true, confirmSensitive: true })
      },
    )
    return
  }
  if (!summaryState.sourceRev) await loadSummary(file, { silent: true })
  if (!summaryState.sourceRev) {
    summaryState.phase = 'error'
    summaryState.error = {
      code: 'source_rev_required',
      message: summaryErrorText('source_rev_required'),
      scope: 'generate',
    }
    return
  }

  summaryState.chosenPresetId = presetId
  summaryState.pendingDowngrade = false
  summaryState.pendingForce = false
  summaryState.error = null
  summaryState.notice = ''
  summaryState.phase = 'generating'
  summaryState.expanded = true
  summaryState.generating = true
  summaryState.jobId = ''
  summaryState.jobFile = file
  summaryState.stage = 'Собираю итоги…'
  summaryState.pct = 0
  summaryState.elapsedSec = 0
  engine.summaryRunning = true
  engine.summaryPct = 0
  engine.summaryMsg = 'Собираю итоги…'
  engine.summaryFile = file
  if (!isMockMode()) ensureStream()
  startTicker()

  try {
    const d = await apiJson<SummaryGenerateResponse>('/api/summary/generate', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        file,
        preset_id: presetId,
        detail: opts.detail ?? detail(),
        source_rev: summaryState.sourceRev,
        // Новее-мажор заменяется только вместе с force.
        force: opts.force === true || opts.allowDowngrade === true,
        allow_downgrade: opts.allowDowngrade === true,
        ...(preset.sensitive ? { confirm_sensitive: true } : {}),
      }),
    })
    if (d.cached) {
      finishGenerating()
      await loadSummary(file, { openResult: true })
      return
    }
    if (!d.ok || !d.job_id) {
      throw new SummaryApiError('internal', 200, 'нет job_id')
    }
    summaryState.jobId = d.job_id
  } catch (e) {
    finishGenerating()
    summaryState.phase = 'error'
    summaryState.expanded = true
    const code = e instanceof SummaryApiError ? e.code : 'internal'
    summaryState.error = {
      code,
      message: summaryErrorText(code, errText(e)),
      scope: 'generate',
    }
  }
}

export const cancelSummary = async (): Promise<void> => {
  if (!summaryState.jobId) return
  summaryState.note = 'Останавливаю сборку…'
  try {
    const d = await apiJson<SummaryCancelResponse>('/api/summary/cancel', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ job_id: summaryState.jobId }),
    })
    if (!d.ok || !d.cancelled) summaryState.note = 'Задача уже завершилась.'
  } catch (e) {
    summaryState.note = `Не удалось остановить сборку: ${errText(e)}`
  }
}

export const retrySummary = async (opts: { detail?: SummaryDetail } = {}): Promise<void> => {
  if (summaryState.error?.code === 'schema_unsupported') {
    await rebuildInOldFormat()
    return
  }
  if (
    summaryState.file &&
    (summaryState.error?.code === 'stale_source' ||
      summaryState.error?.code === 'source_rev_required')
  ) {
    await loadSummary(summaryState.file, { silent: true })
  }
  const id =
    summaryState.chosenPresetId ||
    summaryState.record?.preset_id ||
    summaryState.settings?.default_preset ||
    ''
  if (!id) {
    summaryState.phase = 'suggest'
    summaryState.error = null
    summaryState.expanded = true
    return
  }
  const preset = presetFor(id)
  summaryState.error = null
  void generateSummary(id, {
    force: true,
    replace: true,
    detail: opts.detail,
    confirmSensitive: preset?.sensitive === true,
  })
}

/** Новее мажор артефакта: единственный путь замены — явные force + allow_downgrade. */
export const rebuildInOldFormat = async (): Promise<void> => {
  if (!summaryState.presets.length) await loadSummaryPresets()
  const id =
    summaryState.chosenPresetId ||
    summaryState.classification?.preset_id ||
    summaryState.settings?.default_preset ||
    summaryState.record?.preset_id ||
    ''
  if (!id) {
    summaryState.phase = 'suggest'
    summaryState.error = null
    summaryState.expanded = true
    return
  }
  summaryState.chosenPresetId = id
  summaryState.pendingDowngrade = true
  summaryState.error = null
  await generateSummary(id, {
    force: true,
    allowDowngrade: true,
    replace: true,
  })
}

export const updateStaleSummary = (): void => {
  const id = summaryState.record?.preset_id
  if (!id) return
  const preset = presetFor(id)
  summaryState.error = null
  void generateSummary(id, {
    force: true,
    replace: true,
    confirmSensitive: preset?.sensitive === true,
  })
}

export const showPreviousResult = (): void => {
  if (!summaryState.record) return
  summaryState.phase = 'result'
  summaryState.error = null
  summaryState.expanded = true
}

export const toggleSummary = (): void => {
  summaryState.expanded = !summaryState.expanded
}

export const retryLoad = (): void => {
  if (summaryState.file) void loadSummary(summaryState.file)
}

export const copySummary = async (): Promise<void> => {
  if (!summaryState.record) return
  if (await copyText(summaryState.record.markdown)) toast('Итоги скопированы')
  else toast('Не удалось скопировать', 'error')
}

export const exportSummary = async (transcriptMarkdown: string): Promise<void> => {
  const record = summaryState.record
  if (!record) return
  const stem =
    baseName(summaryState.file)
      .replace(/\.[^.]+$/, '')
      .trim() || 'Запись'
  await downloadMarkdown(
    `${stem} — итоги и расшифровка`,
    buildComposedMarkdown(record.markdown, transcriptMarkdown),
  )
}

export const downloadSummaryReranker = (): void => {
  const reranker = summaryState.reranker
  if (!reranker || engine.downloading[reranker.id] !== undefined) return
  void downloadModel(reranker).then((ok) => {
    if (ok && summaryState.file) void loadSummary(summaryState.file, { silent: true })
  })
}

export const summaryRerankerPct = (): number | null => {
  const id = summaryState.reranker?.id
  if (!id) return null
  const pct = engine.downloading[id]
  return pct === undefined ? null : pct
}

export const downloadSummaryModel = (): void => {
  const model = summaryState.model
  if (!model) return
  void downloadModel(model).then((ok) => {
    if (!ok) return
    if (summaryState.reranker && !summaryState.reranker.is_installed) {
      downloadSummaryReranker()
    }
    if (summaryState.file) void loadSummary(summaryState.file, { silent: true, openResult: true })
  })
}

export const summaryModelPct = (): number | null => {
  const id = summaryState.model?.id
  if (!id) return null
  const pct = engine.downloading[id]
  return pct === undefined ? null : pct
}

export const saveCustomTemplate = async (
  payload: SummaryTemplatePayload,
): Promise<SummaryPreset> => {
  const d = await apiJson<{ ok: boolean; preset: SummaryPreset; presets: SummaryPreset[] }>(
    '/api/summary/templates',
    {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload),
    },
  )
  if (Array.isArray(d.presets)) summaryState.presets = d.presets
  return d.preset
}

export const deleteCustomTemplate = async (id: string): Promise<void> => {
  const d = await apiJson<{ ok: boolean; presets: SummaryPreset[] }>(
    `/api/summary/templates?id=${encodeURIComponent(id)}`,
    { method: 'DELETE' },
  )
  if (Array.isArray(d.presets)) summaryState.presets = d.presets
  if (summaryState.settings?.default_preset === id) {
    summaryState.settings = { ...summaryState.settings, default_preset: null }
  }
}
