<script lang="ts">
import { onMount } from 'svelte'
import { fmtClockShort } from '../lib/api'
import {
  askKb,
  type KbStrategy,
  kbState,
  loadKbStatus,
  reindexKb,
  searchKb,
  setStrategy,
  stopKb,
} from '../lib/kb.svelte.ts'
import { renderMarkdown } from '../lib/markdown'
import { peopleState } from '../lib/people.svelte.ts'
import { copyText } from '../lib/toast.svelte.ts'
import { openTranscript } from '../lib/ui.svelte.ts'

const STRATEGIES: readonly { id: KbStrategy; label: string }[] = [
  { id: 'hybrid', label: 'Гибрид' },
  { id: 'bm25', label: 'Только BM25' },
  { id: 'vector', label: 'Только векторы' },
]

let copied = $state(false)
let copiedTimer: ReturnType<typeof setTimeout> | null = null
let activeChunkIdx = $state<number | null>(null)

onMount(() => {
  void loadKbStatus()
  return () => {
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
  for (const chunk of kbState.results) {
    for (const s of chunk.speakers) {
      const clean = s.trim()
      if (clean) names.add(clean)
    }
  }
  return Array.from(names).sort((a, b) => a.localeCompare(b, 'ru'))
})

const displayAnswer = (raw: string): string =>
  raw
    .replace(/^(?:Опорные реплики|Источники|Фрагменты|References|Sources):.*$/gim, '')
    .replace(/\s*[[(]#\d+(?:[\s,;–—-]*#?\d+)*[\])]/g, '')
    .replace(/\s+([.,;:!?])/g, '$1')
    .trim()

const visibleAnswer = $derived(displayAnswer(kbState.answer))
const canCopy = $derived(!kbState.asking && Boolean(visibleAnswer))
const busy = $derived(kbState.asking || kbState.searching)
const citedSet = $derived(new Set(kbState.citedChunks))

const queryTokens = $derived.by(() =>
  kbState.query
    .trim()
    .split(/[^\p{L}\p{N}]+/u)
    .filter((t) => t.length >= 2)
    .map((t) => t.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'))
    .slice(0, 8),
)

const highlightParts = (text: string): { text: string; hit: boolean }[] => {
  if (queryTokens.length === 0) return [{ text, hit: false }]
  const re = new RegExp(`(${queryTokens.join('|')})`, 'gi')
  return text
    .split(re)
    .map((part, i) => ({ text: part, hit: i % 2 === 1 }))
    .filter((p) => p.text.length > 0)
}

const fmtScore = (val: number): string =>
  val >= 0 && val <= 1 ? `${Math.round(val * 100)}%` : val.toFixed(2)

const strategyLabel = (id: string): string => STRATEGIES.find((s) => s.id === id)?.label || id

const copyAnswer = async (): Promise<void> => {
  if (!visibleAnswer || !(await copyText(visibleAnswer))) return
  copied = true
  if (copiedTimer !== null) clearTimeout(copiedTimer)
  copiedTimer = setTimeout(() => {
    copied = false
    copiedTimer = null
  }, 1800)
}

const focusChunk = (oneBasedIdx: number): void => {
  activeChunkIdx = oneBasedIdx
  const el = document.getElementById(`kb-chunk-${oneBasedIdx}`)
  el?.scrollIntoView({ behavior: 'smooth', block: 'nearest' })
}

const runAsk = (): void => {
  activeChunkIdx = null
  void askKb()
}

const runSearch = (): void => {
  activeChunkIdx = null
  void searchKb()
}

const pickStrategy = (next: KbStrategy): void => {
  if (kbState.strategy === next) return
  activeChunkIdx = null
  setStrategy(next)
}

const onKeydown = (e: KeyboardEvent): void => {
  if (e.key === 'Enter' && !e.shiftKey) {
    e.preventDefault()
    if (kbState.query.trim() && !kbState.asking) {
      runAsk()
    }
  }
}
</script>

<section class="kb-tab" aria-label="База знаний по архиву встреч">
  <header class="kb-head">
    <div>
      <h2 class="kb-title">База знаний</h2>
      <p class="kb-sub">
        Локальный поиск и ответы ИИ по всем расшифрованным встречам без отправки данных в облако.
      </p>
    </div>
  </header>

  <div class="kb-toolbar">
    <input
      type="text"
      class="kb-input"
      bind:value={kbState.query}
      aria-label="Поиск или вопрос по архиву встреч"
      placeholder="Задайте вопрос по архиву или введите слова для поиска…"
      disabled={kbState.asking}
      onkeydown={onKeydown}
    />
    <div class="kb-toolbar-btns">
      {#if kbState.asking}
        <button type="button" class="kb-btn-stop" onclick={stopKb}>Остановить</button>
      {:else}
        <button
          type="button"
          class="btn-primary btn-sm kb-focus"
          disabled={!kbState.query.trim() || kbState.searching}
          onclick={runAsk}
        >
          Спросить ИИ
        </button>
      {/if}
      <button
        type="button"
        class="btn-secondary btn-sm kb-focus"
        disabled={!kbState.query.trim() || busy}
        onclick={runSearch}
      >
        {kbState.searching ? 'Ищу…' : 'Только поиск'}
      </button>
    </div>
  </div>

  <div class="kb-filters">
    <div class="kb-filters-left">
      <div class="kb-seg" role="group" aria-label="Стратегия поиска">
        {#each STRATEGIES as strat (strat.id)}
          <button
            type="button"
            class="kb-seg-btn {kbState.strategy === strat.id ? 'active' : ''}"
            aria-pressed={kbState.strategy === strat.id}
            disabled={kbState.asking}
            onclick={() => pickStrategy(strat.id)}
          >
            {strat.label}
          </button>
        {/each}
      </div>

      <select
        class="kb-select"
        aria-label="Фильтр по спикеру"
        bind:value={kbState.speaker}
        disabled={kbState.asking}
      >
        <option value="">Все спикеры</option>
        {#each speakerOptions as name (name)}
          <option value={name}>{name}</option>
        {/each}
      </select>
    </div>

    <div class="kb-status-bar">
      <span class="kb-status-pill">
        {#if kbState.status}
          {kbState.status.indexed_meetings} встреч · {kbState.status.total_chunks} фрагментов
          {#if kbState.status.vectors_ready}
            <span class="kb-status-vec is-ready">
              · векторы готовы{#if typeof kbState.status.vector_chunks === 'number' && kbState.status.vector_chunks < kbState.status.total_chunks}
                ({kbState.status.vector_chunks}/{kbState.status.total_chunks}){/if}
            </span>
          {:else}
            <span class="kb-status-vec">· только BM25</span>
          {/if}
        {:else}
          Индекс загружается…
        {/if}
      </span>
      <button
        type="button"
        class="kb-reindex-btn"
        disabled={kbState.reindexing || Boolean(kbState.status?.indexing)}
        onclick={() => void reindexKb()}
      >
        {kbState.reindexing || kbState.status?.indexing ? 'Обновляю…' : 'Обновить индекс'}
      </button>
    </div>
  </div>

  {#if !kbState.vectorsReady && kbState.strategy !== 'bm25'}
    <p class="kb-vec-note">
      Сейчас работает поиск BM25. Для векторного и гибридного режима поместите локальную ONNX-модель эмбеддингов в <code>models/kb-embedder/</code> или укажите <code>MR_KB_EMBEDDER_DIR</code>.
    </p>
  {/if}

  <div class="kb-grid">
    <div class="kb-col">
      <div class="kb-answer-card">
        <div class="kb-card-head">
          <div class="kb-card-head-left">
            <h3 class="kb-card-title">Ответ ИИ</h3>
            {#if kbState.strategyUsed}
              <span class="kb-meta-pill">{strategyLabel(kbState.strategyUsed)}</span>
            {/if}
          </div>
          {#if canCopy}
            <button
              type="button"
              class="kb-copy-btn {copied ? 'is-copied' : ''}"
              title="Копировать ответ в буфер"
              onclick={() => void copyAnswer()}
            >
              {copied ? 'Скопировано' : 'Копировать'}
            </button>
          {/if}
        </div>

        {#if kbState.asking && !visibleAnswer}
          <div class="kb-progress">
            <div class="kb-thinking">{kbState.stageLabel || 'Готовлю ответ…'}</div>
            <div class="kb-bar">
              {#if typeof kbState.stagePct === 'number'}
                <div class="kb-bar-fill" style="width: {Math.max(4, kbState.stagePct)}%"></div>
              {:else}
                <div class="kb-bar-indeterminate"></div>
              {/if}
            </div>
          </div>
        {:else if visibleAnswer}
          <div class="kb-answer-text">{@html renderMarkdown(visibleAnswer)}</div>
        {:else if !kbState.error}
          <p class="kb-empty-hint">
            {#if kbState.hasSearched && kbState.results.length > 0}
              Найдены фрагменты справа. Нажмите «Спросить ИИ», чтобы собрать единый ответ со ссылками.
            {:else}
              Введите вопрос и нажмите «Спросить ИИ» или выполните быстрый поиск по фрагментам.
            {/if}
          </p>
        {/if}

        {#if kbState.error}
          <div class="kb-error">{kbState.error}</div>
        {/if}

        {#if kbState.citedChunks.length > 0}
          <div class="kb-citations" aria-label="Ссылки на фрагменты">
            {#each kbState.citedChunks as idx (idx)}
              {@const chunk = kbState.results[idx - 1]}
              <button
                type="button"
                class="kb-cite-pill {activeChunkIdx === idx ? 'is-active' : ''}"
                title={chunk ? `${chunk.title || chunk.file} · ${fmtClockShort(chunk.matched_time ?? chunk.time_start)}` : `Фрагмент ${idx}`}
                onclick={() => focusChunk(idx)}
              >
                [{idx}]{chunk?.title ? ` ${chunk.title}` : ''}
              </button>
            {/each}
          </div>
        {/if}
      </div>
    </div>

    <div class="kb-col">
      <div class="kb-results-head">
        <h3 class="kb-card-title">Фрагменты встреч</h3>
        {#if kbState.results.length > 0}
          <span class="kb-results-count">{kbState.results.length}</span>
        {/if}
      </div>

      {#if kbState.results.length === 0}
        <div class="kb-empty-box">
          {#if kbState.searching}
            Поиск по архиву…
          {:else if kbState.hasSearched}
            Ничего не найдено. Попробуйте переформулировать запрос или сбросить фильтр по спикеру.
          {:else}
            Здесь появятся подходящие фрагменты из встреч с оценками релевантности и переходом к таймкоду.
          {/if}
        </div>
      {:else}
        <div class="kb-results-list">
          {#each kbState.results as chunk, i (chunk.id)}
            {@const oneBased = i + 1}
            {@const isCited = citedSet.has(oneBased)}
            {@const isActive = activeChunkIdx === oneBased}
            <article
              id="kb-chunk-{oneBased}"
              class="kb-chunk-card {isCited ? 'is-cited' : ''} {isActive ? 'is-active' : ''}"
            >
              <div class="kb-chunk-top">
                <div class="kb-chunk-title-row">
                  <span class="kb-chunk-idx">[#{oneBased}]</span>
                  <span class="kb-chunk-title">{chunk.title || chunk.file}</span>
                </div>
                <div class="kb-chunk-meta">
                  {#if chunk.date}
                    <span>{chunk.date}</span>
                  {/if}
                  <span class="kb-chunk-time">{fmtClockShort(chunk.matched_time ?? chunk.time_start)}</span>
                </div>
              </div>

              {#if chunk.speakers.length > 0}
                <div class="kb-chunk-speakers">{chunk.speakers.join(', ')}</div>
              {/if}

              <p class="kb-chunk-text">
                {#each highlightParts(chunk.text) as part}
                  {#if part.hit}
                    <mark class="kb-mark">{part.text}</mark>
                  {:else}{part.text}{/if}
                {/each}
              </p>

              <div class="kb-chunk-foot">
                <div class="kb-scores">
                  {#if chunk.bm25_score > 0 || chunk.vector_score === null}
                    <span class="kb-score-badge">BM25 {fmtScore(chunk.bm25_score)}</span>
                  {/if}
                  {#if chunk.vector_score !== null}
                    <span class="kb-score-badge is-vec">Vec {fmtScore(chunk.vector_score)}</span>
                  {/if}
                  {#if chunk.rerank_score !== null}
                    <span class="kb-score-badge is-rerank">Rerank {fmtScore(chunk.rerank_score)}</span>
                  {/if}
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
            </article>
          {/each}
        </div>
      {/if}
    </div>
  </div>
</section>

<style>
  .kb-tab {
    display: flex;
    flex-direction: column;
    gap: 12px;
    min-width: 0;
  }
  .kb-head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: 12px;
  }
  .kb-title {
    font-size: 16px;
    font-weight: 700;
    color: var(--text-primary);
    line-height: 1.3;
  }
  .kb-sub {
    margin-top: 3px;
    font-size: 12.5px;
    color: var(--text-muted);
    line-height: 1.45;
  }
  .kb-toolbar {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }
  .kb-input {
    flex: 1 1 280px;
    min-width: 0;
    font: inherit;
    font-size: 13px;
    color: var(--text-primary);
    background: var(--bg-inset);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-inner);
    padding: 8px 12px;
    transition: border-color 140ms ease, background 140ms ease;
  }
  .kb-input:focus {
    background: var(--bg-canvas);
    border-color: var(--accent-blue);
  }
  .kb-toolbar-btns {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }
  .kb-btn-stop {
    font: inherit;
    font-size: 12px;
    font-weight: 600;
    color: var(--accent-rec);
    background: var(--bg-canvas);
    border: 1px solid var(--accent-rec);
    border-radius: var(--radius-pill);
    padding: 6px 13px;
    cursor: pointer;
    white-space: nowrap;
    transition: background 140ms ease, border-color 140ms ease, color 140ms ease;
  }
  .kb-btn-stop:hover {
    background: #fef2f2;
    border-color: var(--accent-rec-hover);
    color: var(--accent-rec-hover);
  }
  .kb-filters {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    flex-wrap: wrap;
    padding-bottom: 10px;
    border-bottom: 1px solid var(--border-soft);
  }
  .kb-filters-left {
    display: flex;
    align-items: center;
    gap: 8px;
    flex-wrap: wrap;
  }
  .kb-seg {
    display: inline-flex;
    align-items: center;
    background: var(--bg-inset);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-pill);
    padding: 2px;
    gap: 2px;
  }
  .kb-seg-btn {
    font: inherit;
    font-size: 12px;
    font-weight: 500;
    color: var(--text-muted);
    background: transparent;
    border: 0;
    border-radius: var(--radius-pill);
    padding: 4px 10px;
    cursor: pointer;
    white-space: nowrap;
    transition: background 140ms ease, color 140ms ease;
  }
  .kb-seg-btn:hover:not(:disabled) {
    color: var(--text-primary);
  }
  .kb-seg-btn.active {
    background: var(--bg-canvas);
    color: var(--text-primary);
    font-weight: 600;
    box-shadow: 0 1px 2px rgba(15, 30, 51, 0.08);
  }
  .kb-seg-btn:disabled {
    opacity: 0.55;
    cursor: not-allowed;
  }
  .kb-select {
    font: inherit;
    font-size: 12px;
    color: var(--text-primary);
    background: var(--bg-canvas);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-pill);
    padding: 5px 10px;
    cursor: pointer;
  }
  .kb-status-bar {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }
  .kb-status-pill {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    font-size: 11.5px;
    color: var(--text-muted);
    background: var(--bg-inset);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius-pill);
    padding: 4px 10px;
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .kb-status-vec {
    color: var(--text-faint);
  }
  .kb-status-vec.is-ready {
    color: var(--accent-ok);
    font-weight: 600;
  }
  .kb-reindex-btn {
    font: inherit;
    font-size: 11.5px;
    font-weight: 500;
    color: var(--text-muted);
    background: var(--bg-canvas);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-pill);
    padding: 4px 10px;
    cursor: pointer;
    white-space: nowrap;
    transition: border-color 140ms ease, color 140ms ease, background 140ms ease;
  }
  .kb-reindex-btn:hover:not(:disabled) {
    background: var(--bg-inset);
    border-color: #cbd5e1;
    color: var(--text-primary);
  }
  .kb-reindex-btn:disabled {
    opacity: 0.55;
    cursor: not-allowed;
  }
  .kb-vec-note {
    font-size: 12px;
    color: var(--text-muted);
    background: var(--bg-inset);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius-inner);
    padding: 7px 10px;
    line-height: 1.45;
  }
  .kb-vec-note code {
    font-family: var(--font-mono);
    font-size: 11.5px;
    color: var(--text-primary);
  }
  .kb-grid {
    display: grid;
    grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
    gap: 14px;
    align-items: start;
  }
  .kb-col {
    display: flex;
    flex-direction: column;
    gap: 10px;
    min-width: 0;
  }
  .kb-answer-card {
    background: var(--bg-canvas);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-inner);
    padding: 12px 14px;
    display: flex;
    flex-direction: column;
    gap: 10px;
    min-width: 0;
  }
  .kb-card-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    min-height: 24px;
  }
  .kb-card-head-left {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }
  .kb-card-title {
    font-size: 13px;
    font-weight: 700;
    color: var(--text-primary);
  }
  .kb-meta-pill {
    font-size: 11px;
    color: var(--text-muted);
    background: var(--bg-inset);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius-pill);
    padding: 1px 8px;
    white-space: nowrap;
  }
  .kb-copy-btn {
    margin-left: auto;
    flex-shrink: 0;
    font: inherit;
    font-size: 11px;
    font-weight: 500;
    line-height: 1;
    color: var(--text-muted);
    background: var(--bg-canvas);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-pill);
    padding: 4px 9px;
    cursor: pointer;
    white-space: nowrap;
    transition: border-color 140ms ease, color 140ms ease, background 140ms ease;
  }
  .kb-copy-btn:hover {
    background: var(--bg-inset);
    border-color: #cbd5e1;
    color: var(--text-primary);
  }
  .kb-copy-btn.is-copied {
    color: var(--accent-ok);
    background: var(--accent-ok-bg);
    border-color: #b7e3d1;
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
    background: var(--border-soft);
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
    0% {
      transform: translateX(-100%);
    }
    100% {
      transform: translateX(280%);
    }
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
  .kb-answer-text :global(code) {
    font-family: var(--font-mono);
    font-size: 12px;
    background: var(--bg-inset);
    border: 1px solid var(--border-soft);
    border-radius: 4px;
    padding: 0 4px;
  }
  .kb-answer-text :global(a) {
    color: var(--accent-blue);
  }
  .kb-empty-hint {
    font-size: 12.5px;
    color: var(--text-muted);
    line-height: 1.5;
  }
  .kb-error {
    font-size: 12.5px;
    color: var(--accent-rec);
    line-height: 1.45;
  }
  .kb-citations {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    padding-top: 8px;
    border-top: 1px solid var(--border-soft);
  }
  .kb-cite-pill {
    font: inherit;
    font-size: 11.5px;
    color: var(--accent-blue);
    background: var(--bg-inset);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-pill);
    padding: 3px 9px;
    cursor: pointer;
    max-width: 240px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    transition: border-color 140ms ease, background 140ms ease;
  }
  .kb-cite-pill:hover,
  .kb-cite-pill.is-active {
    border-color: var(--accent-blue);
    background: #eef3fe;
  }
  .kb-results-head {
    display: flex;
    align-items: center;
    gap: 8px;
    min-height: 24px;
  }
  .kb-results-count {
    font-size: 11px;
    font-weight: 600;
    color: var(--text-muted);
    background: var(--bg-inset);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius-pill);
    padding: 1px 7px;
    font-variant-numeric: tabular-nums;
  }
  .kb-empty-box {
    background: var(--bg-inset);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius-inner);
    padding: 14px;
    font-size: 12.5px;
    color: var(--text-muted);
    line-height: 1.5;
  }
  .kb-results-list {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .kb-chunk-card {
    background: var(--bg-canvas);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-inner);
    padding: 10px 12px;
    display: flex;
    flex-direction: column;
    gap: 6px;
    transition: border-color 140ms ease, background 140ms ease;
  }
  .kb-chunk-card.is-cited {
    border-left: 3px solid var(--accent-blue);
  }
  .kb-chunk-card.is-active {
    border-color: var(--accent-blue);
    background: #f5f8ff;
  }
  .kb-chunk-top {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 8px;
    flex-wrap: wrap;
  }
  .kb-chunk-title-row {
    display: inline-flex;
    align-items: baseline;
    gap: 6px;
    min-width: 0;
  }
  .kb-chunk-idx {
    font-family: var(--font-mono);
    font-size: 11.5px;
    font-weight: 600;
    color: var(--accent-blue);
    white-space: nowrap;
  }
  .kb-chunk-title {
    font-size: 13px;
    font-weight: 600;
    color: var(--text-primary);
    word-break: break-word;
  }
  .kb-chunk-meta {
    display: inline-flex;
    align-items: center;
    gap: 8px;
    font-size: 11.5px;
    color: var(--text-faint);
    white-space: nowrap;
  }
  .kb-chunk-time {
    font-family: var(--font-mono);
    color: var(--accent-blue);
    font-variant-numeric: tabular-nums;
  }
  .kb-chunk-speakers {
    font-size: 11.5px;
    color: var(--text-muted);
  }
  .kb-chunk-text {
    font-size: 12.5px;
    line-height: 1.5;
    color: var(--text-primary);
    word-break: break-word;
    white-space: pre-wrap;
  }
  .kb-mark {
    background: var(--accent-amber-bg);
    color: inherit;
    border-radius: 3px;
    padding: 0 2px;
  }
  .kb-chunk-foot {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    flex-wrap: wrap;
    padding-top: 4px;
    border-top: 1px solid var(--border-soft);
  }
  .kb-scores {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    flex-wrap: wrap;
    min-height: 22px;
  }
  .kb-score-badge {
    display: inline-flex;
    align-items: center;
    font-family: var(--font-mono);
    font-size: 10.5px;
    line-height: 1.4;
    color: var(--text-muted);
    background: var(--bg-inset);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius-sm);
    padding: 1px 6px;
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .kb-score-badge.is-vec {
    color: var(--accent-blue);
    background: #eef3fe;
    border-color: #c7d6f5;
  }
  .kb-score-badge.is-rerank {
    color: var(--accent-ok);
    background: var(--accent-ok-bg);
    border-color: #b7e3d1;
  }
  .kb-open-btn {
    font: inherit;
    font-size: 11.5px;
    font-weight: 600;
    color: var(--accent-blue);
    background: transparent;
    border: 1px solid var(--border-card);
    border-radius: var(--radius-pill);
    padding: 3px 10px;
    cursor: pointer;
    white-space: nowrap;
    transition: border-color 140ms ease, background 140ms ease;
  }
  .kb-open-btn:hover {
    border-color: var(--accent-blue);
    background: #eef3fe;
  }
  .kb-focus:focus-visible,
  .kb-btn-stop:focus-visible,
  .kb-seg-btn:focus-visible,
  .kb-select:focus-visible,
  .kb-reindex-btn:focus-visible,
  .kb-copy-btn:focus-visible,
  .kb-cite-pill:focus-visible,
  .kb-open-btn:focus-visible {
    outline: 2px solid var(--accent-blue);
    outline-offset: 1px;
  }
  @media (max-width: 900px) {
    .kb-grid {
      grid-template-columns: 1fr;
    }
  }
</style>
