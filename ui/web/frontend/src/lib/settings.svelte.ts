import type { ModelInfo, SummarySettingsResponse, Voicepack } from './api'
import { readJsonSafe } from './api'
import { errText, isRecord } from './guards.ts'
import { loadPeople, peopleState } from './people.svelte.ts'
import { summaryState } from './summary-state.svelte.ts'
import { loadSystem, runChecks, system } from './system.svelte.ts'
import { toast, toastConfirm } from './toast.svelte.ts'

export type AutoDetectMode = 'off' | 'notify' | 'auto'
export type AutoDetectCapability = 'process' | 'device_only' | 'unsupported'
export type AutoDetectPrompt = { id: string; app: string }
export type HotwordPreset = { id: string; name: string; description: string; terms: string[] }

type StatusResponse = {
  platform?: string
  features?: { summary?: boolean }
  device?: { has_system_audio?: boolean }
  system_audio_permission?: boolean
  ffmpeg?: Record<string, unknown>
  auto_detect?: unknown
}

type SummaryFeatureProbe = Partial<SummarySettingsResponse> & {
  ok?: boolean
  code?: string
}

type TranscribeAutoResponse = { enabled?: boolean }
type AutoDetectResponse = {
  ok?: boolean
  mode?: string
  supported?: boolean
  capability?: string
  error?: string
}
type RecordModeResponse = { mode?: 'mix' | 'split'; explicit?: boolean }
type VoicepacksResponse = { ok?: boolean; packs?: Voicepack[] }
type ModelsResponse = { ok?: boolean; models?: ModelInfo[]; manifest_updated_at?: string }
type HotwordsResponse = {
  ok?: boolean
  error?: string
  hotwords?: unknown[]
  ctc_enabled?: boolean
  active_presets?: unknown[]
  presets?: unknown[]
}
type ExportPackResponse = { ok?: boolean; path?: string; error?: string }
type ImportPackResponse = { ok?: boolean; pack?: { name?: string }; error?: string }
type OkResponse = { ok?: boolean; error?: string; code?: string }

type SettingsState = {
  models: ModelInfo[]
  newPackName: string
  recordMode: 'split' | 'mix'
  platform: string
  systemAudio: boolean
  systemAudioPermission: boolean
  autoTranscribe: boolean
  autoDetectMode: AutoDetectMode
  autoDetectSupported: boolean
  autoDetectCapability: AutoDetectCapability
  autoRecording: boolean
  autoDetectPrompt: AutoDetectPrompt | null
  hotwords: string[]
  hotwordPresets: HotwordPreset[]
  activeHotwordPresets: string[]
  ctcEnabled: boolean
  hotwordsLoaded: boolean
  summaryFeature: boolean | null
  manifestUpdatedAt: string
}

export const settings: SettingsState = $state({
  models: [],
  newPackName: '',
  recordMode: 'split',
  platform: '',
  systemAudio: false,
  systemAudioPermission: true,
  autoTranscribe: true,
  autoDetectMode: 'off',
  autoDetectSupported: false,
  autoDetectCapability: 'unsupported',
  autoRecording: false,
  autoDetectPrompt: null,
  hotwords: [],
  hotwordPresets: [],
  activeHotwordPresets: [],
  ctcEnabled: true,
  hotwordsLoaded: false,
  summaryFeature: null,
  manifestUpdatedAt: '',
})

const parseAutoDetectMode = (value: unknown): AutoDetectMode | null =>
  value === 'off' || value === 'notify' || value === 'auto' ? value : null

const parseAutoDetectCapability = (value: unknown): AutoDetectCapability | null =>
  value === 'process' || value === 'device_only' || value === 'unsupported' ? value : null

let autoDetectSaveSeq = 0
let autoDetectInFlight = 0
let dismissedPromptId: string | null = null

export const syncAutoDetectStatus = (raw: unknown): void => {
  if (!isRecord(raw)) return
  if (typeof raw.supported === 'boolean') settings.autoDetectSupported = raw.supported
  const capability = parseAutoDetectCapability(raw.capability)
  if (capability) settings.autoDetectCapability = capability
  const mode = parseAutoDetectMode(raw.mode)
  if (mode && autoDetectInFlight === 0) settings.autoDetectMode = mode
  if (typeof raw.auto_recording === 'boolean') settings.autoRecording = raw.auto_recording
  if (raw.prompt === null) {
    dismissedPromptId = null
    settings.autoDetectPrompt = null
  } else if (
    isRecord(raw.prompt) &&
    typeof raw.prompt.id === 'string' &&
    typeof raw.prompt.app === 'string'
  ) {
    if (raw.prompt.id !== dismissedPromptId) {
      dismissedPromptId = null
      settings.autoDetectPrompt = { id: raw.prompt.id, app: raw.prompt.app }
    }
  }
}

export const loadAutoDetect = async (): Promise<void> => {
  try {
    const d = await readJsonSafe<AutoDetectResponse>(await fetch('/api/record/auto_detect'))
    syncAutoDetectStatus(d)
  } catch {}
}

export const refreshAutoDetectStatus = async (): Promise<void> => {
  try {
    const st = await readJsonSafe<StatusResponse>(await fetch('/api/status'))
    syncAutoDetectStatus(st.auto_detect)
  } catch {}
}

export const setAutoDetectMode = async (mode: AutoDetectMode): Promise<boolean> => {
  const previous = settings.autoDetectMode
  settings.autoDetectMode = mode
  if (mode !== 'notify') settings.autoDetectPrompt = null
  const seq = ++autoDetectSaveSeq
  autoDetectInFlight += 1
  try {
    const r = await fetch('/api/record/auto_detect', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ mode }),
    })
    const d = await readJsonSafe<AutoDetectResponse>(r)
    if (seq !== autoDetectSaveSeq) return true
    if (!r.ok || d.ok === false) {
      settings.autoDetectMode = previous
      toast(d.error || 'Не удалось сохранить автоопределение звонков', 'error')
      return false
    }
    const saved = parseAutoDetectMode(d.mode)
    if (saved) settings.autoDetectMode = saved
    return true
  } catch (e) {
    if (seq !== autoDetectSaveSeq) return false
    settings.autoDetectMode = previous
    toast(`Не удалось сохранить автоопределение звонков: ${errText(e)}`, 'error')
    return false
  } finally {
    autoDetectInFlight -= 1
  }
}

export const clearAutoDetectPrompt = (): void => {
  if (settings.autoDetectPrompt) {
    dismissedPromptId = settings.autoDetectPrompt.id
  }
  settings.autoDetectPrompt = null
}

export const dismissAutoDetectPrompt = async (): Promise<void> => {
  clearAutoDetectPrompt()
  try {
    await fetch('/api/record/auto_detect/dismiss', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: '{}',
    })
  } catch {}
}

export const loadSummaryFeature = async (): Promise<void> => {
  if (settings.summaryFeature !== null) return
  try {
    const st = await readJsonSafe<StatusResponse>(await fetch('/api/status'))
    if (st?.features && typeof st.features.summary === 'boolean' && !st.features.summary) {
      settings.summaryFeature = false
      return
    }
  } catch {
    /* статус недоступен — проверим сам маршрут итогов */
  }
  try {
    const d = await readJsonSafe<SummaryFeatureProbe>(await fetch('/api/summary/settings'))
    if (d?.ok === false) {
      settings.summaryFeature = d.code !== 'summary_disabled'
      return
    }
    if (d?.settings) summaryState.settings = d.settings
    if (Array.isArray(d?.presets)) summaryState.presets = d.presets
    if (d?.model !== undefined) summaryState.model = d.model
    if (d?.reranker !== undefined) summaryState.reranker = d.reranker ?? null
    if (d?.capabilities) summaryState.capabilities = d.capabilities
    if (d?.gpu) summaryState.gpu = d.gpu
    settings.summaryFeature = d?.capabilities?.summary_supported !== false
  } catch {
    // Старый/недоступный бэкенд: не прячем итоги из-за сбоя проверки.
    settings.summaryFeature = true
  }
}

export const loadAutoTranscribe = async (): Promise<void> => {
  try {
    const d = await readJsonSafe<TranscribeAutoResponse>(await fetch('/api/transcribe/auto'))
    settings.autoTranscribe = d.enabled !== false
  } catch {}
}

export const setAutoTranscribe = async (enabled: boolean): Promise<void> => {
  const previous = settings.autoTranscribe
  settings.autoTranscribe = enabled
  try {
    const d = await readJsonSafe<OkResponse>(
      await fetch('/api/transcribe/auto', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ enabled }),
      }),
    )
    if (!d.ok) {
      settings.autoTranscribe = previous
      toast(d.error || 'Не удалось сохранить авто-расшифровку', 'error')
    }
  } catch {
    settings.autoTranscribe = previous
    toast('Не удалось сохранить авто-расшифровку', 'error')
  }
}

export const loadRecordMode = async (): Promise<void> => {
  try {
    const st = await readJsonSafe<StatusResponse>(await fetch('/api/status'))
    if (typeof st.platform === 'string') settings.platform = st.platform
    settings.systemAudio = st.device?.has_system_audio === true
    if (typeof st.system_audio_permission === 'boolean') {
      settings.systemAudioPermission = st.system_audio_permission
    }
  } catch {
    /* платформа неизвестна — покажем режим как есть */
  }
  try {
    const d = await readJsonSafe<RecordModeResponse>(await fetch('/api/record/mode'))
    if (d.mode === 'mix' || d.mode === 'split') settings.recordMode = d.mode
    // Старый конфиг мог сохранить mix, когда системного канала ещё не было.
    // Один раз переключаем на split; ручной выбор пользователя не трогаем.
    if (settings.systemAudio && d.explicit !== true && settings.recordMode === 'mix') {
      if (await setRecordMode('split')) {
        toast('Включили 2 канала: теперь слышны собеседники. Вернуть можно в настройках')
      }
    }
  } catch {}
  // Без второго канала split недоступен: бэкенд пишет моно.
  if (!settings.systemAudio) settings.recordMode = 'mix'
}

export const hasSystemAudio = (): boolean => {
  return settings.systemAudio
}

export const setRecordMode = async (mode: 'split' | 'mix'): Promise<boolean> => {
  const previous = settings.recordMode
  settings.recordMode = mode
  try {
    const r = await fetch('/api/record/mode', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ mode }),
    })
    const d = await readJsonSafe<OkResponse & RecordModeResponse>(r)
    if (!r.ok || d.ok === false) {
      settings.recordMode = previous
      toast(d.error || 'Не удалось сохранить режим записи', 'error')
      return false
    }
    if (d.mode === 'mix' || d.mode === 'split') settings.recordMode = d.mode
    return true
  } catch (e) {
    settings.recordMode = previous
    toast(`Не удалось сохранить режим записи: ${errText(e)}`, 'error')
    return false
  }
}

export const statusBadge = (kind: string, text: string): string => {
  const esc = text.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;')
  return `<span class="status-badge ${kind}">${esc}</span>`
}

type FfmpegState = {
  known: boolean
  available: boolean
  downloading: boolean
  pct: number
  error: string | null
  manualUrl: string
  version: string
  ffprobeVersion: string
  source: string
  expectedVersion: string
  installed: boolean
  canUpdate: boolean
  pairOk: boolean | null
}

export const ffmpeg: FfmpegState = $state({
  known: false,
  available: false,
  downloading: false,
  pct: 0,
  error: null,
  manualUrl: '',
  version: '',
  ffprobeVersion: '',
  source: '',
  expectedVersion: '',
  installed: false,
  canUpdate: false,
  pairOk: null,
})

const asText = (value: unknown): string => (typeof value === 'string' ? value : '')

const applyFfmpegStatus = (f: Record<string, unknown> | undefined): void => {
  if (!f || typeof f !== 'object') return
  ffmpeg.known = true
  ffmpeg.available = f.available === true
  ffmpeg.downloading = f.downloading === true
  ffmpeg.pct = Number(f.pct) || 0
  ffmpeg.error = typeof f.error === 'string' ? f.error : null
  if (typeof f.manual_url === 'string') ffmpeg.manualUrl = f.manual_url
  ffmpeg.version = asText(f.version)
  ffmpeg.ffprobeVersion = asText(f.ffprobe_version)
  ffmpeg.source = asText(f.source)
  ffmpeg.expectedVersion = asText(f.expected_version)
  ffmpeg.installed = f.installed === true
  ffmpeg.canUpdate = f.can_update === true
  ffmpeg.pairOk = typeof f.pair_ok === 'boolean' ? f.pair_ok : null
}

const FFMPEG_POLL_MS = 1000
const FFMPEG_MAX_FAILS = 10
const FFMPEG_MAX_STALL_POLLS = 300
const FFMPEG_TIMEOUT_ERROR = 'Превышено время ожидания установки ffmpeg'

export const loadFfmpeg = async (): Promise<boolean> => {
  try {
    const r = await fetch('/api/status')
    if (!r.ok) return false
    const st = await readJsonSafe<StatusResponse>(r)
    applyFfmpegStatus(st.ffmpeg)
    return true
  } catch {
    /* статус недоступен — карточка просто не покажется */
    return false
  }
}

let ffmpegPoll: ReturnType<typeof setTimeout> | undefined
let ffmpegPolling = false

export const downloadFfmpeg = async (force = false): Promise<void> => {
  try {
    const r = await fetch('/api/tools/ffmpeg/download', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ force }),
    })
    const d = await readJsonSafe<OkResponse>(r)
    if (!d.ok) {
      toast(d.error || 'Не удалось запустить установку ffmpeg. Попробуйте позже', 'error')
      return
    }
  } catch {
    toast('Не удалось запустить установку ffmpeg. Проверьте соединение и попробуйте снова', 'error')
    return
  }
  ffmpeg.downloading = true
  ffmpeg.error = null
  if (ffmpegPolling) return
  ffmpegPolling = true
  let failCount = 0
  let stallPolls = 0
  let prevPct = ffmpeg.pct

  const stopPoll = (): void => {
    if (ffmpegPoll !== undefined) clearTimeout(ffmpegPoll)
    ffmpegPoll = undefined
    ffmpegPolling = false
  }

  const failTimeout = (): void => {
    stopPoll()
    ffmpeg.downloading = false
    ffmpeg.error = FFMPEG_TIMEOUT_ERROR
    toast(FFMPEG_TIMEOUT_ERROR, 'error')
  }

  // Последовательный опрос после ответа не даёт запросам копиться при лагах бэкенда.
  const tick = async (): Promise<void> => {
    const ok = await loadFfmpeg()
    if (!ok) {
      if (++failCount >= FFMPEG_MAX_FAILS || ++stallPolls >= FFMPEG_MAX_STALL_POLLS) {
        failTimeout()
        return
      }
      ffmpegPoll = setTimeout(() => void tick(), FFMPEG_POLL_MS)
      return
    }
    failCount = 0
    if (!ffmpeg.downloading) {
      stopPoll()
      void loadSystem()
      if (system.summary) void runChecks(false)
      if (ffmpeg.available && !ffmpeg.error) toast('ffmpeg готов к работе')
      return
    }
    if (ffmpeg.pct !== prevPct) {
      prevPct = ffmpeg.pct
      stallPolls = 0
    } else if (++stallPolls >= FFMPEG_MAX_STALL_POLLS) {
      failTimeout()
      return
    }
    ffmpegPoll = setTimeout(() => void tick(), FFMPEG_POLL_MS)
  }

  ffmpegPoll = setTimeout(() => void tick(), FFMPEG_POLL_MS)
}

export const loadVoicePacks = async (): Promise<void> => {
  try {
    const r = await fetch('/api/voicepacks')
    const d = await readJsonSafe<VoicepacksResponse>(r)
    // Ошибку чтения не превращаем в «пакетов нет»: список остаётся прежним.
    if (d.ok && d.packs) peopleState.packs = d.packs
  } catch {}
}

export const loadModels = async (): Promise<void> => {
  try {
    const r = await fetch('/api/models')
    const d = await readJsonSafe<ModelsResponse>(r)
    if (d.ok && d.models) settings.models = d.models
    if (typeof d.manifest_updated_at === 'string') {
      settings.manifestUpdatedAt = d.manifest_updated_at
    }
  } catch {}
}

const parseStringList = (raw: unknown): string[] =>
  Array.isArray(raw) ? raw.filter((x): x is string => typeof x === 'string') : []

const parsePresets = (raw: unknown): HotwordPreset[] => {
  if (!Array.isArray(raw)) return []
  const out: HotwordPreset[] = []
  for (const item of raw) {
    if (!isRecord(item)) continue
    const id = typeof item.id === 'string' ? item.id : ''
    const name = typeof item.name === 'string' ? item.name : ''
    const description = typeof item.description === 'string' ? item.description : ''
    const terms = parseStringList(item.terms)
    if (id && name) out.push({ id, name, description, terms })
  }
  return out
}

export const loadHotwords = async (): Promise<void> => {
  try {
    const d = await readJsonSafe<HotwordsResponse>(await fetch('/api/hotwords'))
    if (Array.isArray(d.hotwords)) settings.hotwords = parseStringList(d.hotwords)
    if (Array.isArray(d.active_presets))
      settings.activeHotwordPresets = parseStringList(d.active_presets)
    if (Array.isArray(d.presets)) settings.hotwordPresets = parsePresets(d.presets)
    if (typeof d.ctc_enabled === 'boolean') settings.ctcEnabled = d.ctc_enabled
    settings.hotwordsLoaded = true
  } catch {}
}

export const saveHotwords = async (
  hotwords: string[],
  ctcEnabled: boolean,
  activePresets: string[] = settings.activeHotwordPresets,
): Promise<boolean> => {
  try {
    const d = await readJsonSafe<HotwordsResponse>(
      await fetch('/api/hotwords', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          hotwords,
          ctc_enabled: ctcEnabled,
          active_presets: activePresets,
        }),
      }),
    )
    if (!d.ok) {
      toast(d.error || 'Не удалось сохранить словарь', 'error')
      return false
    }
    settings.hotwords = parseStringList(d.hotwords)
    if (Array.isArray(d.active_presets))
      settings.activeHotwordPresets = parseStringList(d.active_presets)
    settings.ctcEnabled = d.ctc_enabled !== false
    settings.hotwordsLoaded = true
    return true
  } catch (e) {
    toast(`Не удалось сохранить словарь: ${errText(e)}`, 'error')
    return false
  }
}

export const toggleHotwordPreset = async (presetId: string): Promise<boolean> => {
  const active = settings.activeHotwordPresets.includes(presetId)
    ? settings.activeHotwordPresets.filter((id) => id !== presetId)
    : [...settings.activeHotwordPresets, presetId]
  return saveHotwords(settings.hotwords, settings.ctcEnabled, active)
}

export const addHotword = async (term: string): Promise<boolean> => {
  const t = term.trim()
  if (!t) return false
  let cur: string[] = settings.hotwordsLoaded ? [...settings.hotwords] : []
  if (!settings.hotwordsLoaded) {
    try {
      const d = await readJsonSafe<HotwordsResponse>(await fetch('/api/hotwords'))
      if (Array.isArray(d.hotwords))
        cur = d.hotwords.filter((x): x is string => typeof x === 'string')
      if (typeof d.ctc_enabled === 'boolean') settings.ctcEnabled = d.ctc_enabled
      settings.hotwordsLoaded = true
    } catch {}
  }
  if (cur.some((x) => x.toLowerCase() === t.toLowerCase())) {
    toast(`«${t}» уже в словаре`)
    return true
  }
  if (cur.length >= 500) {
    toast('Словарь полон (500). Удалите лишнее в «Настройки» → «Компоненты».', 'error')
    return false
  }
  return saveHotwords([...cur, t], settings.ctcEnabled)
}

export const togglePack = async (p: Voicepack): Promise<void> => {
  try {
    const d = await readJsonSafe<OkResponse>(
      await fetch('/api/voicepacks/toggle', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ pack_id: p.id, enabled: !p.enabled }),
      }),
    )
    if (!d.ok) {
      toast(d.error || 'Не удалось переключить пакет', 'error')
      return
    }
    await loadVoicePacks()
    await loadPeople()
  } catch (e) {
    toast(`Не удалось переключить пакет: ${errText(e)}`, 'error')
  }
}

export const deletePack = (p: Voicepack): void => {
  if (p.id === 'default') {
    toast('Базовый пакет удалить нельзя: выключите его или удалите голоса по одному', 'error')
    return
  }
  toastConfirm(
    `Удалить пакет «${p.name}»? Его голоса и люди пропадут из распознавания.`,
    'Удалить',
    () =>
      void (async () => {
        try {
          const d = await readJsonSafe<OkResponse>(
            await fetch('/api/voicepacks/delete', {
              method: 'POST',
              headers: { 'Content-Type': 'application/json' },
              body: JSON.stringify({ pack_id: p.id }),
            }),
          )
          if (!d.ok) {
            toast(d.error || 'Не удалось удалить пакет', 'error')
            return
          }
          toast(`Пакет «${p.name}» удалён`)
          if (peopleState.selectedPackFilter === p.id) {
            peopleState.selectedPackFilter = 'all'
          }
          await loadVoicePacks()
          await loadPeople()
        } catch (e) {
          toast(`Не удалось удалить пакет: ${errText(e)}`, 'error')
        }
      })(),
  )
}

export const exportPack = async (p: Voicepack): Promise<void> => {
  try {
    const rr = await fetch('/api/voicepacks/export', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ pack_id: p.id }),
    })
    const dd = await readJsonSafe<ExportPackResponse>(rr)
    toast(
      dd.ok ? `Пакет экспортирован: ${dd.path}` : dd.error || 'Ошибка экспорта',
      dd.ok ? '' : 'error',
    )
  } catch (e) {
    toast(`Ошибка экспорта: ${errText(e)}`, 'error')
  }
}

export const importPack = async (file: File): Promise<boolean> => {
  const name = file.name || 'pack.voicepack.zip'
  if (!/\.zip$|\.json$/i.test(name)) {
    toast('Нужен .voicepack.zip или .voicepack.json', 'error')
    return false
  }
  try {
    const r = await fetch('/api/voicepacks/import', {
      method: 'POST',
      headers: { 'X-Filename': encodeURIComponent(name) },
      body: file,
    })
    const d = await readJsonSafe<ImportPackResponse>(r)
    if (!d.ok) {
      toast(d.error || 'Не удалось импортировать пакет', 'error')
      return false
    }
    toast(`Пакет «${d.pack?.name || name}» импортирован`)
    await loadVoicePacks()
    await loadPeople()
    return true
  } catch (e) {
    toast(`Не удалось импортировать: ${errText(e)}`, 'error')
    return false
  }
}

export const createPack = async (): Promise<void> => {
  const name = settings.newPackName.trim()
  if (!name) {
    toast('Введите название нового пакета')
    return
  }
  try {
    const r = await fetch('/api/voicepacks/create', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ name }),
    })
    const d = await readJsonSafe<OkResponse>(r)
    if (d.ok) {
      settings.newPackName = ''
      toast(`Пакет «${name}» создан`)
      await loadVoicePacks()
    } else {
      toast(d.error || 'Не удалось создать пакет', 'error')
    }
  } catch (e) {
    toast(`Ошибка: ${errText(e)}`, 'error')
  }
}
