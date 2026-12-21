import { isRecord } from './guards.ts'

export type QaChatItem = {
  id: number
  question: string
  answer: string
  citations: number[]
  mode?: 'full' | 'retrieved'
  turnsConsidered?: number
  stageLabel?: string
  stagePct?: number | null
  error?: string
  streaming?: boolean
}

const STORAGE_KEY = 'mr_qa_history_v1'
const MAX_STORED_FILES = 30
const MAX_ITEMS_PER_FILE = 40

let nextId = 1
let activeController: AbortController | null = null

export const qaState = $state<{
  file: string
  items: QaChatItem[]
  streaming: boolean
}>({
  file: '',
  items: [],
  streaming: false,
})

const sanitizeItems = (raw: unknown): QaChatItem[] => {
  if (!Array.isArray(raw)) return []
  const items: QaChatItem[] = []
  for (const value of raw) {
    if (!isRecord(value) || typeof value.question !== 'string') continue
    const question = value.question.trim()
    if (!question) continue
    const item: QaChatItem = {
      id: typeof value.id === 'number' ? value.id : 0,
      question,
      answer: typeof value.answer === 'string' ? value.answer : '',
      citations: Array.isArray(value.citations)
        ? value.citations.filter((v): v is number => typeof v === 'number')
        : [],
      streaming: false,
    }
    if (value.mode === 'full' || value.mode === 'retrieved') item.mode = value.mode
    if (typeof value.turnsConsidered === 'number') item.turnsConsidered = value.turnsConsidered
    if (typeof value.error === 'string') item.error = value.error
    items.push(item)
  }
  return items.slice(-MAX_ITEMS_PER_FILE)
}

const readStore = (): Record<string, QaChatItem[]> => {
  if (typeof localStorage === 'undefined') return {}
  try {
    const raw = localStorage.getItem(STORAGE_KEY)
    if (!raw) return {}
    const parsed: unknown = JSON.parse(raw)
    if (!isRecord(parsed)) return {}
    const store: Record<string, QaChatItem[]> = {}
    for (const [file, items] of Object.entries(parsed)) {
      store[file] = sanitizeItems(items)
    }
    return store
  } catch {
    return {}
  }
}

const writeStore = (store: Record<string, QaChatItem[]>): void => {
  if (typeof localStorage === 'undefined') return
  try {
    const keys = Object.keys(store)
    while (keys.length > MAX_STORED_FILES) {
      const oldest = keys.shift()
      if (oldest) delete store[oldest]
    }
    localStorage.setItem(STORAGE_KEY, JSON.stringify(store))
  } catch {
    // quota exceeded — оставляем историю в памяти
  }
}

const persistCurrent = (): void => {
  if (!qaState.file) return
  const store = readStore()
  const clean = qaState.items
    .filter((it) => it.question.trim() && (it.answer.trim() || it.error))
    .slice(-MAX_ITEMS_PER_FILE)
    .map((it) => ({ ...it, streaming: false }))
  if (clean.length === 0) {
    delete store[qaState.file]
  } else {
    store[qaState.file] = clean
  }
  writeStore(store)
}

export const loadQaForFile = (file: string): void => {
  if (!file || qaState.file === file) return
  stopQa()
  qaState.file = file
  const saved = readStore()[file] ?? []
  qaState.items = saved
  const maxId = qaState.items.reduce((acc, it) => Math.max(acc, it.id || 0), 0)
  nextId = Math.max(nextId, maxId + 1)
}

export const clearQa = (): void => {
  stopQa()
  qaState.items = []
  persistCurrent()
}

export const stopQa = (): void => {
  if (activeController) {
    activeController.abort()
    activeController = null
  }
  if (qaState.streaming) {
    qaState.streaming = false
    void fetch('/api/qa/cancel', { method: 'POST' }).catch(() => {})
  }
}

export const askQa = async (file: string, rawQuestion: string): Promise<void> => {
  const question = rawQuestion.trim()
  if (!question || !file || qaState.streaming) return
  if (qaState.file !== file) {
    loadQaForFile(file)
  }

  const history = qaState.items
    .filter((it) => !it.error && it.answer.trim())
    .slice(-3)
    .flatMap((it) => [
      { role: 'user', content: it.question },
      { role: 'assistant', content: it.answer },
    ])

  const entry: QaChatItem = {
    id: nextId++,
    question,
    answer: '',
    citations: [],
    streaming: true,
  }
  qaState.items.push(entry)
  const item = qaState.items[qaState.items.length - 1]
  qaState.streaming = true

  const controller = new AbortController()
  activeController = controller
  const persistIfCurrent = (): void => {
    if (qaState.file === file) persistCurrent()
  }

  try {
    const res = await fetch('/api/qa/ask', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ file, question, history }),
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
      item.error = msg
      item.streaming = false
      persistIfCurrent()
      return
    }

    if (!res.body) {
      item.error = 'Сервер вернул пустой поток ответа.'
      item.streaming = false
      persistIfCurrent()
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
        if (typeof data.label === 'string') item.stageLabel = data.label
        item.stagePct = typeof data.pct === 'number' ? data.pct : null
      } else if (name === 'meta') {
        if (data.mode === 'full' || data.mode === 'retrieved') item.mode = data.mode
        if (typeof data.turns_considered === 'number') {
          item.turnsConsidered = data.turns_considered
        }
      } else if (name === 'delta') {
        item.stageLabel = undefined
        item.stagePct = null
        if (typeof data.text === 'string') item.answer += data.text
      } else if (name === 'done') {
        item.stageLabel = undefined
        item.stagePct = null
        if (typeof data.text === 'string') item.answer = data.text
        if (Array.isArray(data.citations)) {
          item.citations = data.citations.filter((v): v is number => typeof v === 'number')
        }
        item.streaming = false
        if (activeController === controller) qaState.streaming = false
        finished = true
        persistIfCurrent()
      } else if (name === 'error') {
        item.stageLabel = undefined
        item.stagePct = null
        item.error = typeof data.error === 'string' ? data.error : 'Не удалось получить ответ.'
        item.streaming = false
        if (activeController === controller) qaState.streaming = false
        finished = true
        persistIfCurrent()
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
    } else if (!item.error && !item.answer.trim()) {
      item.error = 'Соединение прервалось до завершения ответа.'
    }
    item.streaming = false
    persistIfCurrent()
  } catch (err) {
    if (err instanceof DOMException && err.name === 'AbortError') {
      if (!item.answer.trim()) item.error = 'Генерация остановлена.'
    } else {
      item.error = 'Не удалось связаться с локальным сервером.'
    }
    item.streaming = false
    persistIfCurrent()
  } finally {
    if (activeController === controller) {
      activeController = null
      qaState.streaming = false
    }
  }
}
