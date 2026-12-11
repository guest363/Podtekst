import { readJsonSafe } from './api'

export type KbStrategy = 'hybrid' | 'bm25' | 'vector'

export type KbStatus = {
  indexed_meetings: number
  total_meetings: number
  total_chunks: number
  vectors_ready: boolean
  indexing: boolean
  embedder_ready?: boolean
  vector_chunks?: number
}

export type KbChunk = {
  id: number
  file: string
  title: string
  date: string
  turn_start: number
  turn_end: number
  time_start: number
  time_end: number
  matched_turn?: number
  matched_time?: number
  speakers: string[]
  text: string
  bm25_score: number
  vector_score: number | null
  rerank_score: number | null
  score: number
}

type KbStatusResponse = KbStatus & { ok?: boolean; error?: string }
type KbReindexResponse = {
  ok?: boolean
  indexed_meetings?: number
  total_chunks?: number
  error?: string
}
type KbSearchResponse = {
  ok?: boolean
  strategy_used?: string
  vectors_ready?: boolean
  total_chunks?: number
  results?: KbChunk[]
  error?: string
}

let activeSearchController: AbortController | null = null
let activeAskController: AbortController | null = null

export const kbState = $state<{
  status: KbStatus | null
  reindexing: boolean
  query: string
  strategy: KbStrategy
  speaker: string
  results: KbChunk[]
  answer: string
  citedChunks: number[]
  stageLabel: string
  stagePct: number | null
  searching: boolean
  asking: boolean
  hasSearched: boolean
  error: string
  vectorsReady: boolean
  strategyUsed: string
}>({
  status: null,
  reindexing: false,
  query: '',
  strategy: 'hybrid',
  speaker: '',
  results: [],
  answer: '',
  citedChunks: [],
  stageLabel: '',
  stagePct: null,
  searching: false,
  asking: false,
  hasSearched: false,
  error: '',
  vectorsReady: false,
  strategyUsed: '',
})

const isKbChunk = (v: unknown): v is KbChunk =>
  typeof v === 'object' && v !== null && typeof (v as KbChunk).file === 'string'

export const loadKbStatus = async (): Promise<void> => {
  try {
    const r = await fetch('/api/kb/status')
    if (!r.ok) return
    const d = await readJsonSafe<KbStatusResponse>(r)
    kbState.status = {
      indexed_meetings: Number(d.indexed_meetings ?? 0),
      total_meetings: Number(d.total_meetings ?? 0),
      total_chunks: Number(d.total_chunks ?? 0),
      vectors_ready: Boolean(d.vectors_ready),
      indexing: Boolean(d.indexing),
      embedder_ready: typeof d.embedder_ready === 'boolean' ? d.embedder_ready : undefined,
      vector_chunks: typeof d.vector_chunks === 'number' ? d.vector_chunks : undefined,
    }
    kbState.vectorsReady = Boolean(d.vectors_ready)
  } catch {
    // Сервер может быть временно недоступен — оставляем последнее состояние.
  }
}

export const reindexKb = async (): Promise<void> => {
  if (kbState.reindexing) return
  kbState.reindexing = true
  kbState.error = ''
  try {
    const r = await fetch('/api/kb/reindex', { method: 'POST' })
    const d = await readJsonSafe<KbReindexResponse>(r)
    if (!r.ok || d.ok === false) {
      kbState.error = d.error || `Не удалось обновить индекс (${r.status}).`
      return
    }
    await loadKbStatus()
  } catch {
    kbState.error = 'Не удалось связаться с локальным сервером.'
  } finally {
    kbState.reindexing = false
  }
}

export const setStrategy = (next: KbStrategy): void => {
  if (kbState.strategy === next) return
  kbState.strategy = next
  if (kbState.query.trim() && !kbState.asking) {
    void searchKb()
  }
}

export const stopKb = (): void => {
  if (activeAskController) {
    activeAskController.abort()
    activeAskController = null
  }
  if (kbState.asking) {
    kbState.asking = false
    kbState.stageLabel = ''
    kbState.stagePct = null
    void fetch('/api/kb/cancel', { method: 'POST' }).catch(() => {})
  }
}

const buildPayload = (
  query: string,
  limit = 12,
): { query: string; strategy: KbStrategy; speaker?: string; limit: number } => {
  const speaker = kbState.speaker.trim()
  return {
    query,
    strategy: kbState.strategy,
    ...(speaker ? { speaker } : {}),
    limit,
  }
}

export const searchKb = async (rawQuery = kbState.query): Promise<void> => {
  const query = rawQuery.trim()
  if (!query) return
  kbState.query = query
  stopKb()
  if (activeSearchController) {
    activeSearchController.abort()
    activeSearchController = null
  }

  const controller = new AbortController()
  activeSearchController = controller
  kbState.searching = true
  kbState.error = ''
  kbState.answer = ''
  kbState.citedChunks = []
  kbState.stageLabel = ''
  kbState.stagePct = null

  try {
    const r = await fetch('/api/kb/search', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(buildPayload(query)),
      signal: controller.signal,
    })
    const d = await readJsonSafe<KbSearchResponse>(r)
    if (activeSearchController !== controller) return
    if (!r.ok || d.ok === false) {
      kbState.error = d.error || `Ошибка поиска (${r.status}).`
      return
    }
    kbState.results = Array.isArray(d.results) ? d.results.filter(isKbChunk) : []
    kbState.strategyUsed = d.strategy_used || kbState.strategy
    if (typeof d.vectors_ready === 'boolean') kbState.vectorsReady = d.vectors_ready
    kbState.hasSearched = true
    if (typeof d.total_chunks === 'number' && d.total_chunks !== kbState.status?.total_chunks) {
      void loadKbStatus()
    }
  } catch (err) {
    if (err instanceof DOMException && err.name === 'AbortError') return
    if (activeSearchController === controller) {
      kbState.error = 'Не удалось связаться с локальным сервером.'
    }
  } finally {
    if (activeSearchController === controller) {
      activeSearchController = null
      kbState.searching = false
    }
  }
}

export const askKb = async (rawQuery = kbState.query): Promise<void> => {
  const query = rawQuery.trim()
  if (!query || kbState.asking) return
  kbState.query = query

  if (activeSearchController) {
    activeSearchController.abort()
    activeSearchController = null
    kbState.searching = false
  }

  const controller = new AbortController()
  activeAskController = controller
  kbState.asking = true
  kbState.error = ''
  kbState.answer = ''
  kbState.citedChunks = []
  kbState.stageLabel = 'Ищу фрагменты по архиву…'
  kbState.stagePct = null

  try {
    const res = await fetch('/api/kb/ask', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(buildPayload(query)),
      signal: controller.signal,
    })

    if (!res.ok) {
      let msg = `Ошибка сервера (${res.status}).`
      try {
        const body = (await res.json()) as { error?: string }
        if (body.error) msg = body.error
      } catch {
        // оставляем дефолтное сообщение
      }
      if (activeAskController === controller) kbState.error = msg
      return
    }

    if (!res.body) {
      if (activeAskController === controller) kbState.error = 'Сервер вернул пустой поток ответа.'
      return
    }

    const reader = res.body.getReader()
    const decoder = new TextDecoder()
    let buffer = ''
    let eventName = 'message'
    let finished = false

    const handleFrame = (name: string, rawData: string): void => {
      if (!rawData || activeAskController !== controller) return
      let data: Record<string, unknown>
      try {
        data = JSON.parse(rawData) as Record<string, unknown>
      } catch {
        return
      }
      if (name === 'stage') {
        if (typeof data.label === 'string') kbState.stageLabel = data.label
        kbState.stagePct = typeof data.pct === 'number' ? data.pct : null
      } else if (name === 'meta') {
        if (typeof data.strategy_used === 'string') kbState.strategyUsed = data.strategy_used
        if (typeof data.vectors_ready === 'boolean') kbState.vectorsReady = data.vectors_ready
        if (Array.isArray(data.chunks)) {
          kbState.results = data.chunks.filter(isKbChunk)
          kbState.hasSearched = true
        }
        if ((kbState.status?.total_chunks ?? 0) === 0) {
          void loadKbStatus()
        }
      } else if (name === 'delta') {
        kbState.stageLabel = ''
        kbState.stagePct = null
        if (typeof data.text === 'string') kbState.answer += data.text
      } else if (name === 'done') {
        kbState.stageLabel = ''
        kbState.stagePct = null
        if (typeof data.text === 'string') kbState.answer = data.text
        if (Array.isArray(data.cited_chunks)) {
          kbState.citedChunks = data.cited_chunks.filter((v): v is number => typeof v === 'number')
        }
        finished = true
      } else if (name === 'error') {
        kbState.stageLabel = ''
        kbState.stagePct = null
        kbState.error = typeof data.error === 'string' ? data.error : 'Не удалось получить ответ.'
        finished = true
      }
    }

    while (!finished) {
      const { value, done } = await reader.read()
      if (done) break
      buffer += decoder.decode(value, { stream: true })
      const lines = buffer.split(/\r?\n/)
      buffer = lines.pop() ?? ''
      for (const line of lines) {
        if (line.startsWith('event:')) {
          eventName = line.slice(6).trim()
        } else if (line.startsWith('data:')) {
          handleFrame(eventName, line.slice(5).trim())
        } else if (line === '') {
          eventName = 'message'
        }
      }
    }

    if (finished) {
      void reader.cancel().catch(() => {})
    } else if (activeAskController === controller && !kbState.error && !kbState.answer.trim()) {
      kbState.error = 'Соединение прервалось до завершения ответа.'
    }
  } catch (err) {
    if (err instanceof DOMException && err.name === 'AbortError') {
      if (activeAskController === controller && !kbState.answer.trim()) {
        kbState.error = 'Генерация остановлена.'
      }
    } else if (activeAskController === controller) {
      kbState.error = 'Не удалось связаться с локальным сервером.'
    }
  } finally {
    if (activeAskController === controller) {
      activeAskController = null
      kbState.asking = false
      kbState.stageLabel = ''
      kbState.stagePct = null
    }
  }
}
