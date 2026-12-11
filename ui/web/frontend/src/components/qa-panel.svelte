<script lang="ts">
import { tick } from 'svelte'
import type { SummaryItem, Utterance } from '../lib/api'
import { fmtClockShort } from '../lib/api'
import { renderMarkdown } from '../lib/markdown'
import { askQa, clearQa, loadQaForFile, qaState, stopQa } from '../lib/qa.svelte.ts'
import { summaryState } from '../lib/summary.svelte.ts'
import { engine } from '../lib/transcript.svelte.ts'

type Props = {
  file: string
  utterances?: Utterance[]
  activeEvidenceKey?: string
  playingEvidenceKey?: string
  onselectevidence?: (
    sectionId: string,
    itemIndex: number,
    item: SummaryItem,
    turns: number[],
  ) => void
  ontoggleplay?: (sectionId: string, itemIndex: number, item: SummaryItem, turns: number[]) => void
}

let {
  file,
  utterances = [],
  activeEvidenceKey = '',
  playingEvidenceKey = '',
  onselectevidence,
  ontoggleplay,
}: Props = $props()

const QUICK_PROMPTS = [
  'Какие решения приняли на встрече?',
  'Какие задачи и сроки назвали?',
  'Какие вопросы остались открытыми?',
]

let draft = $state('')
let feedEl = $state<HTMLElement | null>(null)

$effect(() => {
  if (file) loadQaForFile(file)
})

$effect(() => {
  const count = qaState.items.length
  const lastLen = qaState.items[count - 1]?.answer.length ?? 0
  if (count > 0 && lastLen >= 0) {
    void tick().then(() => {
      if (feedEl) feedEl.scrollTop = feedEl.scrollHeight
    })
  }
})

const hardBlock = $derived(
  summaryState.blockReason === 'unsupported' ||
    summaryState.blockReason === 'runtime_missing' ||
    summaryState.blockReason === 'low_memory',
)
const softBlock = $derived(
  summaryState.blockReason === 'transcribing' ||
    summaryState.blockReason === 'recording' ||
    summaryState.blockReason === 'busy_summary' ||
    summaryState.phase === 'generating' ||
    engine.running,
)
const modelMissing = $derived(
  summaryState.blockReason === 'model_missing' ||
    summaryState.blockReason === 'model_download' ||
    summaryState.model?.is_installed === false,
)
const disabled = $derived(hardBlock || softBlock || modelMissing)

const blockNotice = $derived.by(() => {
  if (modelMissing) return 'Для диалога нужна локальная модель итогов. Установите её во вкладке «Модели».'
  if (summaryState.blockReason === 'runtime_missing') return 'Локальный движок ИИ не найден.'
  if (summaryState.blockReason === 'low_memory') return 'Недостаточно свободной памяти для запуска модели.'
  if (summaryState.blockReason === 'recording') return 'Идёт запись. Диалог доступен после её окончания.'
  if (summaryState.blockReason === 'transcribing' || engine.running) {
    return 'Идёт расшифровка. Диалог доступен после её окончания.'
  }
  if (summaryState.blockReason === 'busy_summary' || summaryState.phase === 'generating') {
    return 'Сейчас собираются итоги. Дождитесь завершения.'
  }
  return ''
})

const displayAnswer = (raw: string): string =>
  raw
    .replace(/^(?:Опорные реплики|Источники|Реплики|References|Sources):.*$/gim, '')
    .replace(/\s*[\[(]#\d+(?:[\s,;–—-]*#?\d+)*[\])]/g, '')
    .replace(/\s+([.,;:!?])/g, '$1')
    .trim()

const citationTime = (turnIdx: number): string => {
  const u = utterances[turnIdx]
  return u ? fmtClockShort(u.start) : `#${turnIdx}`
}

const citationSpeaker = (turnIdx: number): string => utterances[turnIdx]?.speaker?.trim() || ''

const makeEvidenceItem = (text: string, turnIdx: number): SummaryItem => ({
  text,
  source_turns: [turnIdx],
})

const selectTurn = (msgId: number, turnIdx: number, text: string): void => {
  onselectevidence?.(`qa-${msgId}`, turnIdx, makeEvidenceItem(text, turnIdx), [turnIdx])
}

const playTurn = (msgId: number, turnIdx: number, text: string): void => {
  ontoggleplay?.(`qa-${msgId}`, turnIdx, makeEvidenceItem(text, turnIdx), [turnIdx])
}

const submit = (question = draft): void => {
  const q = question.trim()
  if (!q || disabled || qaState.streaming) return
  draft = ''
  void askQa(file, q)
}

const onKeydown = (e: KeyboardEvent): void => {
  if (e.key === 'Enter' && !e.shiftKey) {
    e.preventDefault()
    submit()
  }
}
</script>

<section class="qa-panel" aria-label="Диалог с записью">
  {#if blockNotice}
    <div class="qa-blocked">{blockNotice}</div>
  {/if}

  <div class="qa-feed" bind:this={feedEl}>
    {#if qaState.items.length === 0}
      <div class="qa-empty">
        <p class="qa-empty-title">Спросите по этой встрече</p>
        <p class="qa-empty-sub">
          Ответ строится локально по расшифровке со ссылками на реплики и таймкоды.
        </p>
        <div class="qa-chips">
          {#each QUICK_PROMPTS as prompt}
            <button
              type="button"
              class="qa-chip"
              disabled={disabled || qaState.streaming}
              onclick={() => submit(prompt)}
            >
              {prompt}
            </button>
          {/each}
        </div>
      </div>
    {:else}
      {#each qaState.items as item (item.id)}
        {@const visibleText = displayAnswer(item.answer)}
        <div class="qa-turn">
          <div class="qa-q">{item.question}</div>
          <div class="qa-a">
            {#if item.mode}
              <div class="qa-meta">
                {item.mode === 'full'
                  ? 'Контекст: вся встреча'
                  : `Отобрано фрагментов: ${item.turnsConsidered ?? 0}`}
              </div>
            {/if}

            {#if visibleText}
              <div class="qa-text">{@html renderMarkdown(visibleText)}</div>
            {:else if item.streaming}
              <div class="qa-progress">
                <div class="qa-thinking">{item.stageLabel || 'Готовлю контекст…'}</div>
                <div class="qa-bar">
                  {#if typeof item.stagePct === 'number'}
                    <div class="qa-bar-fill" style="width: {Math.max(4, item.stagePct)}%"></div>
                  {:else}
                    <div class="qa-bar-indeterminate"></div>
                  {/if}
                </div>
              </div>
            {/if}

            {#if item.error}
              <div class="qa-err">{item.error}</div>
            {/if}

            {#if item.citations.length > 0}
              <div class="qa-citations">
                {#each item.citations as turnIdx (turnIdx)}
                  {@const key = `qa-${item.id}:${turnIdx}`}
                  {@const isActive = activeEvidenceKey === key}
                  {@const isPlaying = playingEvidenceKey === key}
                  {@const speaker = citationSpeaker(turnIdx)}
                  <div class="qa-cite-chip {isActive ? 'is-active' : ''} {isPlaying ? 'is-playing' : ''}">
                    <button
                      type="button"
                      class="qa-cite-link"
                      title="Перейти к реплике"
                      onclick={() => selectTurn(item.id, turnIdx, item.question)}
                    >
                      <span class="qa-cite-time">{citationTime(turnIdx)}</span>
                      {#if speaker}
                        <span class="qa-cite-spk">{speaker}</span>
                      {/if}
                    </button>
                    <button
                      type="button"
                      class="qa-play-btn {isPlaying ? 'is-playing' : ''}"
                      aria-label={isPlaying ? 'Остановить воспроизведение' : 'Прослушать реплику'}
                      title={isPlaying ? 'Остановить' : 'Прослушать реплику'}
                      onclick={(e) => {
                        e.stopPropagation()
                        playTurn(item.id, turnIdx, item.question)
                      }}
                    >
                      {#if isPlaying}
                        <svg width="8" height="8" viewBox="0 0 10 10" fill="currentColor" aria-hidden="true">
                          <rect x="1.5" y="1.5" width="7" height="7" rx="1" />
                        </svg>
                      {:else}
                        <svg width="8" height="9" viewBox="0 0 10 10" fill="currentColor" aria-hidden="true">
                          <polygon points="2.5,1 9,5 2.5,9" />
                        </svg>
                      {/if}
                    </button>
                  </div>
                {/each}
              </div>
            {/if}
          </div>
        </div>
      {/each}
    {/if}
  </div>

  <div class="qa-composer">
    <textarea
      rows="2"
      bind:value={draft}
      placeholder="Задайте вопрос по расшифровке…"
      disabled={disabled || qaState.streaming}
      onkeydown={onKeydown}
    ></textarea>
    <div class="qa-actions">
      {#if qaState.items.length > 0 && !qaState.streaming}
        <button type="button" class="qa-btn-ghost" onclick={clearQa}>Очистить историю</button>
      {:else}
        <span class="qa-hint">Enter — отправить</span>
      {/if}

      {#if qaState.streaming}
        <button type="button" class="qa-btn-stop" onclick={stopQa}>Остановить</button>
      {:else}
        <button
          type="button"
          class="qa-btn-send"
          disabled={disabled || !draft.trim()}
          onclick={() => submit()}
        >
          Спросить
        </button>
      {/if}
    </div>
  </div>
</section>

<style>
  .qa-panel {
    display: flex;
    flex-direction: column;
    gap: 10px;
    height: 100%;
    flex: 1;
    min-height: 0;
  }
  .qa-blocked {
    font-size: 12px;
    color: var(--accent-amber);
    background: var(--accent-amber-bg);
    border: 1px solid #e8d6a8;
    border-radius: var(--radius-inner);
    padding: 8px 10px;
    line-height: 1.45;
  }
  .qa-feed {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    display: flex;
    flex-direction: column;
    gap: 12px;
    padding-right: 2px;
  }
  .qa-empty {
    background: var(--bg-inset);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius-inner);
    padding: 12px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .qa-empty-title {
    font-size: 13px;
    font-weight: 600;
    color: var(--text-primary);
  }
  .qa-empty-sub {
    font-size: 12px;
    color: var(--text-muted);
    line-height: 1.45;
  }
  .qa-chips {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    margin-top: 2px;
  }
  .qa-chip {
    font-size: 12px;
    color: var(--text-primary);
    background: var(--bg-canvas);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-pill);
    padding: 5px 10px;
    cursor: pointer;
    text-align: left;
    transition: border-color 0.15s ease, color 0.15s ease;
  }
  .qa-chip:hover:not(:disabled) {
    border-color: var(--accent-blue);
    color: var(--accent-blue);
  }
  .qa-chip:disabled {
    opacity: 0.55;
    cursor: not-allowed;
  }
  .qa-turn {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .qa-q {
    align-self: flex-end;
    max-width: 90%;
    font-size: 13px;
    line-height: 1.45;
    color: var(--text-primary);
    background: var(--bg-inset);
    border: 1px solid var(--border-card);
    border-radius: 10px 10px 3px 10px;
    padding: 7px 10px;
    white-space: pre-wrap;
  }
  .qa-a {
    background: var(--bg-canvas);
    border: 1px solid var(--border-card);
    border-radius: 10px 10px 10px 3px;
    padding: 9px 11px;
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .qa-meta {
    font-size: 11px;
    color: var(--text-faint);
  }
  .qa-text {
    font-size: 13px;
    line-height: 1.5;
    color: var(--text-primary);
    word-break: break-word;
  }
  .qa-text :global(p) {
    margin: 0 0 6px;
  }
  .qa-text :global(p:last-child) {
    margin-bottom: 0;
  }
  .qa-text :global(h1),
  .qa-text :global(h2),
  .qa-text :global(h3) {
    font-size: 13px;
    font-weight: 600;
    margin: 8px 0 4px;
    color: var(--text-primary);
  }
  .qa-text :global(h1:first-child),
  .qa-text :global(h2:first-child),
  .qa-text :global(h3:first-child) {
    margin-top: 0;
  }
  .qa-text :global(ul),
  .qa-text :global(ol) {
    margin: 4px 0 6px;
    padding-left: 18px;
  }
  .qa-text :global(ul:last-child),
  .qa-text :global(ol:last-child) {
    margin-bottom: 0;
  }
  .qa-text :global(li) {
    margin: 2px 0;
  }
  .qa-text :global(code) {
    font-family: var(--font-mono);
    font-size: 12px;
    background: var(--bg-inset);
    border: 1px solid var(--border-soft);
    border-radius: 4px;
    padding: 0 4px;
  }
  .qa-text :global(pre) {
    margin: 6px 0;
    padding: 8px 10px;
    background: var(--bg-inset);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-sm);
    overflow-x: auto;
  }
  .qa-text :global(pre code) {
    background: transparent;
    border: 0;
    padding: 0;
  }
  .qa-text :global(hr) {
    border: 0;
    border-top: 1px solid var(--border-soft);
    margin: 8px 0;
  }
  .qa-thinking {
    font-size: 12px;
    color: var(--text-muted);
  }
  .qa-progress {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .qa-bar {
    position: relative;
    height: 4px;
    border-radius: var(--radius-pill);
    background: var(--border-soft);
    overflow: hidden;
  }
  .qa-bar-fill {
    height: 100%;
    border-radius: var(--radius-pill);
    background: var(--accent-blue);
    transition: width 180ms ease;
  }
  .qa-bar-indeterminate {
    position: absolute;
    inset: 0;
    width: 38%;
    border-radius: var(--radius-pill);
    background: var(--accent-blue);
    animation: qa-slide 1.2s ease-in-out infinite;
  }
  @keyframes qa-slide {
    0% { transform: translateX(-100%); }
    100% { transform: translateX(280%); }
  }
  .qa-err {
    font-size: 12px;
    color: var(--accent-rec);
  }
  .qa-citations {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    padding-top: 6px;
    border-top: 1px solid var(--border-soft);
  }
  .qa-cite-chip {
    display: inline-flex;
    align-items: center;
    gap: 4px;
    height: 26px;
    padding: 0 3px 0 9px;
    border-radius: var(--radius-pill);
    background: var(--bg-inset);
    border: 1px solid var(--border-card);
    transition: border-color 140ms ease, background 140ms ease;
    max-width: 100%;
  }
  .qa-cite-chip:hover {
    border-color: #c7d6f5;
    background: #f5f8ff;
  }
  .qa-cite-chip.is-active,
  .qa-cite-chip.is-playing {
    border-color: var(--accent-blue);
    background: #eef3fe;
  }
  .qa-cite-link {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    border: 0;
    background: transparent;
    padding: 0;
    cursor: pointer;
    min-width: 0;
    line-height: 1;
  }
  .qa-cite-time {
    font-family: var(--font-mono);
    font-size: 11px;
    font-variant-numeric: tabular-nums;
    color: var(--accent-blue);
    white-space: nowrap;
  }
  .qa-cite-spk {
    font-size: 11px;
    color: var(--text-muted);
    white-space: nowrap;
    overflow: hidden;
    text-overflow: ellipsis;
    max-width: 110px;
  }
  .qa-play-btn {
    flex: 0 0 auto;
    width: 20px;
    height: 20px;
    padding: 0;
    border: 0;
    border-radius: 50%;
    background: #e8effc;
    color: var(--accent-blue);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    transition: background 140ms ease, color 140ms ease;
  }
  .qa-play-btn:hover {
    background: #d8e5fc;
  }
  .qa-play-btn.is-playing {
    background: var(--accent-blue);
    color: #ffffff;
  }
  .qa-composer {
    display: flex;
    flex-direction: column;
    gap: 6px;
    padding-top: 8px;
    border-top: 1px solid var(--border-soft);
  }
  .qa-composer textarea {
    width: 100%;
    resize: none;
    font: inherit;
    font-size: 13px;
    line-height: 1.45;
    color: var(--text-primary);
    background: var(--bg-inset);
    border: 1px solid var(--border-card);
    border-radius: var(--radius-inner);
    padding: 7px 10px;
  }
  .qa-composer textarea:focus {
    border-color: var(--accent-blue);
    background: var(--bg-canvas);
  }
  .qa-actions {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .qa-hint {
    font-size: 11px;
    color: var(--text-faint);
  }
  .qa-btn-send,
  .qa-btn-stop,
  .qa-btn-ghost {
    font-size: 12px;
    font-weight: 500;
    border-radius: var(--radius-sm);
    padding: 5px 11px;
    cursor: pointer;
  }
  .qa-btn-send {
    border: 1px solid var(--accent-blue);
    background: var(--accent-blue);
    color: #fff;
  }
  .qa-btn-send:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }
  .qa-btn-stop {
    border: 1px solid var(--accent-rec);
    background: #fff;
    color: var(--accent-rec);
  }
  .qa-btn-ghost {
    border: 1px solid transparent;
    background: transparent;
    color: var(--text-muted);
    padding: 4px 6px;
  }
  .qa-btn-ghost:hover {
    color: var(--text-primary);
  }
</style>
