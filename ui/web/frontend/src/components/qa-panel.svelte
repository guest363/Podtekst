<script lang="ts">
import { tick } from 'svelte'
import type { SummaryItem, Utterance } from '../lib/api'
import { fmtClockShort } from '../lib/api'
import { renderMarkdown } from '../lib/markdown'
import { askQa, clearQa, loadQaForFile, qaState, stopQa } from '../lib/qa.svelte.ts'
import { summaryState } from '../lib/summary.svelte.ts'
import { copyText } from '../lib/toast.svelte.ts'
import { engine } from '../lib/transcript.svelte.ts'
import Notice from './notice.svelte'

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

const DEFAULT_PROMPTS = [
  'Какие решения приняли на встрече?',
  'Какие задачи и сроки назвали?',
  'Какие вопросы остались открытыми?',
]

const PRESET_PROMPTS: Record<string, readonly string[]> = {
  scrum: [
    'Что уже сделано с прошлого стендапа?',
    'Какие блокеры и риски назвали?',
    'Какие задачи и сроки взяли в работу?',
  ],
  legal: [
    'В чём позиции и доводы каждой стороны?',
    'Какие статьи, акты и даты упоминались?',
    'Какие следующие шаги и сроки назвали?',
  ],
  lecture: [
    'Какая главная тема и ключевые тезисы?',
    'Какие термины и определения дал лектор?',
    'Какие примеры и выводы стоит запомнить?',
  ],
  psychology: [
    'Какие основные темы и запросы звучали?',
    'Какие наблюдения и гипотезы озвучили?',
    'О чём договорились к следующей сессии?',
  ],
  personal: [
    'Какие главные мысли и выводы в записи?',
    'Какие решения приняты для себя?',
    'Какие шаги и сроки намечены?',
  ],
  spin: [
    'Какие проблемы и потери назвал клиент?',
    'Какую выгоду и результат он ожидает?',
    'О каких следующих шагах договорились?',
  ],
  star: [
    'Какая была ситуация и задача у кандидата?',
    'Каков личный вклад кандидата в кейсе?',
    'Какие измеримые результаты он назвал?',
  ],
  soap: [
    'Какие жалобы и симптомы были названы?',
    'Какие замеры и наблюдения озвучили?',
    'Какой план и рекомендации согласовали?',
  ],
}

const quickPrompts = $derived.by(() => {
  const presetId = summaryState.classification?.preset_id
  return (presetId && PRESET_PROMPTS[presetId]) || DEFAULT_PROMPTS
})

let draft = $state('')
let feedEl = $state<HTMLElement | null>(null)
let stickToBottom = $state(true)

const onFeedScroll = (): void => {
  const feed = feedEl
  if (!feed) return
  stickToBottom = feed.scrollHeight - feed.scrollTop - feed.clientHeight < 40
}
let copiedId = $state<number | null>(null)
let copiedTimer: ReturnType<typeof setTimeout> | null = null

$effect(() => {
  if (file) {
    copiedId = null
    stickToBottom = true
    loadQaForFile(file)
  }
  return () => {
    if (copiedTimer !== null) {
      clearTimeout(copiedTimer)
      copiedTimer = null
    }
  }
})

$effect(() => {
  const count = qaState.items.length
  const last = qaState.items[count - 1]
  // Зависимость от длины ответа и ошибки: прокручиваем на каждый токен и при ошибке.
  void last?.answer.length
  void last?.error
  if (count === 0 || !stickToBottom) return
  void tick().then(() => {
    if (feedEl && stickToBottom) feedEl.scrollTop = feedEl.scrollHeight
  })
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
  if (modelMissing)
    return 'Для диалога нужна локальная модель итогов. Установите её во вкладке «Модели».'
  if (summaryState.blockReason === 'runtime_missing') return 'Локальный движок ИИ не найден.'
  if (summaryState.blockReason === 'low_memory')
    return 'Недостаточно свободной памяти для запуска модели.'
  if (summaryState.blockReason === 'recording')
    return 'Идёт запись. Диалог доступен после её окончания.'
  if (summaryState.blockReason === 'transcribing' || engine.running) {
    return 'Идёт расшифровка. Диалог доступен после её окончания.'
  }
  if (summaryState.blockReason === 'busy_summary' || summaryState.phase === 'generating') {
    return 'Сейчас собираются итоги. Дождитесь завершения.'
  }
  return ''
})

const citationOnlyLine = (line: string): boolean => {
  const m = line.match(/^(?:Опорные реплики|Источники|Реплики|References|Sources):(.*)$/i)
  if (!m) return false
  return (
    m[1].replace(/[[(]#\d+(?:[\s,;–—-]*#?\d+)*[\])]/g, '').replace(/[\s.,;:!?()[\]–—-]+/g, '') ===
    ''
  )
}

const displayAnswer = (raw: string): string =>
  raw
    .split('\n')
    .filter((line) => !citationOnlyLine(line.trim()))
    .join('\n')
    .replace(/\s*[[(]#\d+(?:[\s,;–—-]*#?\d+)*[\])]/g, '')
    .replace(/\s+([.,;:!?])/g, '$1')
    .trim()

const citationTime = (turnIdx: number): string => {
  const u = utterances[turnIdx]
  return u ? fmtClockShort(u.start) : `#${turnIdx}`
}

const citationSpeaker = (turnIdx: number): string => utterances[turnIdx]?.speaker?.trim() || ''

const makeEvidenceItem = (text: string, turnIdx: number): SummaryItem => ({
  text,
  role: 'plain',
  source_turns: [turnIdx],
})

const selectTurn = (msgId: number, turnIdx: number, text: string): void => {
  onselectevidence?.(`qa-${msgId}`, turnIdx, makeEvidenceItem(text, turnIdx), [turnIdx])
}

const playTurn = (msgId: number, turnIdx: number, text: string): void => {
  ontoggleplay?.(`qa-${msgId}`, turnIdx, makeEvidenceItem(text, turnIdx), [turnIdx])
}

const copyAnswer = async (id: number, text: string): Promise<void> => {
  if (!(await copyText(text))) return
  copiedId = id
  if (copiedTimer !== null) clearTimeout(copiedTimer)
  copiedTimer = setTimeout(() => {
    if (copiedId === id) copiedId = null
    copiedTimer = null
  }, 1800)
}

const submit = (question = draft): void => {
  const q = question.trim()
  if (!q || disabled || qaState.streaming) return
  draft = ''
  stickToBottom = true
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
    <Notice tone="warn">{blockNotice}</Notice>
  {/if}

  <div class="qa-feed" bind:this={feedEl} onscroll={onFeedScroll}>
    {#if qaState.items.length === 0}
      <div class="qa-empty">
        <p class="qa-empty-title">Спросите по этой встрече</p>
        <p class="qa-empty-sub">
          Ответ строится локально по расшифровке со ссылками на реплики и таймкоды.
        </p>
        <div class="qa-chips">
          {#each quickPrompts as prompt}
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
        {const visibleText = $derived(displayAnswer(item.answer))}
        {const canCopy = $derived(!item.streaming && Boolean(visibleText))}
        <div class="qa-turn">
          <div class="qa-q">{item.question}</div>
          <div class="qa-a">
            {#if item.mode || canCopy}
              <div class="qa-a-head">
                {#if item.mode}
                  <div class="qa-meta">
                    {item.mode === 'full'
                      ? 'Контекст: вся встреча'
                      : `Отобрано фрагментов: ${item.turnsConsidered ?? 0}`}
                  </div>
                {/if}
                {#if canCopy}
                  <button
                    type="button"
                    class="qa-copy-btn {copiedId === item.id ? 'is-copied' : ''}"
                    title="Копировать ответ в буфер"
                    onclick={() => void copyAnswer(item.id, visibleText)}
                  >
                    {copiedId === item.id ? 'Скопировано' : 'Копировать'}
                  </button>
                {/if}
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
                  {const key = $derived(`qa-${item.id}:${turnIdx}`)}
                  {const isActive = $derived(activeEvidenceKey === key)}
                  {const isPlaying = $derived(playingEvidenceKey === key)}
                  {const speaker = $derived(citationSpeaker(turnIdx))}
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
      aria-label="Вопрос по расшифровке"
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
    font: inherit;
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
  .qa-a-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    min-height: 22px;
  }
  .qa-meta {
    font-size: 11px;
    color: var(--text-faint);
  }
  .qa-copy-btn {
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
  .qa-copy-btn:hover {
    background: var(--bg-inset);
    border-color: #cbd5e1;
    color: var(--text-primary);
  }
  .qa-copy-btn:focus-visible {
    outline: 2px solid var(--accent-blue);
    outline-offset: 1px;
  }
  .qa-copy-btn.is-copied {
    color: var(--accent-ok);
    background: var(--accent-ok-bg);
    border-color: #b7e3d1;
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
  .qa-text :global(a) {
    color: var(--accent-blue);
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
    background: var(--evidence-bg);
  }
  .qa-cite-chip.is-active,
  .qa-cite-chip.is-playing {
    border-color: var(--accent-blue);
    background: var(--evidence-active-bg);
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
    background: var(--accent-blue-soft);
    color: var(--accent-blue);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    transition: background 140ms ease, color 140ms ease;
  }
  .qa-play-btn:hover {
    background: var(--accent-blue-soft-hover);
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
    font: inherit;
    font-size: 12px;
    font-weight: 500;
    border-radius: var(--radius-sm);
    padding: 5px 11px;
    cursor: pointer;
    transition: background 140ms ease, border-color 140ms ease, color 140ms ease;
  }
  .qa-btn-send {
    border: 1px solid var(--accent-blue);
    border-radius: var(--radius-pill);
    background: var(--accent-blue);
    color: #fff;
  }
  .qa-btn-send:hover:not(:disabled) {
    background: #1d46a8;
    border-color: #1d46a8;
  }
  .qa-btn-send:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }
  .qa-btn-stop {
    border: 1px solid var(--accent-rec);
    border-radius: var(--radius-pill);
    background: var(--bg-elevated);
    color: var(--accent-rec);
  }
  .qa-btn-stop:hover {
    background: var(--accent-rec-bg);
    border-color: var(--accent-rec-hover);
    color: var(--accent-rec-hover);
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
  .qa-chip:focus-visible,
  .qa-cite-link:focus-visible,
  .qa-play-btn:focus-visible,
  .qa-btn-send:focus-visible,
  .qa-btn-stop:focus-visible,
  .qa-btn-ghost:focus-visible {
    outline: 2px solid var(--accent-blue);
    outline-offset: 1px;
  }
</style>
