import type { OkResponse, Utterance } from './api'
import { fmtClockShort, readJsonSafe } from './api'
import { isAbortError } from './guards.ts'
import { buildSrt, buildVtt } from './subtitles.ts'
import { toast } from './toast.svelte.ts'

export type TranscriptMeta = {
  title: string
  source: string
  durStr?: string
  speakers?: string[]
}

const encoder = new TextEncoder()
const fileStem = (fileName: string, fallback: string): string =>
  fileName.replace(/\.[^.]+$/, '').trim() || fallback
const CRC_TABLE = Uint32Array.from({ length: 256 }, (_, n) => {
  let c = n
  for (let i = 0; i < 8; i += 1) c = c & 1 ? 0xedb88320 ^ (c >>> 1) : c >>> 1
  return c >>> 0
})

const crc32 = (data: Uint8Array): number => {
  let crc = 0xffffffff
  for (const byte of data) crc = CRC_TABLE[(crc ^ byte) & 0xff] ^ (crc >>> 8)
  return (crc ^ 0xffffffff) >>> 0
}

const le = (value: number, bytes: number): Uint8Array => {
  return Uint8Array.from({ length: bytes }, (_, i) => (value >>> (i * 8)) & 0xff)
}

const join = (parts: Uint8Array[]): Uint8Array => {
  const out = new Uint8Array(parts.reduce((sum, part) => sum + part.length, 0))
  let offset = 0
  for (const part of parts) {
    out.set(part, offset)
    offset += part.length
  }
  return out
}

const zip = (files: Array<{ name: string; data: Uint8Array }>): Uint8Array => {
  const locals: Uint8Array[] = []
  const centrals: Uint8Array[] = []
  let offset = 0
  for (const file of files) {
    const name = encoder.encode(file.name)
    const crc = crc32(file.data)
    const local = join([
      le(0x04034b50, 4),
      le(20, 2),
      le(0x800, 2),
      le(0, 2),
      le(0, 2),
      le(0x21, 2),
      le(crc, 4),
      le(file.data.length, 4),
      le(file.data.length, 4),
      le(name.length, 2),
      le(0, 2),
      name,
      file.data,
    ])
    locals.push(local)
    centrals.push(
      join([
        le(0x02014b50, 4),
        le(20, 2),
        le(20, 2),
        le(0x800, 2),
        le(0, 2),
        le(0, 2),
        le(0x21, 2),
        le(crc, 4),
        le(file.data.length, 4),
        le(file.data.length, 4),
        le(name.length, 2),
        le(0, 2),
        le(0, 2),
        le(0, 2),
        le(0, 2),
        le(0, 4),
        le(offset, 4),
        name,
      ]),
    )
    offset += local.length
  }
  const central = join(centrals)
  return join([
    ...locals,
    central,
    le(0x06054b50, 4),
    le(0, 2),
    le(0, 2),
    le(files.length, 2),
    le(files.length, 2),
    le(central.length, 4),
    le(offset, 4),
    le(0, 2),
  ])
}

const xml = (value: string): string => {
  return value.replace(
    /[&<>"']/g,
    (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&apos;' })[c] ?? c,
  )
}

const runs = (text: string, bold = false, color?: string): string => {
  const bTag = bold ? '<w:b/>' : ''
  const cTag = color ? `<w:color w:val="${color}"/>` : ''
  const props = bTag || cTag ? `<w:rPr>${bTag}${cTag}</w:rPr>` : ''
  return `<w:r>${props}${text
    .split('\n')
    .map((line, i) => `${i ? '<w:br/>' : ''}<w:t xml:space="preserve">${xml(line)}</w:t>`)
    .join('')}</w:r>`
}

export const buildDocx = (
  fileName: string,
  utterances: Utterance[],
  meta?: TranscriptMeta,
): Uint8Array => {
  const title = meta?.title || fileName
  const source = meta?.source || fileName
  const dur = meta?.durStr ? ` (${meta.durStr})` : ''
  const speakers = meta?.speakers?.filter(Boolean) || []

  const headerParagraphs: string[] = [
    `<w:p><w:pPr><w:spacing w:after="160"/></w:pPr><w:r><w:rPr><w:b/><w:sz w:val="32"/><w:szCs w:val="32"/></w:rPr><w:t xml:space="preserve">Расшифровка встречи: ${xml(title)}</w:t></w:r></w:p>`,
    `<w:p><w:pPr><w:spacing w:after="60"/></w:pPr>${runs('Источник: ', true, '333333')}${runs(`${source}${dur}`, false, '555555')}</w:p>`,
  ]

  if (speakers.length > 0) {
    headerParagraphs.push(
      `<w:p><w:pPr><w:spacing w:after="140"/></w:pPr>${runs('Спикеры: ', true, '333333')}${runs(speakers.join(', '), false, '555555')}</w:p>`,
    )
  }

  headerParagraphs.push(
    `<w:p><w:pPr><w:pBdr><w:bottom w:val="single" w:sz="6" w:space="8" w:color="D0D7DE"/></w:pBdr><w:spacing w:after="240"/></w:pPr></w:p>`,
  )

  const bodyParagraphs = utterances.flatMap((u) => [
    `<w:p><w:pPr><w:keepNext/><w:spacing w:before="140" w:after="40"/></w:pPr>${runs(`[${fmtClockShort(u.start)}] ${u.speaker || 'Спикер'}:`, true, '1F2328')}</w:p>`,
    `<w:p><w:pPr><w:spacing w:after="100"/></w:pPr>${runs(u.text || '', false, '24292F')}</w:p>`,
  ])

  const documentXml = `<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>${headerParagraphs.join('')}${bodyParagraphs.join('')}<w:sectPr><w:pgSz w:w="11906" w:h="16838"/><w:pgMar w:top="1134" w:right="1134" w:bottom="1134" w:left="1134"/></w:sectPr></w:body></w:document>`
  const contentTypes = `<?xml version="1.0" encoding="UTF-8"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>`
  const rels = `<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>`
  return zip([
    { name: '[Content_Types].xml', data: encoder.encode(contentTypes) },
    { name: '_rels/.rels', data: encoder.encode(rels) },
    { name: 'word/document.xml', data: encoder.encode(documentXml) },
  ])
}

const saveBinary = async (
  defaultName: string,
  bytes: Uint8Array,
  type: { mime: string; description: string; accept: Record<string, string[]> },
): Promise<void> => {
  try {
    const res = await fetch(`/api/export/save_dialog?name=${encodeURIComponent(defaultName)}`, {
      method: 'POST',
      // SAFETY: буферы создаются локально через new Uint8Array, SharedArrayBuffer не используется.
      body: bytes.buffer as ArrayBuffer,
    })
    if (!res.ok) {
      // HTTP 413 (>16 МБ) должен уйти в showSaveFilePicker / Blob ниже.
      if (res.status !== 413) {
        const data = await readJsonSafe<OkResponse & { error?: string }>(res).catch(() => null)
        toast(`Ошибка сохранения: ${data?.error || `HTTP ${res.status}`}`, 'error')
        return
      }
    } else {
      const data = await readJsonSafe<
        OkResponse & {
          path?: string
          cancelled?: boolean
          no_dialog?: boolean
        }
      >(res)
      if (data.ok && data.path) {
        toast(`Файл сохранён: ${data.path}`)
        return
      }
      if (data.cancelled) {
        return
      }
      if (data.error) {
        toast(`Ошибка сохранения: ${data.error}`, 'error')
        return
      }
    }
  } catch {
    // Сеть недоступна: fallback ниже
  }

  const win: Window & {
    showSaveFilePicker?: (options: {
      suggestedName?: string
      types?: Array<{ description: string; accept: Record<string, string[]> }>
    }) => Promise<{
      createWritable: () => Promise<{
        write: (data: unknown) => Promise<void>
        close: () => Promise<void>
      }>
    }>
  } = window
  if (typeof win.showSaveFilePicker === 'function') {
    try {
      const handle = await win.showSaveFilePicker({
        suggestedName: defaultName,
        types: [{ description: type.description, accept: type.accept }],
      })
      const writable = await handle.createWritable()
      await writable.write(bytes)
      await writable.close()
      toast(`Файл сохранён: ${defaultName}`)
      return
    } catch (err: unknown) {
      if (isAbortError(err)) {
        return
      }
    }
  }

  // SAFETY: буферы создаются локально через new Uint8Array, SharedArrayBuffer не используется.
  const blob = new Blob([bytes.buffer as ArrayBuffer], { type: type.mime })
  const url = URL.createObjectURL(blob)
  const link = document.createElement('a')
  link.href = url
  link.download = defaultName
  document.body.appendChild(link)
  link.click()
  document.body.removeChild(link)
  setTimeout(() => URL.revokeObjectURL(url), 1000)
  toast(`Файл скачан: ${defaultName}`)
}

export const exportDocx = async (
  fileName: string,
  utterances: Utterance[],
  meta?: TranscriptMeta,
): Promise<void> => {
  const bytes = buildDocx(fileName, utterances, meta)
  const defaultName = `${fileStem(fileName, 'Расшифровка')}.docx`
  await saveBinary(defaultName, bytes, {
    mime: 'application/vnd.openxmlformats-officedocument.wordprocessingml.document',
    description: 'Word Document (*.docx)',
    accept: {
      'application/vnd.openxmlformats-officedocument.wordprocessingml.document': ['.docx'],
    },
  })
}

export const exportSubtitles = async (
  fileName: string,
  utterances: Utterance[],
  format: 'srt' | 'vtt',
): Promise<void> => {
  const base = fileStem(fileName, 'Расшифровка')
  const name = `${base}.${format}`
  const bytes = encoder.encode(format === 'srt' ? buildSrt(utterances) : buildVtt(utterances))
  await saveBinary(name, bytes, {
    mime: format === 'srt' ? 'application/x-subrip;charset=utf-8' : 'text/vtt;charset=utf-8',
    description: format === 'srt' ? 'SubRip (*.srt)' : 'WebVTT (*.vtt)',
    accept:
      format === 'srt'
        ? { 'application/x-subrip': ['.srt'], 'text/plain': ['.srt'] }
        : { 'text/vtt': ['.vtt'] },
  })
}

export const buildComposedMarkdown = (
  summaryMarkdown: string,
  transcriptMarkdown: string,
): string => {
  const summary = String(summaryMarkdown || '').trim()
  const transcript = String(transcriptMarkdown || '').trim()
  if (summary && transcript) return `${summary}\n\n---\n\n${transcript}`
  return summary || transcript
}

export const downloadMarkdown = async (fileName: string, markdown: string): Promise<void> => {
  const base = fileStem(fileName, 'Расшифровка')
  const name = `${base}.md`
  const bytes = new TextEncoder().encode(markdown)
  await saveBinary(name, bytes, {
    mime: 'text/markdown;charset=utf-8',
    description: 'Markdown (*.md)',
    accept: { 'text/markdown': ['.md'], 'text/plain': ['.md'] },
  })
}

export const printTranscript = (): void => {
  window.print()
}
