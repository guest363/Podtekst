<script lang="ts">
import { onMount } from 'svelte'
import { fmtClockShort } from '../lib/api'
import {
  askKb,
  clearKbHistory,
  type KbHistoryEntry,
  type KbPeriod,
  kbState,
  loadKbStatus,
  searchKb,
  stopKb,
  stopStatusPoll,
  toggleKbEntry,
} from '../lib/kb.svelte.ts'
import { renderMarkdown } from '../lib/markdown'
import { peopleState } from '../lib/people.svelte.ts'
import { settings } from '../lib/settings.svelte.ts'
import { copyText } from '../lib/toast.svelte.ts'
import { openTranscript } from '../lib/ui.svelte.ts'

const PERIODS: readonly { id: KbPeriod; label: string }[] = [
  { id: 'all', label: 'За всё время' },
  { id: 'week', label: 'За неделю' },
  { id: 'month', label: 'За месяц' },
  { id: 'quarter', label: 'За квартал' },
]

let copiedId = $state<number | null>(null)
let copiedTimer: ReturnType<typeof setTimeout> | null = null
let speakerMenuOpen = $state(false)
let periodMenuOpen = $state(false)
let wantAi = $state(true)

const pickSpeaker = (name: string): void => {
  kbState.speaker = name
  speakerMenuOpen = false
}

const pickPeriod = (p: KbPeriod): void => {
  kbState.period = p
  periodMenuOpen = false
}

const periodLabel = $derived(PERIODS.find((p) => p.id === kbState.period)?.label ?? 'За всё время')

const onWindowKeydown = (e: KeyboardEvent): void => {
  if (e.key === 'Escape') {
    speakerMenuOpen = false
    periodMenuOpen = false
  }
}

onMount(() => {
  void loadKbStatus()
  return () => {
    stopStatusPoll()
    if (copiedTimer !== null) {
      clearTimeout(copiedTimer)
      copiedTimer = null
    }
  }
})

const speakerOptions = $derived.by(() => {
  const names = new Set<string>()
  for (const p of peopleState.list) {
    const clean = p.name?.trim()
    if (clean) names.add(clean)
  }
  for (const entry of kbState.entries) {
    for (const chunk of entry.results) {
      for (const s of chunk.speakers) {
        const clean = s.trim()
        if (clean) names.add(clean)
      }
    }
  }
  return Array.from(names).sort((a, b) => a.localeCompare(b, 'ru'))
})

const busy = $derived(kbState.asking || kbState.searching)
const aiReady = $derived(
  settings.summaryFeature !== false &&
    settings.models.some((m) => m.kind === 'summary' && m.is_installed),
)
const useAi = $derived(aiReady && wantAi)
const indexingNow = $derived(kbState.reindexing || Boolean(kbState.status?.indexing))
const indexDone = $derived(kbState.status?.index_done ?? 0)
const indexTotal = $derived(kbState.status?.index_total ?? 0)
const indexPct = $derived(
  indexTotal > 0 ? Math.min(100, Math.round((indexDone / indexTotal) * 100)) : null,
)

const displayAnswer = (raw: string): string =>
  raw
    .replace(
      /^(?:Опорные реплики|Опорные фрагменты|Источники|Фрагменты|References|Sources):.*$/gim,
      '',
    )
    .replace(/^[^\n]{0,80}:\s*[.,;]+[\s.,;]*$/gm, '')
    .replace(/(?:\s*[,;])?\s*[[(]#\d+(?:[\s,;–—-]*#?\d+)*[\])](?:\s*[,;])*/g, '')
    .replace(/[,;]+(?=\s*[.!?;:]|\s*$)/gm, '')
    .replace(/\s+([.,;:!?])/g, '$1')
    .trim()

const highlightParts = (text: string, query: string): { text: string; hit: boolean }[] => {
  const tokens = query
    .trim()
    .split(/[^\p{L}\p{N}]+/u)
    .filter((t) => t.length >= 2)
    .map((t) => t.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'))
    .slice(0, 8)
  if (tokens.length === 0) return [{ text, hit: false }]
  const re = new RegExp(`(${tokens.join('|')})`, 'gi')
  return text
    .split(re)
    .map((part, i) => ({ text: part, hit: i % 2 === 1 }))
    .filter((p) => p.text.length > 0)
}

const copyEntryAnswer = async (entry: KbHistoryEntry): Promise<void> => {
  const text = displayAnswer(entry.answer)
  if (!text || !(await copyText(text))) return
  copiedId = entry.id
  if (copiedTimer !== null) clearTimeout(copiedTimer)
  copiedTimer = setTimeout(() => {
    copiedId = null
    copiedTimer = null
  }, 1800)
}

const runPrimary = (): void => {
  if (!kbState.query.trim() || busy) return
  if (useAi) void askKb()
  else void searchKb()
}

const onKeydown = (e: KeyboardEvent): void => {
  if (e.key === 'Enter' && !e.shiftKey) {
    e.preventDefault()
    runPrimary()
  }
}

const entryMeta = (entry: KbHistoryEntry): string => {
  if (entry.loading) return entry.stageLabel || 'Ищу…'
  const parts: string[] = []
  if (entry.kind === 'ask') {
    parts.push('Ответ ИИ')
    if (entry.citedChunks.length > 0) parts.push(`Источников: ${entry.citedChunks.length}`)
  } else {
    parts.push(`Найдено: ${entry.results.length}`)
  }
  if (entry.speaker) parts.push(entry.speaker)
  return parts.join(' · ')
}
</script>

<svelte:window onkeydown={onWindowKeydown} />

{#snippet chunkList(entry: KbHistoryEntry)}
  <div class="kb-chunk-list">
    {#each entry.results as chunk, i (chunk.id)}
      {const idx = $derived(i + 1)}
      <div class="kb-chunk">
        <div class="kb-chunk-top">
          <div class="kb-chunk-title-row">
            <span class="kb-chunk-num">[{idx}]</span>
            <span class="kb-chunk-title" title={chunk.title || chunk.file}>
              {chunk.title || chunk.file}
            </span>
            {#if chunk.date}
              <span class="kb-chunk-meta">{chunk.date}</span>
            {/if}
            <span class="kb-chunk-time">
              {fmtClockShort(chunk.matched_time ?? chunk.time_start)}
            </span>
          </div>

          <button
            type="button"
            class="kb-open-btn"
            onclick={() =>
              openTranscript(
                chunk.file,
                undefined,
                chunk.matched_time ?? chunk.time_start,
                chunk.matched_turn ?? chunk.turn_start,
              )}
          >
            Открыть встречу
          </button>
        </div>

        <p class="kb-chunk-text">
          {#each highlightParts(chunk.text, entry.query) as part}
            {#if part.hit}
              <mark class="kb-mark">{part.text}</mark>
            {:else}
              {part.text}
            {/if}
          {/each}
        </p>

        {#if chunk.speakers.length > 0}
          <div class="kb-chunk-speakers">{chunk.speakers.join(', ')}</div>
        {/if}
      </div>
    {/each}
  </div>
{/snippet}

<section class="kb-tab" aria-label="Поиск по записям">
  <div class="kb-toolbar">
    <div class="kb-search-row">
      <div class="kb-input-wrap">
        <svg class="kb-search-ico" width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
          <circle cx="11" cy="11" r="7" />
          <line x1="21" y1="21" x2="16.65" y2="16.65" />
        </svg>
        <input
          type="search"
          class="kb-input"
          bind:value={kbState.query}
          placeholder="Задайте вопрос или введите фразу для поиска по всем записям…"
          aria-label="Вопрос или поисковый запрос"
          onkeydown={onKeydown}
        />
      </div>

      <div class="kb-btn-group">
        {#if kbState.asking}
          <button type="button" class="kb-btn-stop" onclick={stopKb}>Остановить</button>
        {:else}
          <button
            type="button"
            class="kb-btn-primary"
            disabled={!kbState.query.trim() || busy}
            onclick={runPrimary}
          >
            {kbState.searching ? 'Ищу…' : 'Искать'}
          </button>
        {/if}
      </div>
    </div>

    <div class="kb-filter-row">
      <div class="kb-filter-left">
        {#if aiReady}
          <button
            type="button"
            class="btn-secondary btn-sm kb-ai-toggle {wantAi ? 'is-active' : ''}"
            aria-pressed={wantAi}
            title="Включить или отключить сводный ответ ИИ; без него выполняется только быстрый поиск фрагментов"
            onclick={() => (wantAi = !wantAi)}
          >
            Ответ ИИ
          </button>
        {/if}
        <div class="kb-speaker-menu">
          <button
            type="button"
            class="btn-secondary btn-sm kb-speaker-trigger"
            aria-haspopup="listbox"
            aria-expanded={speakerMenuOpen}
            aria-label="Фильтр по спикеру"
            onclick={() => (speakerMenuOpen = !speakerMenuOpen)}
          >
            <span class="kb-speaker-label">{kbState.speaker || 'Все спикеры'}</span>
            <span class="kb-speaker-chevron {speakerMenuOpen ? 'open' : ''}" aria-hidden="true">
              <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
                <polyline points="6 9 12 15 18 9" />
              </svg>
            </span>
          </button>

          {#if speakerMenuOpen}
            <button
              type="button"
              class="kb-menu-backdrop"
              aria-label="Закрыть список спикеров"
              onclick={() => (speakerMenuOpen = false)}
            ></button>
            <div class="speaker-select-popover kb-speaker-popover" role="listbox" aria-label="Спикеры">
              <button
                type="button"
                role="option"
                aria-selected={kbState.speaker === ''}
                class="speaker-select-item {kbState.speaker === '' ? 'is-selected' : ''}"
                onclick={() => pickSpeaker('')}
              >
                <span class="speaker-select-item-left">
                  <span class="speaker-select-item-name">Все спикеры</span>
                </span>
                {#if kbState.speaker === ''}
                  <span class="kb-check" aria-hidden="true">✓</span>
                {/if}
              </button>
              {#each speakerOptions as name (name)}
                <button
                  type="button"
                  role="option"
                  aria-selected={kbState.speaker === name}
                  class="speaker-select-item {kbState.speaker === name ? 'is-selected' : ''}"
                  onclick={() => pickSpeaker(name)}
                >
                  <span class="speaker-select-item-left">
                    <span class="speaker-select-item-name">{name}</span>
                  </span>
                  {#if kbState.speaker === name}
                    <span class="kb-check" aria-hidden="true">✓</span>
                  {/if}
                </button>
              {/each}
            </div>
          {/if}
        </div>

        <div class="kb-speaker-menu">
          <button
            type="button"
            class="btn-secondary btn-sm kb-speaker-trigger"
            aria-haspopup="listbox"
            aria-expanded={periodMenuOpen}
            aria-label="Период поиска"
            onclick={() => {
              periodMenuOpen = !periodMenuOpen
              speakerMenuOpen = false
            }}
          >
            <span class="kb-speaker-label">{periodLabel}</span>
            <span class="kb-speaker-chevron {periodMenuOpen ? 'open' : ''}" aria-hidden="true">
              <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round">
                <polyline points="6 9 12 15 18 9" />
              </svg>
            </span>
          </button>

          {#if periodMenuOpen}
            <button
              type="button"
              class="kb-menu-backdrop"
              aria-label="Закрыть выбор периода"
              onclick={() => (periodMenuOpen = false)}
            ></button>
            <div class="speaker-select-popover kb-speaker-popover" role="listbox" aria-label="Период">
              {#each PERIODS as p (p.id)}
                <button
                  type="button"
                  role="option"
                  aria-selected={kbState.period === p.id}
                  class="speaker-select-item {kbState.period === p.id ? 'is-selected' : ''}"
                  onclick={() => pickPeriod(p.id)}
                >
                  <span class="speaker-select-item-left">
                    <span class="speaker-select-item-name">{p.label}</span>
                  </span>
                  {#if kbState.period === p.id}
                    <span class="kb-check" aria-hidden="true">✓</span>
                  {/if}
                </button>
              {/each}
            </div>
          {/if}
        </div>

        {#if kbState.entries.length > 0 && !busy}
          <button type="button" class="kb-btn-ghost" onclick={clearKbHistory}>
            Очистить историю
          </button>
        {/if}
      </div>
    </div>

    {#if indexingNow}
      <div class="kb-index-progress" aria-live="polite">
        <div class="kb-index-progress-head">
          <span>
            {#if indexTotal > 0}
              Индексация векторов: {indexDone} из {indexTotal} ({indexPct}%)
            {:else}
              Проверяю встречи и загружаю модель индексации…
            {/if}
          </span>
        </div>
        <div class="kb-bar">
          {#if indexPct !== null}
            <div class="kb-bar-fill" style="width: {Math.max(3, indexPct)}%"></div>
          {:else}
            <div class="kb-bar-indeterminate"></div>
          {/if}
        </div>
      </div>
    {/if}
  </div>

  <div class="kb-feed">
    {#if kbState.entries.length === 0}
      <div class="kb-empty">
        <p class="kb-empty-title">Поиск по всем расшифровкам</p>
        <p class="kb-empty-sub">
          Введите вопрос или фразу и нажмите Enter — поиск найдёт фрагменты и при наличии модели соберёт сводный ответ ИИ.
        </p>
      </div>
    {:else}
      {#each kbState.entries as entry (entry.id)}
        {const visibleAnswer = $derived(displayAnswer(entry.answer))}
        <article class="kb-entry {entry.collapsed ? 'is-collapsed' : ''}">
          <button
            type="button"
            class="kb-entry-head"
            aria-expanded={!entry.collapsed}
            onclick={() => toggleKbEntry(entry.id)}
          >
            <svg
              class="kb-chevron {entry.collapsed ? '' : 'is-open'}"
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
              <polyline points="9 18 15 12 9 6" />
            </svg>
            <span class="kb-entry-query">{entry.query}</span>
            <span class="kb-entry-meta">{entryMeta(entry)}</span>
          </button>

          {#if !entry.collapsed}
            <div class="kb-entry-body">
              {#if entry.error}
                <div class="kb-error">{entry.error}</div>
              {/if}

              {#if entry.kind === 'ask'}
                <div class="kb-answer-box">
                  <div class="kb-answer-head">
                    <span class="kb-section-title">Ответ ИИ</span>
                    {#if !entry.loading && visibleAnswer}
                      <button
                        type="button"
                        class="kb-copy-btn {copiedId === entry.id ? 'is-copied' : ''}"
                        onclick={() => void copyEntryAnswer(entry)}
                      >
                        {copiedId === entry.id ? 'Скопировано' : 'Копировать'}
                      </button>
                    {/if}
                  </div>

                  {#if visibleAnswer}
                    <div class="kb-answer-text">{@html renderMarkdown(visibleAnswer)}</div>
                  {:else if entry.loading}
                    <div class="kb-progress">
                      <div class="kb-thinking">{entry.stageLabel || 'Ищу по записям…'}</div>
                      <div class="kb-bar">
                        {#if typeof entry.stagePct === 'number'}
                          <div class="kb-bar-fill" style="width: {Math.max(4, entry.stagePct)}%"></div>
                        {:else}
                          <div class="kb-bar-indeterminate"></div>
                        {/if}
                      </div>
                    </div>
                  {/if}

                  {#if entry.citedChunks.length > 0}
                    <div class="kb-cites" aria-label="Источники ответа">
                      {#each entry.citedChunks as idx (idx)}
                        {const chunk = $derived(entry.results[idx - 1])}
                        {#if chunk}
                          <button
                            type="button"
                            class="kb-cite-pill"
                            title="Открыть встречу на этом моменте"
                            onclick={() =>
                              openTranscript(
                                chunk.file,
                                undefined,
                                chunk.matched_time ?? chunk.time_start,
                                chunk.matched_turn ?? chunk.turn_start,
                              )}
                          >
                            ↗ {chunk.title || chunk.file} · {fmtClockShort(chunk.matched_time ?? chunk.time_start)}
                          </button>
                        {/if}
                      {/each}
                    </div>
                  {/if}
                </div>
                {#if entry.results.length > 0}
                  <details class="kb-chunks-details" open={!visibleAnswer && !entry.loading}>
                    <summary class="kb-chunks-summary">
                      <span class="kb-chunks-title">Найденные фрагменты</span>
                      <span class="kb-chunks-count">{entry.results.length}</span>
                    </summary>
                    <div class="kb-chunks-details-body">
                      {@render chunkList(entry)}
                    </div>
                  </details>
                {/if}
              {:else}
                <div class="kb-chunks-section">
                  <div class="kb-chunks-head">
                    <span class="kb-section-title">Найденные фрагменты</span>
                    <span class="kb-chunks-count">{entry.results.length}</span>
                  </div>

                  {#if entry.results.length === 0}
                    <p class="kb-empty-chunks">
                      {entry.loading ? 'Ищу совпадения…' : 'По этому запросу фрагментов не найдено.'}
                    </p>
                  {:else}
                    {@render chunkList(entry)}
                  {/if}
                </div>
              {/if}
            </div>
          {/if}
        </article>
      {/each}
    {/if}
  </div>
</section>

<style>
  .kb-tab {
    display: flex;
    flex-direction: column;
    gap: 14px;
    width: 100%;
    min-width: 0;
  }

  .kb-toolbar {
    display: flex;
    flex-direction: column;
    gap: 10px;
    padding-bottom: 12px;
    border-bottom: 1px solid var(--border-soft);
  }

  .kb-search-row {
    display: flex;
    gap: 8px;
    align-items: center;
    flex-wrap: wrap;
  }

  .kb-input-wrap {
    flex: 1 1 280px;
    min-width: 0;
    display: flex;
    align-items: center;
    gap: 8px;
    height: 36px;
    padding: 0 12px;
    background: rgba(15, 30, 51, 0.04);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-pill);
    transition: background 160ms ease, border-color 160ms ease, box-shadow 160ms ease;
  }

  .kb-input-wrap:focus-within {
    background: var(--bg-elevated);
    border-color: var(--accent-blue);
    box-shadow: 0 0 0 3px rgba(36, 86, 198, 0.1);
  }

  .kb-search-ico {
    flex-shrink: 0;
    color: var(--text-faint);
    pointer-events: none;
  }

  .kb-input {
    width: 100%;
    height: 100%;
    padding: 0;
    border: 0;
    outline: none;
    background: transparent;
    font: inherit;
    font-size: 13px;
    color: var(--text-primary);
  }

  .kb-btn-group {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }

  .kb-btn-primary,
  .kb-btn-stop {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    font: inherit;
    font-size: 12.5px;
    font-weight: 600;
    height: 36px;
    padding: 0 16px;
    border-radius: var(--radius-pill);
    cursor: pointer;
    white-space: nowrap;
    transition: background 140ms ease, border-color 140ms ease, color 140ms ease;
  }

  .kb-btn-primary {
    border: 1px solid #0f172a;
    background: #16233a;
    color: #fff;
  }

  .kb-btn-primary:hover:not(:disabled) {
    background: #0b1526;
    border-color: #0b1526;
  }

  .kb-btn-stop {
    border: 1px solid var(--accent-rec);
    background: var(--bg-canvas);
    color: var(--accent-rec);
  }

  .kb-btn-stop:hover {
    background: var(--accent-rec-bg);
  }

  .kb-btn-ghost {
    display: inline-flex;
    align-items: center;
    height: 30px;
    padding: 0 8px;
    font: inherit;
    font-size: 12px;
    font-weight: 500;
    line-height: 1;
    border: 1px solid transparent;
    border-radius: var(--radius-pill);
    background: transparent;
    color: var(--text-muted);
    cursor: pointer;
    white-space: nowrap;
    transition: color 140ms ease;
  }

  .kb-btn-ghost:hover {
    color: var(--text-primary);
  }

  .kb-btn-primary:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }

  .kb-filter-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    flex-wrap: wrap;
  }

  .kb-filter-left {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }

  .kb-ai-toggle,
  .kb-speaker-trigger {
    height: 30px;
    padding: 0 12px;
    line-height: 1;
  }

  .kb-ai-toggle.is-active {
    background: var(--accent-blue-soft);
    border-color: var(--accent-blue-border);
    color: var(--accent-blue);
  }

  .kb-ai-toggle.is-active:hover {
    background: var(--accent-blue-soft-hover);
    border-color: var(--accent-blue);
  }

  .kb-speaker-menu {
    position: relative;
    display: inline-flex;
    align-items: center;
  }

  .kb-speaker-trigger {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    max-width: 240px;
  }

  .kb-speaker-label {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    line-height: 1.2;
  }

  .kb-speaker-chevron {
    display: inline-flex;
    align-items: center;
    color: var(--text-faint);
    transition: transform 160ms var(--ease-spring);
  }

  .kb-speaker-chevron.open {
    transform: rotate(180deg);
  }

  .kb-menu-backdrop {
    position: fixed;
    inset: 0;
    z-index: 69;
    border: 0;
    background: transparent;
    cursor: default;
  }

  .kb-speaker-popover {
    position: absolute;
    top: calc(100% + 4px);
    left: 0;
    min-width: 210px;
    max-width: min(280px, calc(100vw - 24px));
    max-height: 260px;
    overflow-y: auto;
  }

  .kb-speaker-popover .speaker-select-item.is-selected {
    background: var(--accent-blue-soft);
    color: var(--accent-blue);
    font-weight: 500;
  }

  .kb-check {
    font-size: 12px;
    color: var(--accent-blue);
    flex-shrink: 0;
  }

  .kb-index-progress {
    display: flex;
    flex-direction: column;
    gap: 5px;
    padding: 8px 10px;
    background: var(--bg-inset);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius-inner);
  }

  .kb-index-progress-head {
    font-size: 12px;
    color: var(--text-muted);
    font-variant-numeric: tabular-nums;
  }

  .kb-feed {
    display: flex;
    flex-direction: column;
    gap: 10px;
    min-width: 0;
  }

  .kb-empty {
    background: var(--bg-inset);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius-inner);
    padding: 16px;
    display: flex;
    flex-direction: column;
    gap: 4px;
  }

  .kb-empty-title {
    font-size: 13.5px;
    font-weight: 600;
    color: var(--text-primary);
  }

  .kb-empty-sub {
    font-size: 12.5px;
    color: var(--text-muted);
    line-height: 1.5;
  }

  .kb-entry {
    background: var(--bg-canvas);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-card);
    overflow: hidden;
  }

  .kb-entry-head {
    width: 100%;
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 10px 14px;
    border: 0;
    background: var(--bg-inset);
    color: var(--text-primary);
    font: inherit;
    text-align: left;
    cursor: pointer;
    transition: background 140ms ease;
  }

  .kb-entry-head:hover {
    background: var(--bg-inset);
  }

  .kb-entry.is-collapsed .kb-entry-head {
    background: var(--bg-canvas);
  }

  .kb-entry.is-collapsed .kb-entry-head:hover {
    background: var(--bg-inset);
  }

  .kb-chevron {
    flex-shrink: 0;
    color: var(--text-faint);
    transition: transform 160ms ease;
  }

  .kb-chevron.is-open {
    transform: rotate(90deg);
  }

  .kb-entry-query {
    flex: 1;
    min-width: 0;
    font-size: 13.5px;
    font-weight: 600;
    color: var(--text-primary);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .kb-entry-meta {
    flex-shrink: 0;
    font-size: 12px;
    color: var(--text-muted);
    white-space: nowrap;
  }

  .kb-entry-body {
    padding: 12px 14px 14px;
    display: flex;
    flex-direction: column;
    gap: 12px;
    border-top: 1px solid var(--border-soft);
  }

  .kb-error {
    font-size: 12.5px;
    color: var(--accent-rec);
    background: var(--accent-rec-bg);
    border: 1px solid #f7d4d4;
    border-radius: var(--radius-inner);
    padding: 8px 10px;
  }

  .kb-answer-box {
    background: var(--bg-inset);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius-inner);
    padding: 11px 13px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .kb-answer-head,
  .kb-chunks-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }

  .kb-section-title {
    font-size: 12.5px;
    font-weight: 600;
    color: var(--text-primary);
  }

  .kb-chunks-count {
    font-size: 11.5px;
    color: var(--text-faint);
    font-variant-numeric: tabular-nums;
  }

  .kb-copy-btn {
    font: inherit;
    font-size: 11.5px;
    color: var(--text-muted);
    background: var(--bg-canvas);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-pill);
    padding: 2px 9px;
    cursor: pointer;
  }

  .kb-copy-btn:hover {
    color: var(--text-primary);
    border-color: #cbd5e1;
  }

  .kb-copy-btn.is-copied {
    color: var(--accent-ok);
    background: var(--accent-ok-bg);
    border-color: #bce3d3;
  }

  .kb-answer-text {
    font-size: 13px;
    line-height: 1.55;
    color: var(--text-primary);
    word-break: break-word;
  }

  .kb-answer-text :global(p) {
    margin: 0 0 6px;
  }

  .kb-answer-text :global(p:last-child) {
    margin-bottom: 0;
  }

  .kb-answer-text :global(ul),
  .kb-answer-text :global(ol) {
    margin: 4px 0 6px;
    padding-left: 18px;
  }

  .kb-answer-text :global(li) {
    margin: 2px 0;
  }

  .kb-answer-text :global(a) {
    color: var(--accent-blue);
  }

  .kb-progress {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }

  .kb-thinking {
    font-size: 12px;
    color: var(--text-muted);
  }

  .kb-bar {
    position: relative;
    height: 4px;
    border-radius: var(--radius-pill);
    background: var(--border-card);
    overflow: hidden;
  }

  .kb-bar-fill {
    height: 100%;
    border-radius: var(--radius-pill);
    background: var(--accent-blue);
    transition: width 180ms ease;
  }

  .kb-bar-indeterminate {
    position: absolute;
    inset: 0;
    width: 38%;
    border-radius: var(--radius-pill);
    background: var(--accent-blue);
    animation: kb-slide 1.2s ease-in-out infinite;
  }

  @keyframes kb-slide {
    0% { transform: translateX(-100%); }
    100% { transform: translateX(280%); }
  }

  .kb-cites {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    padding-top: 6px;
    border-top: 1px solid var(--border-card);
  }

  .kb-cite-pill {
    font: inherit;
    font-size: 11.5px;
    color: var(--accent-blue);
    background: var(--accent-blue-soft);
    border: 1px solid var(--accent-blue-border);
    border-radius: var(--radius-pill);
    padding: 2px 9px;
    cursor: pointer;
    max-width: 240px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .kb-cite-pill:hover {
    background: var(--accent-blue);
    border-color: var(--accent-blue);
    color: #fff;
  }

  .kb-chunks-section {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .kb-empty-chunks {
    font-size: 12.5px;
    color: var(--text-muted);
  }

  .kb-chunk-list {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }

  .kb-chunk {
    background: var(--bg-canvas);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-inner);
    padding: 10px 12px;
    display: flex;
    flex-direction: column;
    gap: 6px;
    transition: border-color 140ms ease, background 140ms ease;
  }

  .kb-chunk-top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    flex-wrap: wrap;
  }

  .kb-chunk-title-row {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    flex-wrap: wrap;
  }

  .kb-chunk-num {
    font-family: var(--font-mono);
    font-size: 11.5px;
    font-weight: 600;
    color: var(--accent-blue);
  }

  .kb-chunk-title {
    font-size: 12.5px;
    font-weight: 600;
    color: var(--text-primary);
  }

  .kb-chunk-meta {
    font-size: 11.5px;
    color: var(--text-faint);
  }

  .kb-chunk-time {
    font-family: var(--font-mono);
    font-size: 11.5px;
    font-variant-numeric: tabular-nums;
    color: var(--accent-blue);
    background: var(--accent-blue-soft);
    border-radius: var(--radius-sm);
    padding: 1px 6px;
  }

  .kb-open-btn {
    font: inherit;
    font-size: 12px;
    font-weight: 500;
    color: var(--accent-blue);
    background: transparent;
    border: 1px solid var(--accent-blue-border);
    border-radius: var(--radius-pill);
    padding: 3px 10px;
    cursor: pointer;
    white-space: nowrap;
  }

  .kb-open-btn:hover {
    background: var(--accent-blue-soft);
    border-color: var(--accent-blue);
  }

  .kb-chunk-text {
    font-size: 12.5px;
    line-height: 1.5;
    color: var(--text-primary);
    white-space: pre-wrap;
    word-break: break-word;
  }

  .kb-mark {
    background: var(--mark-bg);
    color: var(--text-primary);
    border-radius: 2px;
    padding: 0 2px;
  }

  .kb-chunk-speakers {
    font-size: 11.5px;
    color: var(--text-faint);
  }

  .kb-chunks-details {
    overflow: hidden;
    border: 1px solid var(--border-card);
    border-radius: var(--radius-inner);
    background: var(--bg-inset);
  }

  .kb-chunks-summary {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 8px 12px;
    list-style: none;
    user-select: none;
    cursor: pointer;
    font-size: 12.5px;
    font-weight: 600;
    color: var(--text-muted);
    transition: background 140ms ease, color 140ms ease;
  }

  .kb-chunks-summary::-webkit-details-marker {
    display: none;
  }

  .kb-chunks-summary::marker {
    content: '';
  }

  .kb-chunks-summary::before {
    content: '';
    flex: none;
    width: 6px;
    height: 6px;
    border-right: 1.5px solid var(--text-faint);
    border-bottom: 1.5px solid var(--text-faint);
    transform: rotate(-45deg);
    transition: transform 140ms var(--ease-spring), border-color 140ms ease;
  }

  .kb-chunks-details[open] > .kb-chunks-summary::before {
    transform: rotate(45deg);
  }

  .kb-chunks-summary:hover {
    background: var(--border-soft);
    color: var(--text-primary);
  }

  .kb-chunks-summary:hover::before {
    border-color: var(--text-muted);
  }

  .kb-chunks-title {
    flex: 1;
    min-width: 0;
  }

  .kb-chunks-details-body {
    padding: 0 10px 10px;
  }

  .kb-chunks-summary:focus-visible {
    outline: 2px solid var(--accent-blue);
    outline-offset: -2px;
    border-radius: inherit;
  }

  .kb-btn-primary:focus-visible,
  .kb-btn-stop:focus-visible,
  .kb-btn-ghost:focus-visible,
  .kb-ai-toggle:focus-visible,
  .kb-speaker-trigger:focus-visible,
  .kb-entry-head:focus-visible,
  .kb-copy-btn:focus-visible,
  .kb-cite-pill:focus-visible,
  .kb-open-btn:focus-visible {
    outline: 2px solid var(--accent-blue);
    outline-offset: 1px;
  }
</style>
