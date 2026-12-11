import type { InlineSegment } from './api'

/** Единственный барьер против XSS в `{@html}`: сначала экранируем, потом разметка. */
export const escapeHtml = (s: string): string => {
  return s.replace(
    /[&<>"']/g,
    (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c] ?? c,
  )
}

export const inline = (s: string): string => {
  const codes: string[] = []
  // Заглушка `&\d+;` не встречается после escapeHtml и не пересекается с ** и ссылками.
  const text = escapeHtml(s)
    .replace(/`([^`]+)`/g, (_m, body: string) => {
      codes.push(`<code>${body}</code>`)
      return `&${codes.length - 1};`
    })
    .replace(/\*\*(.+?)\*\*/g, '<b>$1</b>')
    .replace(/(?<!\*)\*(?!\s|\*)([^*\n]+?)(?<!\s)\*(?!\*)/g, '<em>$1</em>')
    .replace(
      /\[([^\]]+)\]\((https?:[^)]+)\)/g,
      '<a href="$2" target="_blank" rel="noopener noreferrer">$1</a>',
    )
  // Колбэк вместо строки не даёт replace трактовать `$` внутри кода как спецшаблон.
  return text.replace(/&(\d+);/g, (_m, idx: string) => codes[Number(idx)] ?? '')
}

export const renderMarkdown = (src: string): string => {
  const lines = String(src).replace(/\r/g, '').split('\n')
  const out: string[] = []
  let list: 'ul' | 'ol' | null = null
  let para: string[] = []
  let code: string[] | null = null

  const flushPara = () => {
    if (para.length) {
      out.push(`<p>${inline(para.join(' '))}</p>`)
      para = []
    }
  }
  const flushList = () => {
    if (list) {
      out.push(`</${list}>`)
      list = null
    }
  }
  const flushCode = () => {
    if (code !== null) {
      out.push(`<pre><code>${escapeHtml(code.join('\n'))}</code></pre>`)
      code = null
    }
  }
  const openList = (kind: 'ul' | 'ol') => {
    flushPara()
    if (list !== kind) {
      flushList()
      out.push(`<${kind}>`)
      list = kind
    }
  }

  for (const raw of lines) {
    const line = raw.trim()
    if (code !== null) {
      if (/^`{3,}$/.test(line)) {
        flushCode()
      } else {
        code.push(raw)
      }
      continue
    }
    if (/^`{3,}[^`]*$/.test(line)) {
      flushPara()
      flushList()
      code = []
      continue
    }
    if (!line) {
      flushPara()
      flushList()
      continue
    }
    if (line === '---') {
      flushPara()
      flushList()
      out.push('<hr>')
      continue
    }
    const heading = line.match(/^(#{1,3})\s+(.+)$/)
    if (heading) {
      flushPara()
      flushList()
      const level = heading[1].length
      out.push(`<h${level}>${inline(heading[2])}</h${level}>`)
      continue
    }
    const ordered = line.match(/^\d+\.\s+(.+)$/)
    if (ordered) {
      openList('ol')
      out.push(`<li>${inline(ordered[1])}</li>`)
      continue
    }
    const bullet = line.match(/^[-*]\s+(.+)$/)
    if (bullet) {
      openList('ul')
      out.push(`<li>${inline(bullet[1])}</li>`)
      continue
    }
    flushList()
    para.push(line)
  }
  flushCode()
  flushPara()
  flushList()
  return out.join('')
}

/** Безопасные inline-сегменты для итогов: модель не может вставить HTML,
 *  ссылку или обработчик. Svelte рендерит только текст/strong/code. */
export const renderInline = (text: string): InlineSegment[] => {
  const src = String(text ?? '')
  const out: InlineSegment[] = []
  let buf = ''
  let i = 0
  const flush = () => {
    if (buf) {
      out.push({ kind: 'text', value: buf })
      buf = ''
    }
  }
  while (i < src.length) {
    if (src.startsWith('**', i)) {
      const end = src.indexOf('**', i + 2)
      if (end > i + 2) {
        flush()
        out.push({ kind: 'bold', value: src.slice(i + 2, end) })
        i = end + 2
        continue
      }
    }
    if (src[i] === '`') {
      const end = src.indexOf('`', i + 1)
      if (end > i + 1) {
        flush()
        out.push({ kind: 'code', value: src.slice(i + 1, end) })
        i = end + 1
        continue
      }
    }
    if (src[i] === '[') {
      const m = /^\[([^\]]*)\]\(([^)]*)\)/.exec(src.slice(i))
      if (m) {
        flush()
        if (m[1]) out.push({ kind: 'text', value: m[1] })
        i += m[0].length
        continue
      }
    }
    buf += src[i]
    i += 1
  }
  flush()
  return out
}
