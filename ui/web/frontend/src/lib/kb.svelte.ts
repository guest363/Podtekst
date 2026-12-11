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

export type KbStatus = {
  indexed_meetings: number
  total_meetings: number
  total_chunks: number
  vectors_ready: boolean
  indexing: boolean
  embedder_ready?: boolean
  vector_chunks?: number
  index_done?: number
  index_total?: number
}

export type KbPeriod = 'all' | 'week' | 'month' | 'quarter'

export type KbHistoryEntry = {
  id: number
  query: string
  kind: 'ask' | 'search'
  speaker: string
  answer: string
  citedChunks: number[]
  results: KbChunk[]
  stageLabel: string
  stagePct: number | null
  loading: boolean
  error: string
  collapsed: boolean
}

const STORAGE_KEY = 'mr_kb_history_v1'
const MAX_STORED_ENTRIES = 25

let nextEntryId = 1
let activeAskController: AbortController | null = null
let activeSearchController: AbortController | null = null

const readSavedEntries = (): KbHistoryEntry[] => {
  if (typeof localStorage === 'undefined') return []
  try {
    const raw = localStorage.getItem(STORAGE_KEY)
    if (!raw) return []
    const parsed = JSON.parse(raw) as KbHistoryEntry[]
    if (!Array.isArray(parsed)) return []
    const clean = parsed
      .filter((e) => e && typeof e.query === 'string' && e.query.trim())
      .slice(0, MAX_STORED_ENTRIES)
      .map((e) => ({
        ...e,
        loading: false,
        stageLabel: '',
        stagePct: null,
        results: Array.isArray(e.results) ? e.results : [],
        citedChunks: Array.isArray(e.citedChunks) ? e.citedChunks : [],
      }))
    const maxId = clean.reduce((acc, e) => Math.max(acc, e.id || 0), 0)
    nextEntryId = Math.max(nextEntryId, maxId + 1)
    return clean
  } catch {
    return []
  }
}

export const kbState = $state<{
  status: KbStatus | null
  statusLoading: boolean
  reindexing: boolean
  query: string
  speaker: string
  period: KbPeriod
  entries: KbHistoryEntry[]
  searching: boolean
  asking: boolean
}>({
  status: null,
  statusLoading: false,
  reindexing: false,
  query: '',
  speaker: '',
  period: 'all',
  entries: readSavedEntries(),
  searching: false,
  asking: false,
})

const periodDateFrom = (period: KbPeriod): string | undefined => {
  const days = period === 'week' ? 7 : period === 'month' ? 31 : period === 'quarter' ? 92 : 0
  if (days === 0) return undefined
  const d = new Date(Date.now() - days * 86_400_000)
  const y = d.getFullYear()
  const m = String(d.getMonth() + 1).padStart(2, '0')
  const day = String(d.getDate()).padStart(2, '0')
  return `${y}-${m}-${day}`
}

const persistEntries = (): void => {
  if (typeof localStorage === 'undefined') return
  try {
    const clean = kbState.entries
      .filter((e) => e.query.trim() && (e.answer.trim() || e.results.length > 0 || e.error))
      .slice(0, MAX_STORED_ENTRIES)
      .map((e) => ({ ...e, loading: false, stageLabel: '', stagePct: null }))
    if (clean.length === 0) {
      localStorage.removeItem(STORAGE_KEY)
    } else {
      localStorage.setItem(STORAGE_KEY, JSON.stringify(clean))
    }
  } catch {
    // quota exceeded — оставляем в памяти
  }
}

const parseStatus = (body: Record<string, unknown>): KbStatus => ({
  indexed_meetings: typeof body.indexed_meetings === 'number' ? body.indexed_meetings : 0,
  total_meetings: typeof body.total_meetings === 'number' ? body.total_meetings : 0,
  total_chunks: typeof body.total_chunks === 'number' ? body.total_chunks : 0,
  vectors_ready: Boolean(body.vectors_ready),
  indexing: Boolean(body.indexing),
  embedder_ready: typeof body.embedder_ready === 'boolean' ? body.embedder_ready : undefined,
  vector_chunks: typeof body.vector_chunks === 'number' ? body.vector_chunks : undefined,
  index_done: typeof body.index_done === 'number' ? body.index_done : 0,
  index_total: typeof body.index_total === 'number' ? body.index_total : 0,
})

let statusPollTimer: ReturnType<typeof setInterval> | null = null

const startStatusPoll = (): void => {
  if (statusPollTimer !== null) return
  statusPollTimer = setInterval(() => {
    void loadKbStatus()
  }, 1500)
}

export const stopStatusPoll = (): void => {
  if (statusPollTimer !== null) {
    clearInterval(statusPollTimer)
    statusPollTimer = null
  }
}

export const loadKbStatus = async (): Promise<void> => {
  kbState.statusLoading = true
  try {
    const res = await fetch('/api/kb/status')
    if (!res.ok) return
    const body = (await res.json()) as Record<string, unknown>
    kbState.status = parseStatus(body)
    if (kbState.status.indexing) {
      startStatusPoll()
    } else if (!kbState.reindexing) {
      stopStatusPoll()
    }
  } catch {
    // статус обновится при следующем запросе
  } finally {
    kbState.statusLoading = false
  }
}

export const reindexKb = async (): Promise<void> => {
  if (kbState.reindexing) return
  kbState.reindexing = true
  startStatusPoll()
  try {
    const res = await fetch('/api/kb/reindex', { method: 'POST' })
    if (res.ok) {
      await loadKbStatus()
    }
  } catch {
    // тихий сбой: статус останется прежним
  } finally {
    kbState.reindexing = false
    if (!kbState.status?.indexing) stopStatusPoll()
  }
}

export const stopKb = (): void => {
  if (activeAskController) {
    activeAskController.abort()
    activeAskController = null
  }
  if (kbState.asking) {
    kbState.asking = false
    for (const e of kbState.entries) {
      if (e.loading) e.loading = false
    }
    void fetch('/api/kb/cancel', { method: 'POST' }).catch(() => {})
  }
}

export const toggleKbEntry = (id: number): void => {
  const entry = kbState.entries.find((e) => e.id === id)
  if (entry) {
    entry.collapsed = !entry.collapsed
    persistEntries()
  }
}

export const clearKbHistory = (): void => {
  stopKb()
  kbState.entries = []
  persistEntries()
}

const pushEntry = (query: string, kind: 'ask' | 'search', speaker: string): KbHistoryEntry => {
  // Автоматически сворачиваем предыдущие вопросы при появлении нового.
  for (const prev of kbState.entries) {
    prev.collapsed = true
  }
  const entry: KbHistoryEntry = {
    id: nextEntryId++,
    query,
    kind,
    speaker,
    answer: '',
    citedChunks: [],
    results: [],
    stageLabel: kind === 'ask' ? 'Ищу по записям…' : '',
    stagePct: null,
    loading: true,
    error: '',
    collapsed: false,
  }
  kbState.entries.unshift(entry)
  return kbState.entries[0]
}

export const searchKb = async (rawQuery = kbState.query): Promise<void> => {
  const query = rawQuery.trim()
  if (!query) return
  kbState.query = query

  if (activeSearchController) {
    activeSearchController.abort()
    activeSearchController = null
  }

  const entry = pushEntry(query, 'search', kbState.speaker)
  const controller = new AbortController()
  activeSearchController = controller
  kbState.searching = true

  try {
    const res = await fetch('/api/kb/search', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        query,
        strategy: 'hybrid',
        speaker: kbState.speaker || undefined,
        date_from: periodDateFrom(kbState.period),
        limit: 10,
      }),
      signal: controller.signal,
    })

    const body = (await res.json().catch(() => ({}))) as Record<string, unknown>
    if (!res.ok) {
      entry.error = typeof body.error === 'string' ? body.error : `Ошибка поиска (${res.status}).`
      return
    }
    if (Array.isArray(body.results)) {
      entry.results = body.results as KbChunk[]
    }
    if (
      typeof body.total_chunks === 'number' &&
      body.total_chunks !== kbState.status?.total_chunks
    ) {
      void loadKbStatus()
    }
  } catch (err) {
    if (err instanceof DOMException && err.name === 'AbortError') return
    entry.error = 'Не удалось выполнить поиск по записям.'
  } finally {
    entry.loading = false
    persistEntries()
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

  const entry = pushEntry(query, 'ask', kbState.speaker)
  const controller = new AbortController()
  activeAskController = controller
  kbState.asking = true

  try {
    const res = await fetch('/api/kb/ask', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        query,
        strategy: 'hybrid',
        speaker: kbState.speaker || undefined,
        date_from: periodDateFrom(kbState.period),
        limit: 10,
      }),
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
      entry.error = msg
      return
    }

    if (!res.body) {
      entry.error = 'Сервер вернул пустой поток ответа.'
      return
    }

    const reader = res.body.getReader()
    const decoder = new TextDecoder()
    let buffer = ''
    let eventName = 'message'
    let finished = false

    const handleFrame = (name: string, rawData: string): void => {
      if (!rawData) return
      let data: Record<string, unknown>
      try {
        data = JSON.parse(rawData) as Record<string, unknown>
      } catch {
        return
      }
      if (name === 'stage') {
        if (typeof data.label === 'string') entry.stageLabel = data.label
        entry.stagePct = typeof data.pct === 'number' ? data.pct : null
      } else if (name === 'meta') {
        if (Array.isArray(data.chunks)) {
          entry.results = data.chunks as KbChunk[]
        }
        if ((kbState.status?.total_chunks ?? 0) === 0) {
          void loadKbStatus()
        }
      } else if (name === 'delta') {
        entry.stageLabel = ''
        entry.stagePct = null
        if (typeof data.text === 'string') entry.answer += data.text
      } else if (name === 'done') {
        entry.stageLabel = ''
        entry.stagePct = null
        if (typeof data.text === 'string') entry.answer = data.text
        if (Array.isArray(data.cited_chunks)) {
          entry.citedChunks = data.cited_chunks.filter((v): v is number => typeof v === 'number')
        }
        finished = true
        entry.loading = false
        if (activeAskController === controller) {
          kbState.asking = false
        }
      } else if (name === 'error') {
        entry.stageLabel = ''
        entry.stagePct = null
        entry.error = typeof data.error === 'string' ? data.error : 'Не удалось получить ответ.'
        finished = true
        entry.loading = false
        if (activeAskController === controller) {
          kbState.asking = false
        }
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
    } else if (!entry.error && !entry.answer.trim()) {
      entry.error = 'Соединение прервалось до завершения ответа.'
    }
  } catch (err) {
    if (err instanceof DOMException && err.name === 'AbortError') {
      if (!entry.answer.trim()) entry.error = 'Генерация остановлена.'
    } else {
      entry.error = 'Не удалось связаться с локальным сервером.'
    }
  } finally {
    entry.loading = false
    persistEntries()
    if (activeAskController === controller) {
      activeAskController = null
      kbState.asking = false
    }
  }
}
