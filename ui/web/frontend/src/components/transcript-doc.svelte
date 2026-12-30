<script lang="ts">
import { tick } from 'svelte'
import type { SpeakerInfo, SpeechMetrics, Utterance } from '../lib/api'
import { fmtClockShort, speakerColor } from '../lib/api'
import { errText } from '../lib/guards.ts'
import { escapeHtml, inline } from '../lib/markdown.ts'
import { peopleState } from '../lib/people.svelte.ts'
import { addHotword } from '../lib/settings.svelte.ts'
import type { SelectedEvidence } from '../lib/summary-evidence.ts'
import { toast } from '../lib/toast.svelte.ts'
import { editTranscript, saveSpeakerVoiceprint } from '../lib/transcript.svelte.ts'

type Props = {
  utterances: Utterance[]
  markdown: string
  file?: string
  speakers?: SpeakerInfo[]
  speakersOpen?: boolean
  metrics?: SpeechMetrics | null
  currentTime?: number
  inert?: boolean
  selectedEvidence?: SelectedEvidence | null
  playingTurn?: number
  isPlayingEvidence?: boolean
  showBackToSummary?: boolean
  meta?: {
    title: string
    source: string
    durStr?: string
    speakers?: string[]
  }
  onseek?: (sec: number) => void
  onopenspeakers?: () => void
  onbacktosummary?: () => void
  onevidencecursor?: (cursor: number) => void
  ontoggleplayevidence?: () => void
  onclearevidence?: () => void
}
let {
  utterances,
  markdown,
  file = '',
  speakers = [],
  speakersOpen = true,
  metrics = null,
  currentTime = 0,
  inert = false,
  selectedEvidence = null,
  playingTurn = -1,
  isPlayingEvidence = false,
  showBackToSummary = false,
  meta,
  onseek,
  onopenspeakers,
  onbacktosummary,
  onevidencecursor,
  ontoggleplayevidence,
  onclearevidence,
}: Props = $props()

let search = $state('')
let follow = $state(true)
let doc: HTMLElement | null = $state(null)
let docBody: HTMLElement | null = $state(null)
let editingIndex = $state(-1)
let draft = $state('')
let editor: HTMLElement | null = $state(null)
let saving = $state(false)
let speakerMenu = $state<{ index: number; x: number; y: number } | null>(null)
let renameValue = $state('')
let rememberVoice = $state(false)
let selectedPackId = $state<string | undefined>(undefined)
let menuInput: HTMLInputElement | null = $state(null)
let wordMenu = $state<{ index: number; word: string; x: number; y: number } | null>(null)
let heardValue = $state('')
let correctValue = $state('')
let menuWordInput: HTMLInputElement | null = $state(null)
let wordMenuEl: HTMLElement | null = $state(null)
let speakerMenuEl: HTMLElement | null = $state(null)
let selectedPhrase = $state('')
let selectionPos = $state<{ x: number; y: number; top: number; bottom: number } | null>(null)

const fitIntoView = (
  el: HTMLElement | null,
  pos: { x: number; y: number },
  anchor: { top: number; bottom: number },
): { x: number; y: number } => {
  if (!el) return pos
  const r = el.getBoundingClientRect()
  let { x, y } = pos
  if (r.right > window.innerWidth - 8) x = Math.max(8, x - (r.right - (window.innerWidth - 8)))
  if (r.bottom > window.innerHeight - 8) {
    const above = anchor.top - r.height - 6
    y = above >= 8 ? above : Math.max(8, window.innerHeight - r.height - 8)
  }
  return { x, y }
}
let menuSpeaker = $derived(speakerMenu ? utterances[speakerMenu.index]?.speaker || 'Спикер' : '')
let pendingEdit = $state(-1)
let activeTime = $derived(Math.round(currentTime * 4) / 4)
let activeIndex = $derived.by(() => {
  // Плеер отдаёт время до 60 раз в секунду: квантование вынесено в derived,
  // чтобы пересчёт активной реплики не шёл на каждом кадре.
  const t = activeTime
  if (t <= 0 || !utterances.length) return -1
  // При перекрытиях каналов один момент покрывают две реплики: берём начавшуюся
  // позже, иначе подсветка прыгает на предыдущую.
  let bestIdx = -1
  let bestStart = -1
  for (let i = 0; i < utterances.length; i++) {
    const u = utterances[i]
    const end = u.end ?? utterances[i + 1]?.start ?? Number.POSITIVE_INFINITY
    if (t >= u.start && t <= end) {
      if (u.start >= bestStart) {
        bestStart = u.start
        bestIdx = i
      }
    }
  }
  if (bestIdx >= 0) return bestIdx

  // В коротких паузах между репликами держим последнюю отзвучавшую (до 1.5 с)
  for (let i = utterances.length - 1; i >= 0; i--) {
    const u = utterances[i]
    const end = u.end ?? u.start
    if (t >= end && t - end <= 1.5) {
      return i
    }
  }
  return -1
})

$effect(() => {
  if (follow && activeIndex >= 0) scrollActive()
})

const scrollActive = (): void => {
  doc
    ?.querySelector(`[data-utt="${activeIndex}"]`)
    ?.scrollIntoView({ block: 'center', behavior: 'smooth' })
}

const FOLLOW_STOP_KEYS = new Set(['ArrowUp', 'ArrowDown', 'PageUp', 'PageDown', 'Home', 'End', ' '])

const disableFollow = (): void => {
  follow = false
}

const onWindowPointerDown = (e: PointerEvent): void => {
  // Клик мимо текста, по самой области прокрутки, — это захват скроллбара:
  // колесо и клавиши follow уже отключают, перетаскивание полосы ими не ловится.
  // Скроллится .markdown-body, а не внешний контейнер.
  if (e.target === docBody) disableFollow()
}

const onWindowKeydown = (e: KeyboardEvent): void => {
  const target = e.target instanceof HTMLElement ? e.target : null
  if (
    target &&
    (target.tagName === 'INPUT' ||
      target.tagName === 'TEXTAREA' ||
      target.tagName === 'SELECT' ||
      target.isContentEditable)
  ) {
    return
  }
  if (FOLLOW_STOP_KEYS.has(e.key)) disableFollow()
}

const applyChange = async (change: {
  index?: number
  text?: string
  speaker?: string
  old_speaker?: string
}): Promise<boolean> => {
  if (!file || saving) return false
  saving = true
  try {
    await editTranscript(file, change)
    // Редактор закрываем до обработки отложенного клика: иначе blur
    // увидит прежний editingIndex и сохранит ту же реплику второй раз.
    editingIndex = -1
    return true
  } catch (e) {
    toast(`Не удалось сохранить правку: ${errText(e)}`, 'error')
    return false
  } finally {
    saving = false
    // Клик по другой реплике приходит вместе с blur-сохранением предыдущей:
    // запомненный индекс открываем сразу после ответа сервера.
    if (pendingEdit >= 0) {
      const index = pendingEdit
      pendingEdit = -1
      void startEdit(index)
    }
  }
}

const startEdit = async (index: number, point?: { x: number; y: number }): Promise<void> => {
  if (index < 0 || index >= utterances.length) return
  if (saving) {
    pendingEdit = index
    return
  }
  if (editingIndex >= 0 && editingIndex !== index && !(await saveText(editingIndex, false))) return
  speakerMenu = null
  editingIndex = index
  draft = utterances[index].text || ''
  await tick()
  if (!editor) return
  editor.focus({ preventScroll: true })

  let range: Range | null = null
  const d: Document & {
    caretPositionFromPoint?: (x: number, y: number) => { offsetNode: Node; offset: number } | null
    caretRangeFromPoint?: (x: number, y: number) => Range | null
  } = document
  if (point && d.caretPositionFromPoint) {
    const pos = d.caretPositionFromPoint(point.x, point.y)
    if (pos) {
      range = document.createRange()
      range.setStart(pos.offsetNode, pos.offset)
    }
  } else if (point && d.caretRangeFromPoint) {
    range = d.caretRangeFromPoint(point.x, point.y)
  }
  if (!range) {
    range = document.createRange()
    range.selectNodeContents(editor)
    range.collapse(!point)
  } else {
    range.collapse(true)
  }
  const selection = window.getSelection()
  selection?.removeAllRanges()
  selection?.addRange(range)
}

const saveText = async (index: number, moveNext: boolean): Promise<boolean> => {
  if (editingIndex !== index || saving) return false
  if (!(await applyChange({ index, text: draft }))) return false
  editingIndex = -1
  const next = utterances[index + 1]
  const query = search.trim().toLowerCase()
  const nextMatches =
    next && `${next.speaker || ''} ${next.text || ''}`.toLowerCase().includes(query)
  if (moveNext && next && (!query || nextMatches)) await startEdit(index + 1)
  return true
}

const onEditorKey = (e: KeyboardEvent, index: number): void => {
  if (e.key === 'Enter' && !e.shiftKey) {
    e.preventDefault()
    void saveText(index, true)
  } else if (e.key === 'Escape') {
    e.preventDefault()
    e.stopPropagation()
    draft = utterances[index]?.text || ''
    editingIndex = -1
  }
}

const menuSpeakerInfo = $derived.by((): SpeakerInfo | undefined => {
  if (!speakerMenu) return undefined
  const raw = (utterances[speakerMenu.index]?.speaker || '').trim().toLowerCase()
  if (!raw) return undefined
  return speakers.find(
    (s) =>
      (s.matched_name || '').trim().toLowerCase() === raw ||
      (s.name || '').trim().toLowerCase() === raw,
  )
})

const filteredMenuPeople = $derived.by(() => {
  const q = renameValue.trim().toLowerCase()
  const list = q
    ? peopleState.list.filter(
        (p) => p.name.toLowerCase().includes(q) || (p.role || '').toLowerCase().includes(q),
      )
    : peopleState.list
  return list.slice(0, 6)
})

const stripSpeakers = $derived.by(() => {
  const byKey = new Map<string, { name: string; matched: boolean; share: number; dur: number }>()
  for (const spk of speakers) {
    const name = (spk.matched_name || spk.name || 'Спикер').trim()
    const key = name.toLowerCase()
    const prev = byKey.get(key)
    if (!prev) {
      byKey.set(key, { name, matched: Boolean(spk.matched), share: 0, dur: 0 })
    } else if (spk.matched) {
      prev.matched = true
    }
  }
  if (metrics?.speakers?.length) {
    for (const ms of metrics.speakers) {
      const entry = byKey.get(ms.name.trim().toLowerCase())
      if (entry) entry.share += ms.share
    }
  } else {
    let totalDur = 0
    for (const u of utterances) {
      const d = Math.max(0.2, (u.end ?? u.start) - u.start)
      totalDur += d
      const key = (u.speaker || 'Спикер').trim().toLowerCase()
      const entry = byKey.get(key)
      if (entry) entry.dur += d
    }
    if (totalDur > 0) {
      for (const entry of byKey.values()) {
        entry.share = entry.dur / totalDur
      }
    }
  }
  return [...byKey.values()]
    .map((e) => ({ name: e.name, matched: e.matched, pct: Math.round(e.share * 100) }))
    .sort((a, b) => b.pct - a.pct)
})

const openSpeakerMenu = async (e: MouseEvent, index: number): Promise<void> => {
  if (speakerMenu?.index === index) {
    speakerMenu = null
    return
  }
  const rect =
    e.currentTarget instanceof HTMLElement ? e.currentTarget.getBoundingClientRect() : new DOMRect()
  const estW = 280
  speakerMenu = {
    index,
    x: Math.max(8, Math.min(rect.left, window.innerWidth - estW - 8)),
    y: rect.bottom + 6,
  }
  const currentName = utterances[index]?.speaker || 'Спикер'
  renameValue = currentName
  selectedPackId = undefined
  const raw = currentName.trim().toLowerCase()
  const spk = speakers.find(
    (s) =>
      (s.matched_name || '').trim().toLowerCase() === raw ||
      (s.name || '').trim().toLowerCase() === raw,
  )
  rememberVoice = Boolean(spk && !spk.matched)
  await tick()
  if (speakerMenu) {
    const fitted = fitIntoView(speakerMenuEl, { x: speakerMenu.x, y: speakerMenu.y }, rect)
    speakerMenu = { ...speakerMenu, ...fitted }
  }
  menuInput?.focus()
  menuInput?.select()
}

const renameSpeaker = async (): Promise<void> => {
  if (!speakerMenu || !renameValue.trim() || saving) return
  const targetName = renameValue.trim()
  const spk = menuSpeakerInfo
  if (rememberVoice && spk) {
    saving = true
    try {
      const sample = spk.samples?.[0] ?? spk.sample ?? undefined
      const ok = await saveSpeakerVoiceprint({
        oldName: spk.name || menuSpeaker,
        name: targetName,
        embedding: spk.embedding ?? null,
        sample: sample
          ? { start: sample.start, end: sample.end ?? sample.start, channel: sample.channel }
          : undefined,
        packId: selectedPackId ?? spk.matched_pack_id ?? undefined,
      })
      if (ok) speakerMenu = null
    } finally {
      saving = false
    }
    return
  }
  if (await applyChange({ old_speaker: menuSpeaker, speaker: targetName })) speakerMenu = null
}

const detachSpeaker = async (index: number): Promise<void> => {
  if (!file || saving || index < 0 || index >= utterances.length) return
  const allSpeakers = new Set(utterances.map((u) => u.speaker || ''))
  let newName = 'Новый собеседник'
  if (allSpeakers.has(newName)) {
    let num = 2
    while (allSpeakers.has(`Новый собеседник ${num}`)) num += 1
    newName = `Новый собеседник ${num}`
  }
  if (await applyChange({ index, speaker: newName })) {
    toast(`Реплика вынесена в карточку «${newName}»`)
    await tick()
    const cards = Array.from(document.querySelectorAll<HTMLElement>('.speaker-card'))
    const targetCard =
      cards.find((c) => (c.querySelector('.speaker-name')?.textContent || '').trim() === newName) ||
      document.querySelector<HTMLElement>('.speaker-card:not(.matched)')
    targetCard?.scrollIntoView({ behavior: 'auto', block: 'nearest' })
    const input = targetCard?.querySelector<HTMLInputElement>('.assign-name-input')
    input?.focus()
  }
}

const onUttTextClick = async (e: MouseEvent, index: number): Promise<void> => {
  const t = e.target instanceof HTMLElement ? e.target.closest<HTMLElement>('[data-w]') : null
  if (t && index >= 0) {
    e.stopPropagation()
    await openWordMenu(e, index, t.dataset.w || '')
  }
}

const openWordMenu = async (e: MouseEvent, index: number, word: string): Promise<void> => {
  if (!word) return
  const anchor = e.target instanceof HTMLElement ? e.target.getBoundingClientRect() : new DOMRect()
  const estW = 250
  wordMenu = {
    index,
    word,
    x: Math.max(8, Math.min(anchor.left, window.innerWidth - estW - 8)),
    y: anchor.bottom + 6,
  }
  heardValue = word
  correctValue = ''
  await tick()
  if (wordMenu) {
    const fitted = fitIntoView(wordMenuEl, { x: wordMenu.x, y: wordMenu.y }, anchor)
    wordMenu = { ...wordMenu, ...fitted }
  }
  menuWordInput?.focus()
}

const saveWord = async (): Promise<void> => {
  if (!wordMenu) return
  const heard = heardValue.trim()
  const correct = correctValue.trim()
  if (!heard) return
  const entry =
    correct && correct.toLowerCase() !== heard.toLowerCase() ? `${heard} => ${correct}` : heard
  if (await addHotword(entry)) wordMenu = null
}

const onWordMenuKey = (e: KeyboardEvent): void => {
  if (e.key === 'Escape') {
    e.preventDefault()
    e.stopPropagation()
    wordMenu = null
  } else if (e.key === 'Enter' && e.target instanceof HTMLInputElement) {
    e.preventDefault()
    void saveWord()
  }
}

const onMenuKey = (e: KeyboardEvent): void => {
  if (e.key === 'Escape') {
    e.preventDefault()
    e.stopPropagation()
    speakerMenu = null
  } else if (e.key === 'Enter') {
    e.preventDefault()
    void renameSpeaker()
  }
}

const wordsHtml = (u: Utterance): string => {
  const ws = u.words
  const plain = (u.text || '').split(/\s+/).filter(Boolean)
  if (!ws || ws.length === 0 || ws.length !== plain.length) return escapeHtml(u.text || '')
  return ws
    .map((w) => {
      if (!w.needs_review) return escapeHtml(w.w)
      const conf = typeof w.conf === 'number' ? w.conf.toFixed(2) : '?'
      const title = `Уверенность ${conf} — клик: добавить в словарь`
      return `<span class="w low" data-w="${escapeHtml(w.w)}" title="${escapeHtml(title)}">${escapeHtml(w.w)}</span>`
    })
    .join(' ')
}

const onSelectionChange = (): void => {
  if (!doc || editingIndex >= 0) {
    selectedPhrase = ''
    selectionPos = null
    return
  }
  const sel = window.getSelection()
  if (!sel || sel.isCollapsed || sel.rangeCount === 0) {
    selectedPhrase = ''
    selectionPos = null
    return
  }
  const range = sel.getRangeAt(0)
  const container = range.commonAncestorContainer
  const el = container instanceof HTMLElement ? container : container.parentElement
  if (!el || !doc.contains(el) || el.closest('[contenteditable="true"]')) {
    selectedPhrase = ''
    selectionPos = null
    return
  }
  const text = sel.toString().replace(/\s+/g, ' ').trim()
  if (!text || text.length > 64 || text.split(' ').length > 4) {
    selectedPhrase = ''
    selectionPos = null
    return
  }
  const r = range.getBoundingClientRect()
  selectedPhrase = text
  selectionPos = { x: r.left, y: r.bottom + 6, top: r.top, bottom: r.bottom }
}

const openSelectedToDict = async (): Promise<void> => {
  const phrase = selectedPhrase.trim()
  if (!phrase) return
  const pos = selectionPos
  const estW = 250
  wordMenu = {
    index: 0,
    word: phrase,
    x: pos ? Math.max(8, Math.min(pos.x, window.innerWidth - estW - 8)) : 24,
    y: pos ? pos.y : 72,
  }
  heardValue = phrase
  correctValue = ''
  selectedPhrase = ''
  selectionPos = null
  window.getSelection()?.removeAllRanges()
  await tick()
  if (wordMenu && pos) {
    const fitted = fitIntoView(wordMenuEl, { x: wordMenu.x, y: wordMenu.y }, pos)
    wordMenu = { ...wordMenu, ...fitted }
  }
  menuWordInput?.focus()
}

type Block = {
  kind: 'utt'
  time: string
  speaker: string
  html: string
  search: string
  sec: number
  index: number
}

type Raw = {
  kind: 'h1' | 'h2' | 'h3' | 'p' | 'hr' | 'ul'
  text?: string
  items?: string[]
}

// Структурированные блоки: utterances — источник истины, иначе лёгкий разбор md.
let blocks = $derived.by((): (Block | Raw)[] => {
  if (utterances.length > 0) {
    return utterances.map((u, index) => ({
      kind: 'utt' as const,
      time: fmtClockShort(u.start),
      speaker: u.speaker || 'Спикер',
      html: wordsHtml(u),
      search: `${fmtClockShort(u.start)} ${u.speaker || ''} ${u.text || ''}`.toLowerCase(),
      sec: u.start,
      index,
    }))
  }
  const out: (Block | Raw)[] = []
  let list: string[] | null = null
  const flush = () => {
    if (list) {
      out.push({ kind: 'ul', items: list })
      list = null
    }
  }
  for (const line of String(markdown).split('\n')) {
    const t = line.trim()
    if (!t) {
      flush()
      continue
    }
    if (t === '---') {
      flush()
      out.push({ kind: 'hr' })
      continue
    }
    if (t.startsWith('### ')) {
      flush()
      out.push({ kind: 'h3', text: t.slice(4) })
      continue
    }
    if (t.startsWith('## ')) {
      flush()
      out.push({ kind: 'h2', text: t.slice(3) })
      continue
    }
    if (t.startsWith('# ')) {
      flush()
      out.push({ kind: 'h1', text: t.slice(2) })
      continue
    }
    const m = t.match(/^\*\*\[([^\]]+)\]\s+([^:]+):\*\*\s?(.*)$/)
    if (m) {
      flush()
      const p = m[1].split(':').map(Number)
      const sec =
        p.length === 2 ? p[0] * 60 + p[1] : p.length === 3 ? p[0] * 3600 + p[1] * 60 + p[2] : 0
      out.push({
        kind: 'utt',
        time: `[${m[1]}]`,
        speaker: m[2],
        html: inline(m[3]),
        search: `${m[1]} ${m[2]} ${m[3]}`.toLowerCase(),
        sec,
        index: -1,
      } satisfies Block)
      continue
    }
    const li = t.match(/^[-*]\s+(.*)$/)
    if (li) {
      list ??= []
      list.push(li[1])
      continue
    }
    flush()
    const isMeta = /^\*\*.+\*\*$/.test(t)
    out.push({ kind: 'p', text: t, items: isMeta ? ['meta'] : [] })
  }
  flush()
  return out
})

let q = $derived(search.trim().toLowerCase())
let uttTotal = $derived(blocks.filter((b) => b.kind === 'utt').length)
let hitCount = $derived(
  q ? blocks.filter((b) => b.kind === 'utt' && b.search.includes(q)).length : 0,
)
let evidenceTurnSet = $derived(new Set(selectedEvidence?.turns ?? []))
let focusedEvidenceTurn = $derived(
  selectedEvidence
    ? (selectedEvidence.turns[selectedEvidence.cursor] ?? selectedEvidence.turns[0] ?? -1)
    : -1,
)
let lastEvidenceScrollSeq = 0

$effect(() => {
  const ev = selectedEvidence
  if (!ev || ev.scrollSeq === lastEvidenceScrollSeq) return
  lastEvidenceScrollSeq = ev.scrollSeq
  const targetTurn = ev.turns[ev.cursor] ?? ev.turns[0]
  if (targetTurn === undefined) return
  if (
    q &&
    !blocks.some((b) => b.kind === 'utt' && b.index === targetTurn && b.search.includes(q))
  ) {
    search = ''
  }
  follow = false
  void tick().then(() => {
    doc
      ?.querySelector<HTMLElement>(`[data-utt="${targetTurn}"]`)
      ?.scrollIntoView({ block: 'center', behavior: 'smooth' })
  })
})
</script>

<svelte:window onwheel={disableFollow} ontouchstart={disableFollow} onpointerdown={onWindowPointerDown} onkeydown={onWindowKeydown} />
<svelte:document onselectionchange={onSelectionChange} />

<div class="transcript-doc" bind:this={doc} {inert}>
  <div class="transcript-doc-header">
    <div class="pane-title">Текст расшифровки</div>
    <div class="doc-header-right">
      {#if selectedPhrase}
        <button
          type="button"
          class="btn-secondary btn-sm doc-dict-btn"
          onmousedown={(e) => e.preventDefault()}
          onclick={() => void openSelectedToDict()}
        >
          + В словарь
        </button>
      {/if}
      <div class="doc-search-box">
        <svg class="search-icon" width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <circle cx="11" cy="11" r="8"></circle>
          <line x1="21" y1="21" x2="16.65" y2="16.65"></line>
        </svg>
        <input
          type="search"
          class="doc-search-input"
          placeholder="Поиск по тексту…"
          autocomplete="off"
          aria-label="Поиск по тексту расшифровки"
          bind:value={search}
        />
        {#if search.trim()}
          {#if uttTotal > 0}
            <span class="doc-search-count">{hitCount} из {uttTotal}</span>
          {/if}
          <button
            type="button"
            class="doc-search-clear"
            onclick={() => (search = '')}
            aria-label="Очистить поиск"
            title="Очистить"
          >
            ✕
          </button>
        {/if}
      </div>
    </div>
  </div>
  {#if !speakersOpen && stripSpeakers.length > 0}
    <div class="speakers-strip" role="region" aria-label="Участники встречи">
      {#each stripSpeakers as spk (spk.name)}
        <button
          type="button"
          class="speakers-strip-chip {spk.matched ? '' : 'is-unmatched'}"
          title="Открыть панель спикеров"
          onclick={() => onopenspeakers?.()}
        >
          <span
            class="speakers-strip-dot"
            style={`background: ${spk.matched ? speakerColor(spk.name) : 'var(--accent-amber)'}`}
            aria-hidden="true"
          ></span>
          <span class="speakers-strip-name">{spk.name}</span>
          {#if spk.pct > 0}
            <span class="speakers-strip-pct">{spk.pct}%</span>
          {/if}
        </button>
      {/each}
    </div>
  {/if}
  {#if selectedEvidence && selectedEvidence.turns.length > 0}
    <div class="evidence-bar" role="region" aria-label="Выбранная опора из итогов">
      {#if showBackToSummary}
        <button
          type="button"
          class="evidence-back-btn"
          onclick={() => onbacktosummary?.()}
        >
          <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.3" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <polyline points="15 18 9 12 15 6" />
          </svg>
          <span>К итогам</span>
        </button>
      {/if}
      <span class="evidence-bar-text" title={selectedEvidence.text}>{selectedEvidence.text}</span>
      <div class="evidence-bar-actions">
        {#if selectedEvidence.turns.length > 1}
          <div class="evidence-stepper" role="group" aria-label="Навигация по репликам">
            <button
              type="button"
              class="evidence-step-btn"
              aria-label="Предыдущая реплика"
              title="Предыдущая реплика"
              onclick={() => {
                const len = selectedEvidence.turns.length
                onevidencecursor?.((selectedEvidence.cursor - 1 + len) % len)
              }}
            >
              <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                <polyline points="15 18 9 12 15 6" />
              </svg>
            </button>
            <span class="evidence-step-pos">
              {selectedEvidence.cursor + 1} / {selectedEvidence.turns.length}
            </span>
            <button
              type="button"
              class="evidence-step-btn"
              aria-label="Следующая реплика"
              title="Следующая реплика"
              onclick={() => {
                const len = selectedEvidence.turns.length
                onevidencecursor?.((selectedEvidence.cursor + 1) % len)
              }}
            >
              <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                <polyline points="9 18 15 12 9 6" />
              </svg>
            </button>
          </div>
        {/if}
        <button
          type="button"
          class="evidence-play-btn {isPlayingEvidence ? 'is-playing' : ''}"
          onclick={() => ontoggleplayevidence?.()}
        >
          {#if isPlayingEvidence}
            <svg width="9" height="9" viewBox="0 0 10 10" fill="currentColor" aria-hidden="true">
              <rect x="1.5" y="1.5" width="7" height="7" rx="1.2" />
            </svg>
            <span>Стоп</span>
          {:else}
            <svg width="9" height="9" viewBox="0 0 10 10" fill="currentColor" aria-hidden="true">
              <polygon points="2,1 9,5 2,9" />
            </svg>
            <span>Склейка</span>
          {/if}
        </button>
        <button
          type="button"
          class="evidence-clear-btn"
          aria-label="Снять подсветку"
          title="Снять подсветку"
          onclick={() => onclearevidence?.()}
        >
          <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.3" stroke-linecap="round" aria-hidden="true">
            <line x1="18" y1="6" x2="6" y2="18" />
            <line x1="6" y1="6" x2="18" y2="18" />
          </svg>
        </button>
      </div>
    </div>
  {/if}
  <div class="markdown-body" bind:this={docBody}>
    {#if meta && utterances && utterances.length > 0}
      <div class="print-meta-header">
        <h1 class="print-meta-title">Расшифровка встречи: {meta.title}</h1>
        <div class="print-meta-line">
          <strong>Источник:</strong> <code>{meta.source}</code>{#if meta.durStr} ({meta.durStr}){/if}
        </div>
        {#if meta.speakers && meta.speakers.length > 0}
          <div class="print-meta-line">
            <strong>Спикеры:</strong> {meta.speakers.join(', ')}
          </div>
        {/if}
        <hr class="print-meta-divider" />
      </div>
    {/if}
    {#each blocks as b, i (i)}
      {#if b.kind === 'utt' && (!q || b.search.includes(q))}
        <div
          class="utt utterance {b.search.includes(q) && q ? 'highlight' : ''} {b.index === activeIndex ? 'active' : ''} {evidenceTurnSet.has(b.index) ? 'evidence-linked' : ''} {b.index === focusedEvidenceTurn ? 'evidence-current' : ''} {b.index === playingTurn ? 'evidence-playing' : ''}"
          data-utt={b.index}
          style={`--spk: ${speakerColor(b.speaker)}`}
        >
          <button
            type="button"
            class="utt-time-btn"
            title="Воспроизвести с этого момента"
            aria-label={`Воспроизвести с ${b.time}`}
            onclick={() => onseek?.(b.sec)}
          >
            {b.time}
          </button>
          <div class="utt-body">
            <button
              type="button"
              class="utt-speaker speaker-chip"
              disabled={b.index < 0}
              title="Управление спикером"
              onclick={(e) => void openSpeakerMenu(e, b.index)}
            >
              {b.speaker}
            </button>
            {#if b.index >= 0 && editingIndex !== b.index}
              <div class="utt-actions">
                <button
                  type="button"
                  class="utt-detach-btn"
                  title="Вынести реплику в отдельного спикера"
                  onclick={() => void detachSpeaker(b.index)}
                >
                  <svg width="11" height="11" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                    <path d="M16 21v-2a4 4 0 0 0-4-4H6a4 4 0 0 0-4 4v2"/>
                    <circle cx="9" cy="7" r="4"/>
                    <line x1="19" y1="8" x2="19" y2="14"/>
                    <line x1="22" y1="11" x2="16" y2="11"/>
                  </svg>
                  <span>Другой спикер</span>
                </button>
                <button
                  type="button"
                  class="utt-edit-btn"
                  title="Редактировать реплику"
                  aria-label="Редактировать реплику"
                  onclick={() => void startEdit(b.index)}
                >
                  <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                    <path d="M17 3a2.8 2.8 0 1 1 4 4L7.5 20.5 2 22l1.5-5.5Z"></path>
                  </svg>
                </button>
              </div>
            {/if}
            {#if editingIndex === b.index}
              <div
                class="utt-text editing"
                contenteditable="true"
                role="textbox"
                aria-multiline="true"
                aria-label="Редактировать реплику"
                tabindex="0"
                bind:this={editor}
                bind:innerText={draft}
                onkeydown={(e) => onEditorKey(e, b.index)}
                onblur={() => {
                  if (editingIndex === b.index && !saving) void saveText(b.index, false)
                }}
              ></div>
            {:else if b.index >= 0}
              <div
                class="utt-text"
                role="textbox"
                aria-label="Редактировать реплику"
                tabindex="0"
                onclick={(e) => void onUttTextClick(e, b.index)}
                onkeydown={(e) => {
                  if (e.key === 'Enter' || e.key === ' ') {
                    e.preventDefault()
                    void startEdit(b.index)
                  }
                }}
              >{@html b.html}</div>
            {:else}
              <div class="utt-text">{@html b.html}</div>
            {/if}
          </div>
        </div>
      {:else if b.kind === 'h1'}
        <h1>{b.text}</h1>
      {:else if b.kind === 'h2'}
        <h2>{b.text}</h2>
      {:else if b.kind === 'h3'}
        <h3>{b.text}</h3>
      {:else if b.kind === 'hr'}
        <hr />
      {:else if b.kind === 'ul'}
        <ul>
          {#each b.items ?? [] as item, j (j)}
            <li>{@html inline(item)}</li>
          {/each}
        </ul>
      {:else if b.kind === 'p'}
        {#if b.items?.[0] === 'meta'}
          <p class="md-meta">{@html inline(b.text ?? '')}</p>
        {:else}
          <p>{@html inline(b.text ?? '')}</p>
        {/if}
      {/if}
    {/each}
    {#if q && hitCount === 0}
      <div class="empty-note">Ничего не найдено</div>
    {/if}
  </div>
  {#if !follow && activeIndex >= 0}
    <button type="button" class="follow-current" onclick={() => { follow = true; scrollActive() }}>
      К текущей реплике
    </button>
  {/if}
  {#if speakerMenu}
    <button type="button" class="speaker-popover-backdrop" aria-label="Закрыть меню спикера" onclick={() => (speakerMenu = null)}></button>
    <div
      class="speaker-popover speaker-rename-popover"
      role="dialog"
      aria-label="Переименовать спикера"
      tabindex="-1"
      bind:this={speakerMenuEl}
      style={`left: ${speakerMenu.x}px; top: ${speakerMenu.y}px`}
      onkeydown={onMenuKey}
    >
      <div class="speaker-rename-title">Спикер во всей встрече</div>
      <div class="speaker-rename-row">
        <input
          class="speaker-rename-input"
          bind:this={menuInput}
          bind:value={renameValue}
          maxlength="200"
          placeholder="Имя спикера"
          aria-label="Новое имя спикера"
          oninput={() => (selectedPackId = undefined)}
        />
        <button
          type="button"
          class="btn-primary btn-sm"
          disabled={saving || !renameValue.trim() || (!rememberVoice && renameValue.trim() === menuSpeaker)}
          onclick={() => void renameSpeaker()}
        >
          {rememberVoice ? 'Запомнить' : 'Готово'}
        </button>
      </div>
      {#if menuSpeakerInfo}
        <label class="speaker-remember-row">
          <input type="checkbox" bind:checked={rememberVoice} />
          <span>Запомнить голос в базе</span>
        </label>
      {/if}
      {#if filteredMenuPeople.length > 0}
        <div class="speaker-menu-list" role="listbox" aria-label="Участники из базы">
          {#each filteredMenuPeople as p (`${p.name}\0${p.pack_id ?? ''}`)}
            <button
              type="button"
              class="speaker-select-item"
              onclick={() => {
                renameValue = p.name
                selectedPackId = p.pack_id
                void renameSpeaker()
              }}
            >
              <span class="speaker-select-item-left">
                <span class="speaker-select-item-dot" style={`background: ${speakerColor(p.name)}`}></span>
                <span class="speaker-select-item-name">{p.name}</span>
              </span>
              {#if p.role}
                <span class="speaker-select-item-sub">{p.role}</span>
              {/if}
            </button>
          {/each}
        </div>
      {/if}
    </div>
  {/if}
  {#if wordMenu}
    <button type="button" class="speaker-popover-backdrop" aria-label="Закрыть словарь" onclick={() => (wordMenu = null)}></button>
    <div
      class="speaker-popover"
      role="dialog"
      aria-label="Добавить термин в словарь"
      tabindex="-1"
      bind:this={wordMenuEl}
      style={`left: ${wordMenu.x}px; top: ${wordMenu.y}px`}
      onkeydown={onWordMenuKey}
    >
      <label class="speaker-rename-label">
        Услышано
        <input class="speaker-rename-input" bind:this={menuWordInput} bind:value={heardValue} maxlength="64" />
      </label>
      <label class="speaker-rename-label">
        Правильно (пусто — просто бонус этому слову)
        <input
          class="speaker-rename-input"
          bind:value={correctValue}
          maxlength="64"
          placeholder="Например, фикс багов"
          aria-label="Правильное написание"
        />
      </label>
      <div class="help-text">Связка «услышано → правильно» исправляет текст точно. Без второго поля — только бонус.</div>
      <button type="button" class="btn-secondary btn-sm" onclick={() => void saveWord()}>
        В словарь
      </button>
    </div>
  {/if}
</div>

<style>
  /* Классы живут в {@html}-строках: :global, иначе svelte-check сочтёт их мёртвыми. */
  :global(.w.low) {
    cursor: pointer;
    border-radius: 3px;
    padding: 0 1px;
    border-bottom: 1px dotted #b08d2e;
  }
  :global(.w.low:hover) {
    background: var(--bg-soft-warm);
  }
  .doc-header-right {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }
  .doc-dict-btn {
    padding: 4px 10px;
    font-size: 11.5px;
  }
  .speakers-strip {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
    flex-shrink: 0;
  }
  .speakers-strip-chip {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 3px 9px;
    border-radius: var(--radius-pill);
    border: 1px solid var(--border-card);
    background: var(--bg-card);
    color: var(--text-primary);
    font: inherit;
    font-size: 11.5px;
    font-weight: 600;
    cursor: pointer;
    transition: border-color 140ms ease, background 140ms ease;
  }
  .speakers-strip-chip:hover {
    background: var(--bg-inset);
    border-color: #cbd5e1;
  }
  .speakers-strip-chip.is-unmatched {
    border-color: rgba(138, 90, 0, 0.35);
    background: var(--accent-amber-bg);
  }
  .speakers-strip-dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    flex-shrink: 0;
  }
  .speakers-strip-pct {
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--text-faint);
    font-weight: 500;
  }
  .speaker-remember-row {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 12px;
    color: var(--text-muted);
    cursor: pointer;
    user-select: none;
  }
  .speaker-menu-list {
    display: flex;
    flex-direction: column;
    gap: 2px;
    max-height: 180px;
    overflow-y: auto;
    padding-top: 4px;
    border-top: 1px solid var(--border-soft);
  }
  .utt-actions {
    position: absolute;
    top: 5px;
    right: 8px;
    display: inline-flex;
    align-items: center;
    gap: 4px;
    opacity: 0;
    pointer-events: none;
    transition: opacity 140ms ease;
    z-index: 2;
  }
  .utterance:hover .utt-actions,
  .utt-actions:focus-within {
    opacity: 1;
    pointer-events: auto;
  }
  .utt-detach-btn {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    padding: 3px 8px;
    font-size: 11px;
    font-weight: 600;
    border: 1px solid var(--border-soft);
    border-radius: var(--radius-pill);
    background: var(--bg-bar);
    color: var(--text-muted);
    cursor: pointer;
    line-height: 1.3;
    white-space: nowrap;
    box-shadow: 0 1px 3px rgba(15, 30, 51, 0.05);
    backdrop-filter: blur(4px);
    transition: all 140ms ease;
  }
  .utt-detach-btn svg {
    color: var(--text-faint);
    transition: color 140ms ease;
  }
  .utt-detach-btn:hover {
    background: var(--bg-elevated);
    color: var(--accent-blue);
    border-color: rgba(36, 86, 198, 0.3);
    box-shadow: 0 2px 8px rgba(36, 86, 198, 0.12);
  }
  .utt-detach-btn:hover svg {
    color: var(--accent-blue);
  }
  .utt-edit-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 22px;
    height: 22px;
    padding: 0;
    border: 0;
    border-radius: 4px;
    background: transparent;
    color: #999;
    cursor: pointer;
    transition: color 140ms ease, background 140ms ease;
  }
  .utt-edit-btn:hover {
    background: var(--bg-neutral-hover);
    color: #444;
    outline: none;
  }
  @media (hover: none) {
    .utt-actions {
      opacity: 0.65;
      pointer-events: auto;
    }
  }
  .evidence-bar {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 5px 6px 5px 12px;
    min-height: 36px;
    background: var(--evidence-bg);
    border: 1px solid var(--accent-blue-border);
    border-radius: 9px;
    flex-shrink: 0;
    flex-wrap: nowrap;
  }
  .evidence-bar-text {
    flex: 1 1 0%;
    min-width: 0;
    font-size: 12.5px;
    font-weight: 500;
    line-height: 1.35;
    color: var(--text-primary);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .evidence-bar-actions {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }
  .evidence-bar :global(svg) {
    display: block;
    flex-shrink: 0;
  }
  .evidence-back-btn,
  .evidence-play-btn,
  .evidence-clear-btn {
    height: 26px;
    box-sizing: border-box;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    border-radius: 6px;
    font: inherit;
    font-size: 12px;
    font-weight: 600;
    line-height: 1;
    cursor: pointer;
    white-space: nowrap;
  }
  .evidence-back-btn {
    gap: 4px;
    padding: 0 9px;
    border: 1px solid var(--accent-blue-border);
    background: var(--bg-elevated);
    color: var(--accent-blue);
    flex-shrink: 0;
  }
  .evidence-stepper {
    display: inline-flex;
    align-items: center;
    height: 26px;
    box-sizing: border-box;
    background: var(--bg-elevated);
    border: 1px solid var(--accent-blue-border);
    border-radius: 6px;
    overflow: hidden;
  }
  .evidence-step-btn {
    width: 24px;
    height: 100%;
    padding: 0;
    border: 0;
    background: transparent;
    color: var(--accent-blue);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
  }
  .evidence-step-btn:hover {
    background: var(--evidence-active-bg);
  }
  .evidence-step-pos {
    height: 100%;
    padding: 0 7px;
    display: inline-flex;
    align-items: center;
    font-size: 11.5px;
    font-weight: 600;
    line-height: 1;
    font-variant-numeric: tabular-nums;
    color: var(--text-muted);
    border-left: 1px solid #e4ecfc;
    border-right: 1px solid #e4ecfc;
    white-space: nowrap;
    user-select: none;
  }
  .evidence-play-btn {
    gap: 6px;
    padding: 0 10px;
    border: 1px solid #cfdefc;
    background: var(--accent-blue-soft);
    color: var(--accent-blue);
  }
  .evidence-play-btn.is-playing {
    background: var(--accent-blue);
    border-color: var(--accent-blue);
    color: #ffffff;
  }
  .evidence-clear-btn {
    width: 26px;
    padding: 0;
    border: 1px solid var(--accent-blue-border);
    background: var(--bg-elevated);
    color: var(--text-muted);
  }
  .evidence-clear-btn:hover {
    color: var(--text-primary);
    border-color: #b5caf8;
  }
  .evidence-back-btn:hover,
  .evidence-play-btn:hover {
    border-color: var(--accent-blue);
  }
  .evidence-back-btn:focus-visible,
  .evidence-step-btn:focus-visible,
  .evidence-play-btn:focus-visible,
  .evidence-clear-btn:focus-visible {
    outline: 2px solid var(--accent-blue);
    outline-offset: 1px;
  }
  @media (max-width: 560px) {
    .evidence-bar {
      flex-wrap: wrap;
      padding: 7px 8px;
      gap: 6px;
    }
    .evidence-bar-text {
      flex: 1 1 100%;
    }
    .evidence-bar-actions {
      margin-left: auto;
    }
  }
</style>
