<script lang="ts">
import { tick } from 'svelte'
import type { SummaryItem } from '../lib/api'
import { baseName, fmtClock, fmtClockShort, pluralSpeakers, pluralUtterances } from '../lib/api'
import { claimAudio, pauseActiveAudio } from '../lib/audio-bus.ts'
import { consumeEscape, pushEscapeLayer } from '../lib/escape-stack.ts'
import { exportDocx, exportSubtitles, printTranscript } from '../lib/export.ts'
import { peopleState } from '../lib/people.svelte.ts'
import { isQueued } from '../lib/queue.svelte.ts'
import { extractMp3 } from '../lib/recordings.svelte.ts'
import { settings } from '../lib/settings.svelte.ts'
import { cancelSummary, sameRecording, summaryState } from '../lib/summary.svelte.ts'
import { createSnippetQueue, type SelectedEvidence } from '../lib/summary-evidence.ts'
import { copyText, toast, toastConfirm } from '../lib/toast.svelte.ts'
import {
  coreModelsProgress,
  downloadingCore,
  emptyHint,
  engine,
  ensureTranscriptMetrics,
  openTranscriptFile,
  pauseCoreDownloads,
  reloadTranscriptMetrics,
  resumeOrStartCoreDownloads,
  startTranscription,
  transcript,
} from '../lib/transcript.svelte.ts'
import { closeTranscript, ui } from '../lib/ui.svelte.ts'
import MetricsPanel from './metrics-panel.svelte'
import QaPanel from './qa-panel.svelte'
import SlimPlayer from './slim-player.svelte'
import SpeakersPane from './speakers-pane.svelte'
import SummaryPanel from './summary-panel.svelte'
import TranscriptDoc from './transcript-doc.svelte'

const initialSpeakersDrawer =
  typeof window !== 'undefined' && window.matchMedia('(max-width: 720px)').matches
const initialPanelDrawer =
  typeof window !== 'undefined' && window.matchMedia('(max-width: 1400px)').matches

let speakersOpen = $state(false)
let summaryTab = $state<'summary' | 'qa' | 'metrics'>('summary')

// v2: старый ключ хранил «скрыто» по умолчанию и не должен отменять новый дефолт.
const SUMMARY_OPEN_KEY = 'mr_summary_open_v2'
const storedSummaryOpen =
  typeof localStorage !== 'undefined' ? localStorage.getItem(SUMMARY_OPEN_KEY) : null

let summaryOpen = $state(
  storedSummaryOpen === null ? !initialPanelDrawer : storedSummaryOpen === 'true',
)

let moreOpen = $state(false)
let moreTrigger = $state<HTMLButtonElement | null>(null)
let summaryBtn = $state<HTMLButtonElement | null>(null)
let summaryPanelEl = $state<HTMLElement | null>(null)
let narrow = $state(false)
let panelDrawer = $state(false)
let summaryAvailable = $derived(
  settings.summaryFeature !== false &&
    transcript.hasText &&
    summaryState.capabilities?.summary_supported !== false &&
    !(
      sameRecording(summaryState.file, ui.currentTranscriptPath) &&
      summaryState.blockReason === 'no_text'
    ),
)
let metricsAvailable = $derived(transcript.hasText)
let rightPanelAvailable = $derived(summaryAvailable || metricsAvailable)
let drawerOpen = $derived(panelDrawer && summaryOpen && rightPanelAvailable)

$effect(() => {
  const query = window.matchMedia('(max-width: 720px)')
  const sync = (): void => {
    narrow = query.matches
  }
  sync()
  query.addEventListener('change', sync)
  return () => query.removeEventListener('change', sync)
})

$effect(() => {
  const query = window.matchMedia('(max-width: 1400px)')
  const sync = (): void => {
    panelDrawer = query.matches
  }
  sync()
  query.addEventListener('change', sync)
  return () => query.removeEventListener('change', sync)
})

$effect(() => {
  if (summaryOpen && panelDrawer) {
    void tick().then(() => summaryPanelEl?.focus())
  }
})

$effect(() => {
  if (!summaryAvailable && metricsAvailable && summaryTab !== 'metrics') {
    summaryTab = 'metrics'
  }
})

$effect(() => {
  if (
    summaryOpen &&
    summaryTab === 'metrics' &&
    !transcript.metrics &&
    !transcript.metricsLoading &&
    !transcript.metricsError
  ) {
    ensureTranscriptMetrics()
  }
})

$effect(() => {
  try {
    localStorage.setItem(SUMMARY_OPEN_KEY, String(summaryOpen))
  } catch {
    /* ignore */
  }
})

$effect(() => {
  summaryState.panelOpen =
    ui.transcriptOpen && summaryOpen && summaryAvailable && summaryTab === 'summary'
  return () => {
    summaryState.panelOpen = false
  }
})

const toggleSpeakers = (): void => {
  speakersOpen = !speakersOpen
}

const toggleSummaryPanel = (): void => {
  summaryOpen = !summaryOpen
}

const closeSummaryPanel = (): void => {
  summaryOpen = false
  void tick().then(() => summaryBtn?.focus({ preventScroll: true }))
}

let videoExpanded = $state(false)
let playbackTime = $state(0)
let playerWrapEl = $state<HTMLElement | null>(null)
let selectedEvidence = $state<SelectedEvidence | null>(null)
let playingEvidenceKey = $state('')
let playingTurn = $state(-1)
let evidenceScrollSeq = 0

const pauseMainMedia = (): void => {
  const media = document.querySelector<HTMLMediaElement>('#transcriptFullMedia')
  if (media && !media.paused) media.pause()
}

const snippetQueue = createSnippetQueue({
  getFile: () => ui.currentTranscriptPath,
  getUtterances: () => transcript.utterances,
  onChange: ({ playingKey, activeTurn }) => {
    playingEvidenceKey = playingKey
    playingTurn = activeTurn
    if (selectedEvidence && selectedEvidence.key === playingKey && activeTurn >= 0) {
      const idx = selectedEvidence.turns.indexOf(activeTurn)
      if (idx >= 0 && idx !== selectedEvidence.cursor) {
        evidenceScrollSeq += 1
        selectedEvidence = {
          ...selectedEvidence,
          cursor: idx,
          scrollSeq: evidenceScrollSeq,
        }
      }
    }
  },
})

const selectEvidence = (
  sectionId: string,
  itemIndex: number,
  item: SummaryItem,
  turns: number[],
): void => {
  const key = `${sectionId}:${itemIndex}`
  evidenceScrollSeq += 1
  selectedEvidence = {
    key,
    sectionId,
    itemIndex,
    text: item.text,
    turns,
    cursor: 0,
    scrollSeq: evidenceScrollSeq,
  }
  if (panelDrawer && summaryOpen) {
    summaryOpen = false
  }
}

const togglePlayEvidence = (
  sectionId: string,
  itemIndex: number,
  item: SummaryItem,
  turns: number[],
): void => {
  const key = `${sectionId}:${itemIndex}`
  if (!selectedEvidence || selectedEvidence.key !== key) {
    evidenceScrollSeq += 1
    selectedEvidence = {
      key,
      sectionId,
      itemIndex,
      text: item.text,
      turns,
      cursor: 0,
      scrollSeq: evidenceScrollSeq,
    }
  }
  snippetQueue.toggle(key, turns, pauseMainMedia)
}

const stepEvidenceCursor = (cursor: number): void => {
  if (!selectedEvidence) return
  evidenceScrollSeq += 1
  selectedEvidence = {
    ...selectedEvidence,
    cursor,
    scrollSeq: evidenceScrollSeq,
  }
}

const toggleBarPlayEvidence = (): void => {
  if (!selectedEvidence) return
  snippetQueue.toggle(selectedEvidence.key, selectedEvidence.turns, pauseMainMedia)
}

const clearEvidence = (): void => {
  selectedEvidence = null
  snippetQueue.stop()
}

const backToSummaryFromEvidence = (): void => {
  summaryTab = 'summary'
  summaryOpen = true
}

let thisRunning = $derived(engine.running && engine.file === ui.currentTranscriptPath)
let otherRunning = $derived(engine.running && engine.file !== ui.currentTranscriptPath)
const coreProgress = $derived(coreModelsProgress())
const coreMissing = $derived(coreProgress.totalCount > 0 && !coreProgress.installed)
const coreDownloading = $derived(coreProgress.anyDownloading || downloadingCore.active)

$effect(() => {
  if (ui.transcriptOpen && ui.currentTranscriptPath) {
    videoExpanded = false
    playbackTime = 0
    speakersOpen = false
    selectedEvidence = null
    snippetQueue.stop()
    const path = ui.currentTranscriptPath
    void openTranscriptFile(path).then(() => {
      if (!ui.transcriptOpen || ui.currentTranscriptPath !== path) return
      speakersOpen = !narrow && hasUnmatchedSpeakers
      if (ui.pendingTurn !== null) {
        const turn = ui.pendingTurn
        ui.pendingTurn = null
        const u = transcript.utterances[turn]
        if (u) {
          selectEvidence('kb', turn, { text: u.text ?? '', role: 'plain', source_turns: [turn] }, [
            turn,
          ])
        }
      }
      if (ui.pendingSeekSec !== null) {
        const target = ui.pendingSeekSec
        ui.pendingSeekSec = null
        seekTo(target)
      }
    })
  }
})

$effect(() => {
  if (!ui.transcriptOpen) {
    selectedEvidence = null
    snippetQueue.stop()
  }
  return () => {
    snippetQueue.stop()
  }
})

$effect(() => {
  const wrap = playerWrapEl
  if (!wrap) return
  const onMainPlay = (e: Event): void => {
    snippetQueue.stop()
    if (e.target instanceof HTMLMediaElement) {
      claimAudio(e.target)
    } else {
      pauseActiveAudio()
    }
  }
  wrap.addEventListener('play', onMainPlay, true)
  return () => {
    wrap.removeEventListener('play', onMainPlay, true)
  }
})

$effect(() => {
  if (
    ui.transcriptOpen &&
    ((summaryState.generating && sameRecording(summaryState.file, ui.currentTranscriptPath)) ||
      (engine.summaryRunning && sameRecording(engine.summaryFile, ui.currentTranscriptPath)))
  ) {
    summaryTab = 'summary'
    summaryOpen = true
  }
})

let hasUnmatchedSpeakers = $derived(
  Boolean(transcript.speakers?.length && transcript.speakers.some((s) => !s.matched)),
)
let allSpeakersMatched = $derived(
  Boolean(transcript.speakers?.length && transcript.speakers.every((s) => s.matched)),
)
const getTranscriptMeta = (): {
  title: string
  source: string
  durStr: string
  speakers: string[]
} => {
  const filename = baseName(ui.currentTranscriptPath) || 'Встреча'
  const lastUtt = transcript.utterances?.[transcript.utterances.length - 1]
  const durStr = lastUtt?.end ? fmtClock(lastUtt.end) : ''

  const speakerMap = new Map<string, { name: string; role?: string }>()
  for (const u of transcript.utterances || []) {
    const name = (u.speaker || 'Спикер').trim()
    if (!name || speakerMap.has(name)) continue
    const person = peopleState.list.find((p) => p.name.toLowerCase() === name.toLowerCase())
    speakerMap.set(name, {
      name,
      role: person?.role?.trim() || undefined,
    })
  }

  const isGeneric = (n: string) => /^(участник|собеседник|спикер)\s*\d*$/i.test(n)
  const identified: string[] = []
  const generic: string[] = []

  for (const [name, info] of speakerMap.entries()) {
    const label = info.role ? `${info.name} (${info.role})` : info.name
    if (info.role || !isGeneric(name)) {
      identified.push(label)
    } else {
      generic.push(label)
    }
  }

  return {
    title: filename,
    source: filename,
    durStr,
    speakers: [...identified, ...generic],
  }
}

let transcriptMeta = $derived(getTranscriptMeta())

const buildFullTranscriptMarkdown = (): string => {
  if (!transcript.utterances || transcript.utterances.length === 0) {
    return transcript.markdown?.trim() || ''
  }

  const meta = transcriptMeta
  const lines: string[] = []
  lines.push(`# Расшифровка встречи: ${meta.title}`)
  lines.push('')
  lines.push(`**Источник:** \`${meta.source}\`${meta.durStr ? ` (${meta.durStr})` : ''}`)
  if (meta.speakers.length > 0) {
    lines.push(`**Спикеры:** ${meta.speakers.join(', ')}`)
  }
  lines.push('')
  lines.push('---')
  lines.push('')

  for (const u of transcript.utterances) {
    const time = fmtClockShort(u.start)
    const speaker = u.speaker || 'Спикер'
    const text = (u.text || '').trim()
    lines.push(`**[${time}] ${speaker}:** ${text}`)
    lines.push('')
  }

  return lines.join('\n').trim()
}

const closeMore = (refocus = false): void => {
  moreOpen = false
  if (refocus) moreTrigger?.focus()
}

const onMoreFocusOut = (event: FocusEvent): void => {
  const next = event.relatedTarget instanceof Node ? event.relatedTarget : null
  if (next && event.currentTarget instanceof HTMLElement && event.currentTarget.contains(next))
    return
  moreOpen = false
}

const copyAll = async (): Promise<void> => {
  const txt = buildFullTranscriptMarkdown()
  if (!txt.trim()) {
    toast('Нечего копировать: текст пуст')
    return
  }
  if (await copyText(txt)) toast('Текст скопирован')
  else toast('Не удалось скопировать', 'error')
}

let cancelPendingSeek: (() => void) | null = null

const seekTo = (sec: number): void => {
  snippetQueue.stop()
  cancelPendingSeek?.()
  cancelPendingSeek = null
  const media = document.querySelector<HTMLMediaElement>('#transcriptFullMedia')
  if (!media || !Number.isFinite(sec)) return
  const target = Math.max(0, sec)
  const apply = (): void => {
    media.currentTime = target
    if (media.paused) {
      void media.play().catch(() => {})
    }
  }
  // В WebKitGTK длительность MP3 может стать > 0 чуть позже loadedmetadata;
  // ранний seek без этого сбрасывается браузером в ноль.
  if (Number.isFinite(media.duration) && media.duration > 0) {
    apply()
    return
  }
  const onReady = (): void => {
    if (!Number.isFinite(media.duration) || media.duration <= 0) return
    cancelPendingSeek?.()
    cancelPendingSeek = null
    apply()
  }
  media.addEventListener('durationchange', onReady)
  media.addEventListener('loadedmetadata', onReady)
  cancelPendingSeek = () => {
    media.removeEventListener('durationchange', onReady)
    media.removeEventListener('loadedmetadata', onReady)
  }
}

const requestTranscription = (): void => {
  const path = ui.currentTranscriptPath
  if (summaryState.generating && summaryState.file === path) {
    toastConfirm(
      'Идёт сборка итогов. Начать расшифровку заново? Итоги будут остановлены.',
      'Начать',
      () => {
        void cancelSummary()
        void startTranscription(path)
      },
    )
    return
  }
  void startTranscription(path)
}

const goBack = (): void => {
  selectedEvidence = null
  snippetQueue.stop()
  cancelPendingSeek?.()
  cancelPendingSeek = null
  document
    .querySelectorAll<HTMLMediaElement>('.transcript-page audio, .transcript-page video')
    .forEach((m) => {
      m.pause()
    })
  closeTranscript()
}

$effect(() => pushEscapeLayer(goBack))

$effect(() => {
  if (!moreOpen) return
  return pushEscapeLayer(() => closeMore(true))
})

$effect(() => {
  if (!drawerOpen) return
  return pushEscapeLayer(closeSummaryPanel)
})

$effect(() => {
  if (!(narrow && speakersOpen)) return
  return pushEscapeLayer(() => {
    speakersOpen = false
  })
})

const onWindowKey = (e: KeyboardEvent): void => {
  if (!ui.transcriptOpen) return
  if (e.key === 'Tab' && panelDrawer) {
    const root = summaryOpen ? summaryPanelEl : null
    if (root) {
      const nodes = root.querySelectorAll<HTMLElement>(
        'button, [href], input, select, textarea, summary, audio[controls], [contenteditable="true"], [tabindex]:not([tabindex="-1"])',
      )
      if (nodes.length === 0) {
        e.preventDefault()
        root.focus()
      } else {
        const first = nodes[0]
        const last = nodes[nodes.length - 1]
        if (e.shiftKey && (document.activeElement === first || document.activeElement === root)) {
          e.preventDefault()
          last.focus()
        } else if (!e.shiftKey && document.activeElement === last) {
          e.preventDefault()
          first.focus()
        }
      }
      return
    }
  }
  if (e.key === 'Escape') {
    consumeEscape(e)
  }
}
</script>

<svelte:window onkeydown={onWindowKey} />

<div class="page transcript-page">
  <header class="transcript-page-header" inert={drawerOpen}>
    <div class="transcript-header-top">
      <h1 class="transcript-page-title" title={ui.currentTranscriptPath}>
        {baseName(ui.currentTranscriptPath)}
      </h1>
      <button
        class="btn-close-page"
        onclick={goBack}
        title="Закрыть расшифровку (Esc)"
        aria-label="Закрыть расшифровку"
      >
        ✕
      </button>
    </div>

    <div class="transcript-sub-actions">
      <div class="transcript-chips">
        <span class="meta-badge">{ui.currentTranscriptIsVideo ? 'Видео' : 'Аудио'}</span>
        {#if transcript.utterances?.length}
          <span class="meta-item">{transcript.utterances.length} {pluralUtterances(transcript.utterances.length)}</span>
        {/if}
        {#if transcript.speakers?.length}
          <span class="meta-item">{transcript.speakers.length} {pluralSpeakers(transcript.speakers.length)}</span>
        {/if}
      </div>

      <div class="transcript-btns">
        {#if transcript.speakers?.length}
          <button
            class="btn-secondary btn-sm btn-speakers-toggle {speakersOpen ? 'active' : ''}"
            aria-label="Спикеры встречи"
            aria-expanded={speakersOpen}
            aria-controls="speakers-panel"
            title={speakersOpen
              ? 'Скрыть панель спикеров'
              : (hasUnmatchedSpeakers
                ? 'Показать спикеров (есть нераспознанные голоса)'
                : 'Показать панель спикеров')}
            onclick={toggleSpeakers}
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M17 21v-2a4 4 0 0 0-4-4H5a4 4 0 0 0-4 4v2"></path>
              <circle cx="9" cy="7" r="4"></circle>
              <path d="M23 21v-2a4 4 0 0 0-3-3.87"></path>
              <path d="M16 3.13a4 4 0 0 1 0 7.75"></path>
            </svg>
            <span>Спикеры{#if transcript.speakers.length > 0}&nbsp;· {transcript.speakers.length}{/if}</span>
            {#if hasUnmatchedSpeakers}
              <span class="spk-notify-dot warn" aria-hidden="true" title="Есть нераспознанные спикеры"></span>
            {:else if allSpeakersMatched}
              <span class="spk-notify-dot ok" aria-hidden="true" title="Все спикеры распознаны"></span>
            {/if}
          </button>
        {/if}

        {#if rightPanelAvailable}
          <button
            class="btn-secondary btn-sm btn-summary-toggle {summaryOpen ? 'active' : ''}"
            aria-label={summaryAvailable ? 'Панель ИИ и аналитики' : 'Аналитика встречи'}
            aria-expanded={summaryOpen}
            aria-controls="summary-panel"
            title={summaryOpen
              ? 'Скрыть панель анализа'
              : summaryAvailable
                ? 'Показать итоги, диалог и аналитику'
                : 'Показать аналитику встречи'}
            bind:this={summaryBtn}
            onclick={toggleSummaryPanel}
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M12 3l1.9 5.1L19 10l-5.1 1.9L12 17l-1.9-5.1L5 10l5.1-1.9L12 3z"></path>
            </svg>
            <span>{summaryAvailable ? 'ИИ' : 'Аналитика'}</span>
            {#if summaryState.generating || transcript.metricsLoading}
              <span class="spk-notify-dot warn" aria-hidden="true" title="Идёт обработка"></span>
            {:else if summaryState.record}
              <span class="spk-notify-dot ok" aria-hidden="true" title="Итоги сформированы"></span>
            {/if}
          </button>
        {/if}

        <button
          class="btn-primary btn-sm btn-transcribe-header"
          disabled={isQueued(ui.currentTranscriptPath) || thisRunning}
          title={thisRunning
            ? 'Идёт расшифровка этой записи'
            : otherRunning
              ? (isQueued(ui.currentTranscriptPath)
                ? 'Запись уже в очереди'
                : `Сейчас расшифровывается «${baseName(engine.file)}». Нажмите, чтобы поставить в очередь`)
              : transcript.hasText
                ? 'Текст будет распознан заново и заменит текущий'
                : ''}
          onclick={requestTranscription}
        >
          <span class="btn-text-full">
            {thisRunning
              ? 'Идёт расшифровка'
              : isQueued(ui.currentTranscriptPath)
                ? 'В очереди'
                : otherRunning
                  ? 'Поставить в очередь'
                  : transcript.hasText
                    ? 'Повторить расшифровку'
                    : 'Запустить расшифровку'}
          </span>
          <span class="btn-text-short">
            {thisRunning
              ? 'Расшифровка'
              : isQueued(ui.currentTranscriptPath)
                ? 'В очереди'
                : otherRunning
                  ? 'В очередь'
                  : 'Расшифровать'}
          </span>
        </button>

        <div class="export-menu" onfocusout={onMoreFocusOut}>
          <button
            bind:this={moreTrigger}
            type="button"
            class="btn-secondary btn-sm more-menu-trigger"
            aria-label="Дополнительные действия"
            aria-expanded={moreOpen}
            aria-controls="transcript-more-menu"
            title="Копировать, экспорт и другие действия"
            onclick={() => (moreOpen = !moreOpen)}
          >
            <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <circle cx="12" cy="12" r="1"></circle>
              <circle cx="19" cy="12" r="1"></circle>
              <circle cx="5" cy="12" r="1"></circle>
            </svg>
          </button>
          {#if moreOpen}
            <button
              type="button"
              class="speaker-popover-backdrop"
              aria-label="Закрыть меню действий"
              onclick={() => closeMore()}
            ></button>
            <div
              id="transcript-more-menu"
              class="speaker-select-popover export-popover"
              role="group"
              aria-label="Дополнительные действия"
            >
              <button
                type="button"
                class="speaker-select-item"
                onclick={() => {
                  closeMore()
                  void copyAll()
                }}
              >
                <span class="speaker-select-item-left"><span class="speaker-select-item-name">Копировать текст</span></span>
                <span class="speaker-select-item-sub">MD</span>
              </button>
              {#if transcript.extractVisible}
                <button
                  type="button"
                  class="speaker-select-item"
                  onclick={() => {
                    closeMore()
                    void extractMp3(ui.currentTranscriptPath)
                  }}
                >
                  <span class="speaker-select-item-left"><span class="speaker-select-item-name">Извлечь MP3</span></span>
                  <span class="speaker-select-item-sub">Аудио</span>
                </button>
              {/if}
              <div class="speaker-select-section-title">Экспорт</div>
              <button
                type="button"
                class="speaker-select-item"
                disabled={!transcript.utterances.length}
                onclick={() => {
                  closeMore()
                  void exportDocx(baseName(ui.currentTranscriptPath), transcript.utterances, transcriptMeta)
                }}
              >
                <span class="speaker-select-item-left"><span class="speaker-select-item-name">DOCX</span></span>
                <span class="speaker-select-item-sub">Word</span>
              </button>
              <button
                type="button"
                class="speaker-select-item"
                disabled={!transcript.utterances.length}
                onclick={() => {
                  closeMore()
                  void exportSubtitles(baseName(ui.currentTranscriptPath), transcript.utterances, 'srt')
                }}
              >
                <span class="speaker-select-item-left"><span class="speaker-select-item-name">SRT</span></span>
                <span class="speaker-select-item-sub">SubRip</span>
              </button>
              <button
                type="button"
                class="speaker-select-item"
                disabled={!transcript.utterances.length}
                onclick={() => {
                  closeMore()
                  void exportSubtitles(baseName(ui.currentTranscriptPath), transcript.utterances, 'vtt')
                }}
              >
                <span class="speaker-select-item-left"><span class="speaker-select-item-name">VTT</span></span>
                <span class="speaker-select-item-sub">WebVTT</span>
              </button>
              <button
                type="button"
                class="speaker-select-item"
                onclick={() => {
                  closeMore()
                  printTranscript()
                }}
              >
                <span class="speaker-select-item-left"><span class="speaker-select-item-name">PDF</span></span>
                <span class="speaker-select-item-sub">Печать</span>
              </button>
            </div>
          {/if}
        </div>
      </div>
    </div>

    <div class="transcript-sub-player {videoExpanded ? 'is-expanded' : ''}" bind:this={playerWrapEl}>
      {#if ui.currentTranscriptIsVideo}
        <div class="video-player-container">
          <!-- svelte-ignore a11y_media_has_caption -->
          <video
            controls
            preload="metadata"
            id="transcriptFullMedia"
            src={`/audio/${encodeURIComponent(baseName(ui.currentTranscriptPath))}`}
            aria-label={`Смотреть ${baseName(ui.currentTranscriptPath)}`}
            ontimeupdate={(e) => (playbackTime = e.currentTarget.currentTime)}
            onseeked={(e) => (playbackTime = e.currentTarget.currentTime)}
          ></video>
          <button
            type="button"
            class="btn-video-expand"
            onclick={() => (videoExpanded = !videoExpanded)}
            title={videoExpanded ? 'Свернуть видео' : 'Развернуть видео для просмотра слайдов'}
          >
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              {#if videoExpanded}
                <polyline points="4 14 10 14 10 20"></polyline>
                <polyline points="20 10 14 10 14 4"></polyline>
                <line x1="14" y1="10" x2="21" y2="3"></line>
                <line x1="3" y1="21" x2="10" y2="14"></line>
              {:else}
                <polyline points="15 3 21 3 21 9"></polyline>
                <polyline points="9 21 3 21 3 15"></polyline>
                <line x1="21" y1="3" x2="14" y2="10"></line>
                <line x1="3" y1="21" x2="10" y2="14"></line>
              {/if}
            </svg>
            <span>{videoExpanded ? 'Компактно' : 'Слайды'}</span>
          </button>
        </div>
      {:else}
        <SlimPlayer
          src={`/audio/${encodeURIComponent(baseName(ui.currentTranscriptPath))}`}
          isVideo={false}
          fileName={baseName(ui.currentTranscriptPath)}
          mediaId="transcriptFullMedia"
          ontime={(sec) => (playbackTime = sec)}
        />
      {/if}
    </div>
  </header>

  {#if engine.running}
    <div class="transcript-progress" aria-live="polite">
      <div class="transcript-progress-head">
        <span class="transcript-progress-title">
          {otherRunning ? 'Движок занят другой записью' : 'Идёт расшифровка'} · {engine.pct}%
        </span>
        {#if engine.file}
          <span class="transcript-progress-file" title={engine.file}>{baseName(engine.file)}</span>
        {/if}
      </div>
      <div class="help-text">
        {#if otherRunning}
          Дождитесь окончания «{baseName(engine.file)}». {engine.msg}
        {:else}
          {engine.msg}
        {/if}
      </div>
      <div class="vu-track progress-track" role="progressbar" aria-label="Прогресс расшифровки">
        <div class="vu-bar" style={`width: ${engine.pct}%`}></div>
      </div>
    </div>
  {/if}

  {#if transcript.loadError}
    <div class="transcript-empty">
      <div class="transcript-empty-title">Не получилось загрузить</div>
      <div class="help-text">{transcript.loadError}</div>
    </div>
  {:else if transcript.loading}
    <div class="transcript-empty">
      <div class="transcript-empty-title">Загружаю расшифровку…</div>
    </div>
  {:else if !transcript.hasText && !thisRunning}
    <div class="transcript-empty">
      <div class="transcript-empty-title">Здесь пока пусто</div>
      {#if otherRunning}
        <div class="help-text">
          {#if isQueued(ui.currentTranscriptPath)}
            Запись уже ожидает очереди расшифровки (после «{baseName(engine.file)}»).
          {:else}
            Сейчас расшифровывается «{baseName(engine.file)}». Можно поставить эту запись в очередь.
          {/if}
        </div>
      {:else}
        <div class="help-text">{emptyHint()}</div>
      {/if}
      <div class="row-start">
        {#if !otherRunning && coreMissing}
          {#if coreDownloading}
            <button class="btn-primary" disabled>
              Загрузка моделей {coreProgress.pct}%…
            </button>
            <button class="btn-secondary" onclick={() => void pauseCoreDownloads('user')}>
              Пауза
            </button>
          {:else}
            <button
              class="btn-primary"
              onclick={() =>
                void resumeOrStartCoreDownloads({ transcribeFile: ui.currentTranscriptPath })}
            >
              Скачать модели (~{coreProgress.leftMb} МБ) и расшифровать
            </button>
          {/if}
        {:else}
          <button
            class="btn-primary"
            disabled={isQueued(ui.currentTranscriptPath)}
            onclick={requestTranscription}
          >
            {isQueued(ui.currentTranscriptPath)
              ? 'В очереди'
              : otherRunning
                ? 'Поставить в очередь'
                : 'Запустить расшифровку'}
          </button>
        {/if}
      </div>
    </div>
  {:else}
    <div
      class="transcript-grid {speakersOpen ? 'sidebar-open' : ''} {summaryOpen && rightPanelAvailable ? 'summary-open' : ''}"
    >
      {#if narrow && speakersOpen}
        <!-- svelte-ignore a11y_click_events_have_key_events -->
        <div
          class="speakers-drawer-overlay"
          role="presentation"
          onclick={() => (speakersOpen = false)}
        ></div>
      {/if}
      {#if panelDrawer && summaryOpen && rightPanelAvailable}
        <!-- svelte-ignore a11y_click_events_have_key_events -->
        <div
          class="speakers-drawer-overlay summary-drawer-overlay"
          role="presentation"
          onclick={closeSummaryPanel}
        ></div>
      {/if}

      <div
        id="speakers-panel"
        class="transcript-speakers-wrap {speakersOpen ? 'open' : ''}"
        inert={!speakersOpen || drawerOpen}
      >
        <div class="speakers-drawer-top">
          <span class="card-title">Спикеры{#if transcript.speakers.length > 0}&nbsp;· {transcript.speakers.length}{/if}</span>
          <button
            class="btn-close-page"
            aria-label="Скрыть панель спикеров"
            title="Скрыть панель спикеров"
            onclick={() => (speakersOpen = false)}
          >
            ✕
          </button>
        </div>
        <SpeakersPane
          speakers={transcript.speakers}
          metrics={transcript.metrics}
          onseek={seekTo}
        />
      </div>

      <TranscriptDoc
        utterances={transcript.utterances}
        markdown={transcript.markdown}
        file={ui.currentTranscriptPath}
        speakers={transcript.speakers}
        {speakersOpen}
        metrics={transcript.metrics}
        currentTime={playbackTime}
        inert={drawerOpen}
        {selectedEvidence}
        {playingTurn}
        isPlayingEvidence={Boolean(selectedEvidence && playingEvidenceKey === selectedEvidence.key)}
        showBackToSummary={panelDrawer && !summaryOpen}
        meta={transcriptMeta}
        onseek={seekTo}
        onopenspeakers={() => (speakersOpen = true)}
        onbacktosummary={backToSummaryFromEvidence}
        onevidencecursor={stepEvidenceCursor}
        ontoggleplayevidence={toggleBarPlayEvidence}
        onclearevidence={clearEvidence}
      />

      {#if rightPanelAvailable}
        <div
          id="summary-panel"
          class="transcript-summary-wrap {summaryOpen ? 'open drawer-open' : ''}"
          inert={!summaryOpen}
          role={panelDrawer && summaryOpen ? 'dialog' : 'region'}
          aria-modal={panelDrawer && summaryOpen ? 'true' : undefined}
          aria-label="Панель анализа"
          tabindex="-1"
          bind:this={summaryPanelEl}
        >
          <div class="summary-drawer-top">
            <div class="summary-panel-tabs" role="tablist" aria-label="Режим панели анализа">
              {#if summaryAvailable}
                <button
                  type="button"
                  role="tab"
                  aria-selected={summaryTab === 'summary'}
                  class="summary-panel-tab {summaryTab === 'summary' ? 'active' : ''}"
                  onclick={() => (summaryTab = 'summary')}
                >
                  Итоги
                </button>
                <button
                  type="button"
                  role="tab"
                  aria-selected={summaryTab === 'qa'}
                  class="summary-panel-tab {summaryTab === 'qa' ? 'active' : ''}"
                  onclick={() => (summaryTab = 'qa')}
                >
                  Диалог
                </button>
              {/if}
              {#if metricsAvailable}
                <button
                  type="button"
                  role="tab"
                  aria-selected={summaryTab === 'metrics'}
                  class="summary-panel-tab {summaryTab === 'metrics' ? 'active' : ''}"
                  onclick={() => (summaryTab = 'metrics')}
                >
                  Аналитика
                </button>
              {/if}
            </div>
            <button
              class="btn-close-page"
              aria-label="Скрыть панель анализа"
              title="Скрыть панель анализа"
              onclick={closeSummaryPanel}
            >
              ✕
            </button>
          </div>
          {#if summaryTab === 'summary' && summaryAvailable}
            <SummaryPanel
              file={ui.currentTranscriptPath}
              transcriptMarkdown={buildFullTranscriptMarkdown}
              utterances={transcript.utterances}
              activeEvidenceKey={selectedEvidence?.key ?? ''}
              {playingEvidenceKey}
              onselectevidence={selectEvidence}
              ontoggleplay={togglePlayEvidence}
            />
          {:else if summaryTab === 'qa' && summaryAvailable}
            <QaPanel
              file={ui.currentTranscriptPath}
              utterances={transcript.utterances}
              activeEvidenceKey={selectedEvidence?.key ?? ''}
              {playingEvidenceKey}
              onselectevidence={selectEvidence}
              ontoggleplay={togglePlayEvidence}
            />
          {:else if metricsAvailable}
            <MetricsPanel
              metrics={transcript.metrics}
              loading={transcript.metricsLoading}
              error={transcript.metricsError}
              onseek={seekTo}
              onretry={ensureTranscriptMetrics}
              onreload={reloadTranscriptMetrics}
            />
          {/if}
        </div>
      {/if}
    </div>
  {/if}
</div>

<style>
  .export-menu {
    position: relative;
    display: inline-flex;
  }
  .more-menu-trigger {
    width: 32px;
    height: 30px;
    padding: 0;
    justify-content: center;
  }
  .export-popover {
    position: absolute;
    top: calc(100% + 4px);
    right: 0;
    left: auto;
    width: 230px;
    min-width: 0;
    max-width: calc(100vw - 16px);
    max-height: none;
  }
  .export-popover .speaker-select-item:disabled {
    opacity: 0.5;
    cursor: default;
    background: transparent;
  }
  .summary-panel-tabs {
    display: inline-flex;
    align-items: center;
    gap: 14px;
  }
  .summary-panel-tab {
    border: none;
    border-bottom: 2px solid transparent;
    background: transparent;
    padding: 4px 0;
    font-size: 13px;
    font-weight: 500;
    color: var(--text-muted);
    cursor: pointer;
    transition: color 0.15s ease, border-color 0.15s ease;
  }
  .summary-panel-tab:hover {
    color: var(--text-primary);
  }
  .summary-panel-tab:focus-visible {
    outline: 2px solid var(--accent-blue);
    outline-offset: 1px;
  }
  .summary-panel-tab.active {
    color: var(--text-primary);
    font-weight: 600;
    border-bottom-color: var(--text-primary);
  }
</style>
