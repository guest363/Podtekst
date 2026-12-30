<script lang="ts">
import { onMount, tick } from 'svelte'
import type { OkResponse, RecordingItem } from '../lib/api'
import {
  baseName,
  displayRecTitle,
  fmtClock,
  formatRecDate,
  parseRecDate,
  pluralRecords,
  pluralSpeakers,
  readJsonSafe,
} from '../lib/api'
import { consumeEscape, pushEscapeLayer } from '../lib/escape-stack.ts'
import { focusDialog } from '../lib/focus-dialog.ts'
import { errText } from '../lib/guards.ts'
import { askKb, kbState, searchKb } from '../lib/kb.svelte.ts'
import {
  clearQueue,
  getPosition,
  isActive,
  isQueued,
  queueState,
  removeFromQueue,
} from '../lib/queue.svelte.ts'
import {
  deleteRecording,
  handleFilesUpload,
  loadRecordings,
  recordings,
} from '../lib/recordings.svelte.ts'
import { settings } from '../lib/settings.svelte.ts'
import { sameRecording } from '../lib/summary.svelte.ts'
import { toast } from '../lib/toast.svelte.ts'
import { coreModelsProgress, engine, startTranscription } from '../lib/transcript.svelte.ts'
import { on, openTranscript, selectTab } from '../lib/ui.svelte.ts'
import DatePickerPopover from './date-picker-popover.svelte'
import SlimPlayer from './slim-player.svelte'

let uploadInput: HTMLInputElement | null = $state(null)
let uploadBtn: HTMLButtonElement | null = $state(null)
let dropCard: HTMLElement | null = $state(null)
let search = $state('')
let renaming = $state('')
let renameValue = $state('')
let savingName = $state(false)
let renameInput = $state<HTMLInputElement | null>(null)
let deleteTarget = $state<RecordingItem | null>(null)
let deleting = $state(false)

let activeRec = $state<RecordingItem | null>(null)
let isPlaying = $state(false)
let playerRef = $state<{ togglePlay: () => void } | null>(null)

const toggleRecPlay = (rec: RecordingItem): void => {
  if (activeRec?.path === rec.path) {
    playerRef?.togglePlay()
  } else {
    activeRec = rec
    isPlaying = true
  }
}

const startOfToday = (): Date => {
  const now = new Date()
  return new Date(now.getFullYear(), now.getMonth(), now.getDate())
}

// Приложение живёт сутками: «сегодня» пересчитываем, иначе группа «Сегодня»
// после полуночи показывает вчерашний день.
let today = $state(startOfToday())
let mainRangeStart = $state<Date | null>(null)
let mainRangeEnd = $state<Date | null>(null)
let mainRangeLabel = $state('')
let mainPickerOpen = $state(false)
let unparsedOnly = $state(false)
let enqueuingAll = $state(false)
let queueExpanded = $state(false)

const PAGE_SIZE = 25
let visibleLimit = $state(PAGE_SIZE)
let sentinelEl = $state<HTMLDivElement | null>(null)

const items = $derived(recordings.items)
const coreMissing = $derived.by(() => {
  const p = coreModelsProgress()
  return p.totalCount > 0 && !p.installed
})
const unparsedItems = $derived(
  items.filter(
    (r) => !r.has_transcript && r.path !== engine.file && !isQueued(r.path) && !isActive(r.path),
  ),
)

$effect(() => {
  if (unparsedItems.length === 0 && unparsedOnly) {
    unparsedOnly = false
  }
})

const enqueueAllUnparsed = async (): Promise<void> => {
  if (enqueuingAll || unparsedItems.length === 0) return
  enqueuingAll = true
  try {
    for (const r of unparsedItems) {
      await startTranscription(r.path)
    }
  } finally {
    enqueuingAll = false
  }
}

const askInKb = (): void => {
  const q = search.trim()
  if (!q) return
  kbState.query = q
  selectTab('kb')
  const aiReady =
    settings.summaryFeature !== false &&
    settings.models.some((m) => m.kind === 'summary' && m.is_installed)
  if (aiReady) void askKb(q)
  else void searchKb(q)
}

const filterByRange = (
  list: RecordingItem[],
  start: Date | null,
  end: Date | null,
): RecordingItem[] => {
  if (!start && !end) return list
  return list.filter((r) => {
    const d = parseRecDate(r.date, r.name)
    if (!d) return false
    const t = d.getTime()
    if (start && t < start.getTime()) return false
    if (end && t > end.getTime()) return false
    return true
  })
}

type SearchMatch = {
  path: string
  source: 'transcript' | 'summary'
  time_sec: number | null
  speaker: string
  snippet: string
  count: number
}

let contentMatches = $state<Map<string, SearchMatch>>(new Map())

const splitHighlight = (text: string, query: string): { text: string; hit: boolean }[] => {
  const q = query.trim().toLowerCase()
  if (!q) return [{ text, hit: false }]
  const lower = text.toLowerCase()
  const idx = lower.indexOf(q)
  if (idx === -1) return [{ text, hit: false }]
  return [
    ...(idx > 0 ? [{ text: text.slice(0, idx), hit: false }] : []),
    { text: text.slice(idx, idx + q.length), hit: true },
    ...(idx + q.length < text.length ? [{ text: text.slice(idx + q.length), hit: false }] : []),
  ]
}

let contentQuery = ''
$effect(() => {
  const q = search.trim()
  void items
  // Старые совпадения не должны подсвечиваться под новый запрос до ответа сервера.
  if (q !== contentQuery) {
    contentQuery = q
    contentMatches = new Map()
  }
  if (!q) return
  const controller = new AbortController()
  const timer = setTimeout(async () => {
    try {
      const r = await fetch(`/api/recordings/search?q=${encodeURIComponent(q)}`, {
        signal: controller.signal,
      })
      const d = await readJsonSafe<{ matches?: SearchMatch[] }>(r)
      if (!controller.signal.aborted) {
        contentMatches = new Map((d.matches || []).map((m) => [m.path, m]))
      }
    } catch {
      // При отмене или сетевом сбое продолжает работать локальный фильтр по названию.
    }
  }, 200)
  return () => {
    clearTimeout(timer)
    controller.abort()
  }
})

const mainFiltered = $derived.by(() => {
  const q = search.trim().toLowerCase()
  const base = unparsedOnly ? items.filter((r) => !r.has_transcript) : items
  const list =
    q === ''
      ? base
      : base.filter(
          (r) =>
            r.name.toLowerCase().includes(q) ||
            displayRecTitle(r.name).toLowerCase().includes(q) ||
            (r.date ?? '').toLowerCase().includes(q) ||
            contentMatches.has(r.path),
        )

  if (mainRangeStart) {
    return filterByRange(list, mainRangeStart, mainRangeEnd ?? mainRangeStart)
  }
  return list
})

const visibleItems = $derived(mainFiltered.slice(0, visibleLimit))

$effect(() => {
  // Сбрасываем порцию при смене поиска или диапазона дат.
  void search
  void mainRangeStart
  void mainRangeEnd
  void unparsedOnly
  visibleLimit = PAGE_SIZE
})

$effect(() => {
  if (!sentinelEl || visibleLimit >= mainFiltered.length) return
  const obs = new IntersectionObserver(
    (entries) => {
      if (entries[0]?.isIntersecting) {
        visibleLimit += PAGE_SIZE
      }
    },
    { rootMargin: '120px' },
  )
  obs.observe(sentinelEl)
  return () => obs.disconnect()
})

const mainGroups = $derived.by(() => {
  const map = new Map<string, { label: string; isToday: boolean; recs: RecordingItem[] }>()
  const monthsGen = [
    'января',
    'февраля',
    'марта',
    'апреля',
    'мая',
    'июня',
    'июля',
    'августа',
    'сентября',
    'октября',
    'ноября',
    'декабря',
  ]
  const monthsNom = [
    'Январь',
    'Февраль',
    'Март',
    'Апрель',
    'Май',
    'Июнь',
    'Июль',
    'Август',
    'Сентябрь',
    'Октябрь',
    'Ноябрь',
    'Декабрь',
  ]
  for (const rec of visibleItems) {
    const d = parseRecDate(rec.date, rec.name)
    let key = 'archive'
    let label = 'Архив'
    let isGroupToday = false

    if (d) {
      const yesterday = new Date(today)
      yesterday.setDate(yesterday.getDate() - 1)
      const y = d.getFullYear()
      const ySuffix = y !== today.getFullYear() ? ` ${y}` : ''

      if (d.getTime() === today.getTime()) {
        key = 'today'
        label = `Сегодня · ${d.getDate()} ${monthsGen[d.getMonth()]}`
        isGroupToday = true
      } else if (d.getTime() === yesterday.getTime()) {
        key = 'yesterday'
        label = `Вчера · ${d.getDate()} ${monthsGen[d.getMonth()]}`
      } else {
        const diffDays = Math.round((today.getTime() - d.getTime()) / 86400000)
        if (diffDays > 0 && diffDays <= 7) {
          key = `day-${d.getFullYear()}-${d.getMonth()}-${d.getDate()}`
          label = `${d.getDate()} ${monthsGen[d.getMonth()]}${ySuffix}`
        } else {
          key = `month-${d.getFullYear()}-${d.getMonth()}`
          label = `${monthsNom[d.getMonth()]}${ySuffix}`
        }
      }
    }

    let entry = map.get(key)
    if (!entry) {
      entry = { label, isToday: isGroupToday, recs: [] }
      map.set(key, entry)
    }
    entry.recs.push(rec)
  }
  return Array.from(map.values())
})

const onMainRangeSelect = (start: Date, end: Date, label: string): void => {
  mainRangeStart = start
  mainRangeEnd = end
  mainRangeLabel = label
  mainPickerOpen = false
}

const clearMainRange = (): void => {
  mainRangeStart = null
  mainRangeEnd = null
  mainRangeLabel = ''
  mainPickerOpen = false
}

const hasRecsOnDate = (d: Date): boolean => {
  const t = d.getTime()
  return items.some((r) => {
    const rd = parseRecDate(r.date, r.name)
    return rd && rd.getTime() === t
  })
}

onMount(() => {
  const onFocus = () => void loadRecordings()
  const refreshToday = (): void => {
    const fresh = startOfToday()
    if (fresh.getTime() !== today.getTime()) today = fresh
  }
  window.addEventListener('focus', onFocus)
  document.addEventListener('visibilitychange', refreshToday)
  const dayTimer = setInterval(refreshToday, 60_000)
  return () => {
    window.removeEventListener('focus', onFocus)
    document.removeEventListener('visibilitychange', refreshToday)
    clearInterval(dayTimer)
  }
})

const onWindowKey = (e: KeyboardEvent): void => {
  if (e.key !== 'Escape') return
  consumeEscape(e)
}

$effect(() => {
  if (!deleteTarget) return
  return pushEscapeLayer(() => {
    if (!deleting) deleteTarget = null
  })
})

$effect(() => {
  if (!mainPickerOpen) return
  return pushEscapeLayer(() => {
    mainPickerOpen = false
  })
})

const confirmDelete = async (): Promise<void> => {
  if (!deleteTarget || deleting) return
  deleting = true
  if (activeRec?.path === deleteTarget.path) {
    activeRec = null
    isPlaying = false
  }
  const ok = await deleteRecording(deleteTarget)
  deleting = false
  if (ok) deleteTarget = null
}

const onDrop = (e: DragEvent): void => {
  e.preventDefault()
  dropCard?.classList.remove('dragover')
  const files = e.dataTransfer?.files
  if (files && files.length > 0 && uploadBtn) void handleFilesUpload(files, uploadBtn)
}

const startRename = (rec: RecordingItem): void => {
  renaming = rec.path
  renameValue = rec.name.replace(/\.[^.]+$/, '')
  // Поле появляется после перерисовки: иначе фокус остаётся на кнопке.
  void tick().then(() => {
    renameInput?.focus()
    renameInput?.select()
  })
}

const cancelRename = (): void => {
  renaming = ''
  renameValue = ''
}

const saveRename = async (rec: RecordingItem): Promise<void> => {
  const name = renameValue.trim()
  if (!name) {
    toast('Имя не может быть пустым', 'error')
    return
  }
  savingName = true
  try {
    const r = await fetch('/api/recordings/rename', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ path: rec.path, name }),
    })
    const d = await readJsonSafe<OkResponse & { path?: string; name?: string }>(r)
    if (d.ok) {
      toast('Запись переименована')
      cancelRename()
      await loadRecordings()
      // Нижняя панель держит копию записи: иначе имя и /audio/<старое имя>.
      if (activeRec?.path === rec.path) {
        activeRec = d.path ? (recordings.items.find((item) => item.path === d.path) ?? null) : null
        if (!activeRec) isPlaying = false
      }
    } else {
      toast(d.error || 'Не удалось переименовать запись', 'error')
    }
  } catch (e) {
    toast(`Не удалось переименовать запись: ${errText(e)}`, 'error')
  } finally {
    savingName = false
  }
}
</script>

{#snippet recRow(rec: RecordingItem)}
    {const dt = $derived(formatRecDate(rec.date, rec.name))}
    {const isBusy = $derived(isQueued(rec.path) ||
        (engine.running && engine.file === rec.path) ||
        isActive(rec.path) ||
        (engine.summaryRunning && sameRecording(engine.summaryFile, rec.path)))}
    {const isRecPlaying = $derived(activeRec?.path === rec.path && isPlaying)}
    {const hit = $derived(search.trim() ? contentMatches.get(rec.path) : undefined)}
    <div class="rec-item rec-card">
        {#if renaming !== rec.path}
            <button
                type="button"
                class="rec-row-hit"
                aria-label={`Открыть текст и спикеры: ${displayRecTitle(rec.name)}`}
                onclick={() => openTranscript(rec.path, rec.is_video)}
            ></button>
        {/if}
        <div class="rec-date-col">
            {#if dt.time}
                <span class="rec-date-time">{dt.time}</span>
            {/if}
        </div>

        <div class="rec-info">
            {#if renaming === rec.path}
                <div class="rename-row">
                    <input
                        class="input-field rename-input"
                        aria-label="Новое имя записи"
                        autocomplete="off"
                        bind:this={renameInput}
                        bind:value={renameValue}
                        onkeydown={(e) => {
                            if (e.key === "Enter") void saveRename(rec);
                            if (e.key === "Escape") cancelRename();
                        }}
                    />
                    <button
                        class="btn-primary btn-sm"
                        disabled={savingName}
                        onclick={() => void saveRename(rec)}
                    >
                        Сохранить
                    </button>
                    <button class="btn-secondary btn-sm" onclick={cancelRename}
                        >Отмена</button
                    >
                </div>
            {:else}
                <span class="rec-name-row">
                    <span class="rec-name" title={rec.name}
                        >{displayRecTitle(rec.name)}</span
                    >
                    {#if rec.is_video}
                        <span class="rec-tag-video">видео</span>
                    {/if}
                    <button
                        type="button"
                        class="rec-rename"
                        title="Переименовать запись"
                        aria-label={`Переименовать запись ${rec.name}`}
                        onclick={() => startRename(rec)}
                    >
                        <svg
                            width="12"
                            height="12"
                            viewBox="0 0 24 24"
                            fill="none"
                            stroke="currentColor"
                            stroke-width="2"
                            aria-hidden="true"
                        >
                            <path d="M4 20h4L19 9a2.8 2.8 0 0 0-4-4L4 16v4z" />
                        </svg>
                    </button>
                </span>
            {/if}
            <span class="rec-meta">
                {#if rec.duration_sec}{fmtClock(rec.duration_sec)} •
                {/if}
                {#if engine.summaryRunning && sameRecording(engine.summaryFile, rec.path)}
                    <span class="rec-state-running">Итоги {engine.summaryPct}%</span>
                {:else if (engine.running && engine.file === rec.path) || isActive(rec.path)}
                    <span class="rec-state-running"
                        >Расшифровка {engine.pct}%</span
                    >
                {:else if rec.has_transcript}
                    <span class="rec-state-ok">
                        {#if rec.speakers_count}{rec.speakers_count}
                            {pluralSpeakers(rec.speakers_count)}{:else}Текст
                            готов{/if}
                    </span>
                {:else if isQueued(rec.path)}
                    <span class="rec-state-queued"
                        >В очереди (#{getPosition(rec.path)})</span
                    >
                {:else if coreMissing}
                    <span class="rec-state-queued">Ждёт моделей</span>
                {:else}
                    {rec.is_video ? "Видео" : "Аудио"}
                {/if}
                • {rec.size_mb} МБ
            </span>
            {#if hit}
                <div class="rec-snippet">
                    {#if hit.time_sec !== null}
                        <button
                            type="button"
                            class="rec-snippet-time"
                            title="Открыть расшифровку на этом моменте"
                            onclick={() =>
                                openTranscript(
                                    rec.path,
                                    rec.is_video,
                                    hit.time_sec ?? undefined,
                                )}
                        >
                            {fmtClock(hit.time_sec)}
                        </button>
                    {:else}
                        <span class="rec-snippet-badge">Итог</span>
                    {/if}
                    {#if hit.speaker}
                        <span class="rec-snippet-speaker">{hit.speaker}:</span>
                    {/if}
                    <span class="rec-snippet-text">
                        {#each splitHighlight(hit.snippet, search) as part}
                            {#if part.hit}<mark class="rec-snippet-mark"
                                    >{part.text}</mark
                                >{:else}{part.text}{/if}
                        {/each}
                    </span>
                    {#if hit.count > 1}
                        <span class="rec-snippet-more">+{hit.count - 1}</span>
                    {/if}
                </div>
            {/if}
        </div>

        {#if isBusy}
            <div class="rec-actions rec-actions-busy">
                {#if isQueued(rec.path)}
                    <button
                        class="btn-secondary btn-sm"
                        onclick={() => void removeFromQueue(rec.path)}
                    >
                        ✕ Снять
                    </button>
                {:else}
                    <button
                        class="btn-secondary btn-sm"
                        onclick={() => openTranscript(rec.path, rec.is_video)}
                    >
                        {engine.summaryRunning && sameRecording(engine.summaryFile, rec.path)
                            ? `Итоги ${engine.summaryPct}%`
                            : "Смотреть ход"}
                    </button>
                {/if}
                <button
                    class="rec-delete-icon rec-delete-hover"
                    title={rec.owned ? "Удалить запись" : "Убрать из приложения"}
                    aria-label={rec.owned
                        ? `Удалить запись ${rec.name}`
                        : `Убрать запись ${rec.name} из приложения`}
                    onclick={() => (deleteTarget = rec)}
                >
                    <svg
                        width="14"
                        height="14"
                        viewBox="0 0 24 24"
                        fill="none"
                        stroke="currentColor"
                        stroke-width="2"
                        stroke-linecap="round"
                        stroke-linejoin="round"
                        aria-hidden="true"
                    >
                        <path
                            d="M4 7h16M9 7V4h6v3M7 7l1 13h8l1-13M10 11v6M14 11v6"
                        />
                    </svg>
                </button>
            </div>
        {:else if renaming !== rec.path}
            <div class="rec-row-anchor" aria-hidden="true">
                {#if isRecPlaying}
                    <span class="rec-playing-pill">Играет</span>
                {/if}
                <svg
                    width="14"
                    height="14"
                    viewBox="0 0 24 24"
                    fill="none"
                    stroke="currentColor"
                    stroke-width="1.8"
                    stroke-linecap="round"
                    stroke-linejoin="round"
                >
                    <polyline points="9 18 15 12 9 6" />
                </svg>
            </div>
            <div class="rec-actions rec-actions-overlay">
                <button
                    class="slim-play"
                    onclick={() => toggleRecPlay(rec)}
                    aria-label={isRecPlaying
                        ? `Остановить ${rec.name}`
                        : `Слушать ${rec.name}`}
                    title={isRecPlaying ? "Пауза" : "Слушать"}
                >
                    {#if isRecPlaying}
                        <svg
                            width="11"
                            height="11"
                            viewBox="0 0 12 12"
                            aria-hidden="true"
                        >
                            <rect
                                x="2.4"
                                y="2"
                                width="2.8"
                                height="8"
                                rx="1"
                                fill="currentColor"
                            />
                            <rect
                                x="6.8"
                                y="2"
                                width="2.8"
                                height="8"
                                rx="1"
                                fill="currentColor"
                            />
                        </svg>
                    {:else}
                        <svg
                            class="play-glyph"
                            width="12"
                            height="12"
                            viewBox="0 0 12 12"
                            aria-hidden="true"
                        >
                            <path d="M3.6 2.1v7.8L10.2 6z" fill="currentColor" />
                        </svg>
                    {/if}
                </button>
                <button
                    class="rec-delete-icon"
                    title={rec.owned ? "Удалить запись" : "Убрать из приложения"}
                    aria-label={rec.owned
                        ? `Удалить запись ${rec.name}`
                        : `Убрать запись ${rec.name} из приложения`}
                    onclick={() => (deleteTarget = rec)}
                >
                    <svg
                        width="14"
                        height="14"
                        viewBox="0 0 24 24"
                        fill="none"
                        stroke="currentColor"
                        stroke-width="2"
                        stroke-linecap="round"
                        stroke-linejoin="round"
                        aria-hidden="true"
                    >
                        <path
                            d="M4 7h16M9 7V4h6v3M7 7l1 13h8l1-13M10 11v6M14 11v6"
                        />
                    </svg>
                </button>
            </div>
        {/if}
    </div>
{/snippet}

<svelte:window onkeydown={onWindowKey} />

<section
    class="card"
    id="recordingsCard"
    aria-label="Записи"
    bind:this={dropCard}
    ondragover={(e) => {
        e.preventDefault();
        dropCard?.classList.add("dragover");
    }}
    ondragenter={(e) => {
        e.preventDefault();
        dropCard?.classList.add("dragover");
    }}
    ondragleave={(e) => {
        e.preventDefault();
        dropCard?.classList.remove("dragover");
    }}
    ondrop={onDrop}
>
    <div class="card-header rec-card-header">
        <div class="rec-header-left">
            <span class="card-title">Записи и видео</span>
            <div class="rec-cal-wrap">
                <button
                    type="button"
                    class="rec-cal-btn {mainRangeStart ? 'active' : ''}"
                    onclick={() => (mainPickerOpen = !mainPickerOpen)}
                    title="Выбрать период в календаре"
                    aria-label="Выбрать период в календаре"
                >
                    <svg
                        width="14"
                        height="14"
                        viewBox="0 0 24 24"
                        fill="none"
                        stroke="currentColor"
                        stroke-width="2"
                        stroke-linecap="round"
                        stroke-linejoin="round"
                        aria-hidden="true"
                    >
                        <rect
                            x="3"
                            y="4"
                            width="18"
                            height="18"
                            rx="2"
                            ry="2"
                        />
                        <line x1="16" y1="2" x2="16" y2="6" />
                        <line x1="8" y1="2" x2="8" y2="6" />
                        <line x1="3" y1="10" x2="21" y2="10" />
                    </svg>
                    <span>{mainRangeLabel || "Все даты"}</span>
                </button>
                {#if mainRangeStart}
                    <button
                        type="button"
                        class="rec-seg-clear-btn"
                        title="Сбросить диапазон"
                        aria-label="Сбросить диапазон"
                        onclick={clearMainRange}
                    >
                        <svg
                            width="10"
                            height="10"
                            viewBox="0 0 24 24"
                            fill="none"
                            stroke="currentColor"
                            stroke-width="2.5"
                            stroke-linecap="round"
                            stroke-linejoin="round"
                            aria-hidden="true"
                        >
                            <line x1="18" y1="6" x2="6" y2="18" />
                            <line x1="6" y1="6" x2="18" y2="18" />
                        </svg>
                    </button>
                {/if}
                {#if mainPickerOpen}
                    <DatePickerPopover
                        start={mainRangeStart}
                        end={mainRangeEnd}
                        onSelect={onMainRangeSelect}
                        onClear={clearMainRange}
                        onClose={() => (mainPickerOpen = false)}
                        hasRecordings={hasRecsOnDate}
                    />
                {/if}
            </div>
            {#if unparsedItems.length > 0}
                <button
                    type="button"
                    class="rec-cal-btn {unparsedOnly ? 'active' : ''}"
                    onclick={() => (unparsedOnly = !unparsedOnly)}
                >
                    Без текста ({unparsedItems.length})
                </button>
                {#if unparsedOnly}
                    <button
                        type="button"
                        class="btn-secondary btn-sm"
                        disabled={enqueuingAll}
                        onclick={() => void enqueueAllUnparsed()}
                    >
                        {enqueuingAll ? "Добавляю…" : "Расшифровать все"}
                    </button>
                {/if}
            {/if}
        </div>
        <div class="header-actions">
            {#if items.length >= 2}
                <input
                    type="search"
                    class="input-field card-search"
                    placeholder="Поиск записи…"
                    autocomplete="off"
                    aria-label="Поиск записи"
                    bind:value={search}
                />
            {/if}
            <input
                type="file"
                multiple
                bind:this={uploadInput}
                accept="audio/*,video/*,.mp4,.mkv,.mov,.avi,.webm,.m4v,.mp3,.wav,.m4a,.ogg,.flac"
                hidden
                onchange={() => {
                    const files = uploadInput?.files;
                    if (files && files.length > 0 && uploadBtn) {
                        void handleFilesUpload(files, uploadBtn);
                    }
                    if (uploadInput) uploadInput.value = "";
                }}
            />
            <button
                class="btn-secondary"
                bind:this={uploadBtn}
                onclick={() => uploadInput?.click()}
            >
                Выбрать файлы
            </button>
        </div>
    </div>
    {#if queueState.items.length > 0}
        <div class="queue-strip" role="region" aria-label="Очередь расшифровки">
            <div class="queue-strip-head">
                <span class="queue-strip-title">В очереди: {queueState.items.length}</span>
                <div class="queue-strip-actions">
                    <button
                        type="button"
                        class="btn-link"
                        onclick={() => (queueExpanded = !queueExpanded)}
                    >
                        {queueExpanded ? "Свернуть ▴" : "Показать ▾"}
                    </button>
                    <button
                        type="button"
                        class="btn-link"
                        onclick={() => void clearQueue()}
                    >
                        Очистить
                    </button>
                </div>
            </div>
            {#if queueExpanded}
                <div class="queue-strip-list">
                    {#each queueState.items as task (task.file)}
                        <div class="queue-strip-row">
                            <span class="queue-strip-pos">#{task.position}</span>
                            <span class="queue-strip-name" title={task.file}>
                                {task.name || baseName(task.file)}
                            </span>
                            <button
                                type="button"
                                class="rec-delete-icon"
                                title="Снять с очереди"
                                aria-label={`Снять ${task.name || task.file} с очереди`}
                                onclick={() => void removeFromQueue(task.file)}
                            >
                                ✕
                            </button>
                        </div>
                    {/each}
                </div>
            {/if}
        </div>
    {/if}
    <div class="recordings-list" id="recordingsList">
        {#if search.trim().length >= 2}
            <button type="button" class="kb-bridge-btn" onclick={askInKb}>
                <span>Искать по смыслу и спросить ИИ: «{search.trim()}»</span>
                <span aria-hidden="true">→</span>
            </button>
        {/if}
        {#if recordings.error}
            <div class="empty-note" role="status">
                Не удалось обновить список: {recordings.error}
                <span class="empty-sub">Показаны последние загруженные записи.</span>
            </div>
        {/if}
        {#if items.length === 0}
            <div class="empty-note">
                <span class="empty-icon" aria-hidden="true">
                    <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                        <path d="M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z" />
                        <path d="M19 10v2a7 7 0 0 1-14 0v-2" />
                        <line x1="12" y1="19" x2="12" y2="22" />
                    </svg>
                </span>
                <span class="empty-title">Записей пока нет</span>
                <span class="empty-sub">
                    Перетащите файл записи сюда или выберите его вручную
                    (MP3, WAV, MP4, MKV, MOV).
                </span>
                <button
                    type="button"
                    class="btn-primary btn-sm empty-cta"
                    onclick={() => uploadInput?.click()}
                >
                    Выбрать файлы
                </button>
            </div>
        {:else if mainFiltered.length === 0}
            <div class="empty-note">
                <span class="empty-icon" aria-hidden="true">
                    <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                        <circle cx="11" cy="11" r="7" />
                        <line x1="21" y1="21" x2="16.65" y2="16.65" />
                    </svg>
                </span>
                {#if search.trim() !== ""}
                    <span class="empty-title">Ничего не найдено</span>
                    <span class="empty-sub">Попробуйте другой запрос или спросите ИИ по базе знаний.</span>
                {:else if unparsedOnly}
                    <span class="empty-title">Записей без расшифровки нет</span>
                {:else}
                    <span class="empty-title">За выбранный период записей нет</span>
                    <button
                        type="button"
                        class="btn-secondary btn-sm empty-cta"
                        onclick={clearMainRange}
                    >
                        Показать все ({items.length})
                    </button>
                {/if}
            </div>
        {:else}
            {#each mainGroups as group}
                <div class="rec-group">
                    <div
                        class="rec-sticky-header {group.isToday
                            ? 'is-today'
                            : ''}"
                    >
                        <div class="rec-sticky-left">
                            {#if group.isToday}
                                <span class="rec-sticky-dot" aria-hidden="true"
                                ></span>
                            {/if}
                            <span class="rec-sticky-title">{group.label}</span>
                        </div>
                        <span class="rec-sticky-count"
                            >{group.recs.length}
                            {pluralRecords(group.recs.length)}</span
                        >
                    </div>
                    {#each group.recs as rec (rec.path)}
                        {@render recRow(rec)}
                    {/each}
                </div>
            {/each}
            {#if visibleLimit < mainFiltered.length}
                <div class="rec-lazy-sentinel" bind:this={sentinelEl}>
                    Показано {visibleItems.length} из {mainFiltered.length}…
                </div>
            {/if}
        {/if}
    </div>
</section>

{#if deleteTarget}
    <div
        class="modal-overlay open"
        {@attach focusDialog}
        role="dialog"
        tabindex="-1"
        aria-modal="true"
        aria-label={deleteTarget.owned
            ? "Удаление записи"
            : "Удаление из приложения"}
        onmousedown={(e) => {
            if (e.target === e.currentTarget && !deleting) deleteTarget = null;
        }}
    >
        <div class="modal-box delete-box">
            <div class="modal-top">
                <div class="modal-title">
                    {deleteTarget.owned
                        ? "Удалить запись?"
                        : "Убрать из приложения?"}
                </div>
                <button
                    class="icon-btn"
                    aria-label="Закрыть подтверждение"
                    disabled={deleting}
                    onclick={() => (deleteTarget = null)}
                >
                    ✕
                </button>
            </div>
            <div class="help-text">
                {#if deleteTarget.owned}
                    «{deleteTarget.name}» и её расшифровка будут удалены с
                    диска. Это действие нельзя отменить.
                {:else}
                    «{deleteTarget.name}» исчезнет из приложения. Сам файл и
                    расшифровка останутся на диске — приложение удаляет только
                    свою ссылку на него.
                {/if}
            </div>
            <div class="row-end">
                <button
                    class="btn-secondary"
                    disabled={deleting}
                    onclick={() => (deleteTarget = null)}
                >
                    Отмена
                </button>
                <button
                    class={deleteTarget.owned
                        ? "btn-primary btn-danger"
                        : "btn-primary"}
                    disabled={deleting}
                    onclick={() => void confirmDelete()}
                >
                    {deleting
                        ? "Удаляю…"
                        : deleteTarget.owned
                          ? "Удалить"
                          : "Убрать из приложения"}
                </button>
            </div>
        </div>
    </div>
{/if}

{#if activeRec}
    {const dt = $derived(formatRecDate(activeRec.date, activeRec.name))}
    <div
        class="bottom-player-bar"
        role="region"
        aria-label="Плеер текущей записи"
    >
        <div class="bottom-player-info">
            <span class="bottom-player-title" title={activeRec.name}
                >{displayRecTitle(activeRec.name)}</span
            >
            <span class="bottom-player-date">{dt.full}</span>
        </div>
        <SlimPlayer
            bind:this={playerRef}
            bind:playing={isPlaying}
            src={`/audio/${encodeURIComponent(activeRec.name)}`}
            isVideo={activeRec.is_video}
            fileName={activeRec.name}
            durationSec={activeRec.duration_sec || 0}
            autoplay={true}
        />
        <div class="bottom-player-actions">
            <button
                class="btn-secondary btn-sm"
                onclick={() =>
                    openTranscript(activeRec!.path, activeRec!.is_video)}
            >
                Текст и спикеры
            </button>
            <button
                class="bottom-player-close"
                title="Закрыть плеер"
                aria-label="Закрыть плеер"
                onclick={() => {
                    activeRec = null;
                    isPlaying = false;
                }}
            >
                ✕
            </button>
        </div>
    </div>
{/if}

<style>
    #recordingsCard {
        border-color: transparent;
    }
    @media (min-width: 641px) {
        #recordingsList {
            margin-inline-end: -8px;
            padding-inline-end: 12px;
        }
    }
    .rec-card .slim-play,
    .rec-actions .btn-secondary {
        border-color: transparent;
        box-shadow: none;
    }
    .rec-actions .btn-secondary {
        color: var(--accent-blue);
    }
    .rec-card button:focus-visible {
        outline: 2px solid var(--accent-blue);
        outline-offset: 2px;
    }
    .card-search {
        width: 140px;
        padding: 6px 10px;
        font-size: 12px;
    }
    .delete-box {
        max-width: 440px;
    }
    /* Красный зарезервирован за деструктивным подтверждением */
    .btn-danger {
        background: var(--accent-rec);
        border: 1px solid var(--accent-rec-hover);
    }
    .btn-danger:hover {
        background: var(--accent-rec-hover);
    }
    .rec-snippet {
        display: flex;
        align-items: center;
        gap: 6px;
        margin-top: 4px;
        font-size: 12px;
        color: var(--text-muted);
        min-width: 0;
        pointer-events: none;
    }
    .rec-snippet-time {
        position: relative;
        z-index: 2;
        pointer-events: auto;
        flex-shrink: 0;
        padding: 1px 6px;
        border: none;
        border-radius: 5px;
        background: var(--accent-blue-soft);
        color: var(--accent-blue);
        font-family: var(--font-mono);
        font-size: 11px;
        cursor: pointer;
    }
    .rec-snippet-time:hover {
        background: var(--evidence-active-bg);
    }
    .rec-snippet-badge {
        flex-shrink: 0;
        padding: 1px 6px;
        border-radius: 5px;
        background: var(--accent-ok-bg);
        color: var(--accent-ok);
        font-size: 11px;
    }
    .rec-snippet-speaker {
        flex-shrink: 0;
        font-weight: 500;
        color: var(--text-primary);
    }
    .rec-snippet-text {
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
        min-width: 0;
    }
    .rec-snippet-mark {
        background: var(--evidence-active-bg);
        color: var(--text-primary);
        border-radius: 3px;
        padding: 0 2px;
    }
    .rec-snippet-more {
        flex-shrink: 0;
        margin-left: auto;
        padding: 1px 6px;
        border-radius: var(--radius-pill);
        background: var(--bg-inset);
        border: 1px solid var(--border-card);
        color: var(--text-faint);
        font-size: 11px;
    }
    .queue-strip {
        display: flex;
        flex-direction: column;
        gap: 6px;
        padding: 8px 12px;
        background: var(--bg-inset);
        border: 1px solid var(--border-soft);
        border-radius: var(--radius-inner);
        font-size: 12px;
    }
    .queue-strip-head {
        display: flex;
        align-items: center;
        justify-content: space-between;
        gap: 10px;
        flex-wrap: wrap;
    }
    .queue-strip-title {
        font-weight: 600;
        color: var(--text-primary);
    }
    .queue-strip-actions {
        display: inline-flex;
        align-items: center;
        gap: 12px;
    }
    .queue-strip-list {
        display: flex;
        flex-direction: column;
        gap: 4px;
        padding-top: 4px;
        border-top: 1px solid var(--border-soft);
    }
    .queue-strip-row {
        display: flex;
        align-items: center;
        gap: 8px;
        min-width: 0;
    }
    .queue-strip-pos {
        font-family: var(--font-mono);
        font-size: 11px;
        color: var(--text-faint);
        flex-shrink: 0;
    }
    .queue-strip-name {
        flex: 1;
        min-width: 0;
        overflow: hidden;
        text-overflow: ellipsis;
        white-space: nowrap;
        color: var(--text-primary);
    }
    .kb-bridge-btn {
        display: flex;
        align-items: center;
        justify-content: space-between;
        gap: 8px;
        width: 100%;
        margin-bottom: 6px;
        padding: 8px 12px;
        border: 1px solid var(--border-card);
        border-radius: var(--radius-inner);
        background: var(--bg-inset);
        color: var(--accent-blue);
        font: inherit;
        font-size: 12.5px;
        font-weight: 600;
        text-align: left;
        cursor: pointer;
        transition: border-color 140ms ease, background 140ms ease;
    }
    .kb-bridge-btn:hover {
        background: var(--accent-blue-soft);
        border-color: var(--accent-blue);
    }
</style>
