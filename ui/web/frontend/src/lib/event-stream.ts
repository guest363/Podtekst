// Общий разбор SSE-потока: поиск по архиву и диалог по записи читают
// одинаковые кадры `event:`/`data:`. onFrame возвращает true, когда кадр
// завершил поток и чтение можно прекратить.
export type EventFrameHandler = (name: string, data: string) => boolean | undefined

export const readEventStream = async (res: Response, onFrame: EventFrameHandler): Promise<void> => {
  const body = res.body
  if (!body) return
  const reader = body.getReader()
  const decoder = new TextDecoder()
  let buffer = ''
  let eventName = 'message'
  try {
    for (;;) {
      const { value, done } = await reader.read()
      if (done) {
        buffer += decoder.decode()
        if (buffer.startsWith('data:')) {
          onFrame(eventName, buffer.slice(5).trim())
        }
        return
      }
      buffer += decoder.decode(value, { stream: true })
      const lines = buffer.split(/\r?\n/)
      buffer = lines.pop() ?? ''
      for (const line of lines) {
        if (line.startsWith('event:')) {
          eventName = line.slice(6).trim()
        } else if (line.startsWith('data:')) {
          if (onFrame(eventName, line.slice(5).trim()) === true) {
            await reader.cancel().catch(() => {})
            return
          }
        } else if (line === '') {
          eventName = 'message'
        }
      }
    }
  } finally {
    reader.releaseLock()
  }
}
