<script lang="ts">
import { onMount } from 'svelte'
import CrashBanner from './components/crash-banner.svelte'
import Dictionary from './components/dictionary.svelte'
import DonateModal from './components/donate-modal.svelte'
import KbTab from './components/kb-tab.svelte'
import ModelsTab from './components/models-tab.svelte'
import People from './components/people.svelte'
import QueueHub from './components/queue-hub.svelte'
import RecordingDeck from './components/recording-deck.svelte'
import Recordings from './components/recordings.svelte'
import SystemSettingsTab from './components/system-settings-tab.svelte'
import Templates from './components/templates.svelte'
import Toasts from './components/toasts.svelte'
import TranscriptPage from './components/transcript-page.svelte'
import UpdateModal from './components/update-modal.svelte'
import type { OkResponse } from './lib/api'
import { isCoreModel, readJsonSafe, remainingMb } from './lib/api'
import { errText, readLocal } from './lib/guards.ts'
import { loadPeople, peopleState } from './lib/people.svelte.ts'
import { loadQueue, queueState } from './lib/queue.svelte.ts'
import { loadRecordings, recordings } from './lib/recordings.svelte.ts'
import {
  clearAutoDetectPrompt,
  dismissAutoDetectPrompt,
  loadAutoDetect,
  loadAutoTranscribe,
  loadHotwords,
  loadModels,
  loadRecordMode,
  loadSummaryFeature,
  loadVoicePacks,
  refreshAutoDetectStatus,
  settings,
} from './lib/settings.svelte.ts'
import { loadSummaryPresets, summaryState } from './lib/summary.svelte.ts'
import { loadSupportInfo } from './lib/support.svelte.ts'
import { loadSystem, runChecks, system } from './lib/system.svelte.ts'
import { toast } from './lib/toast.svelte.ts'
import {
  downloadAllCoreModels,
  downloadingCore,
  engine,
  openTranscriptFile,
  syncEngineFromStatus,
} from './lib/transcript.svelte.ts'
import { initRouting, on, openTranscript, selectTab, ui } from './lib/ui.svelte.ts'
import { checkUpdate, dismissUpdate, openUpdateModal, update } from './lib/update.svelte.ts'

let introOpen = $state(false)
let introStep = $state<1 | 2 | 3>(1)
let startingFromPrompt = $state(false)

type RecordStartResponse = OkResponse & {
  mic_muted?: boolean
  sys_error?: string
}

const startRecordingFromPrompt = async (): Promise<void> => {
  if (startingFromPrompt) return
  startingFromPrompt = true
  try {
    const r = await fetch('/api/record/start', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ mode: settings.recordMode, screen: false }),
    })
    const d = await readJsonSafe<RecordStartResponse>(r)
    if (d.ok || d.error === 'Запись уже идёт') {
      clearAutoDetectPrompt()
      selectTab('studio')
      if (d.ok) {
        toast('Запись началась')
        if (d.mic_muted) toast('Микрофон выключен в системе – будет тишина', 'error')
        if (d.sys_error) toast(`Системный звук не пишется: ${d.sys_error}`, 'error')
      }
      void refreshAutoDetectStatus()
    } else {
      toast(d.error || 'Не удалось начать запись', 'error')
    }
  } catch (e) {
    toast(`Ошибка записи: ${errText(e)}`, 'error')
  } finally {
    startingFromPrompt = false
  }
}

const openDiagnostics = (): void => {
  if (system.summary?.status === 'error' || system.summary?.status === 'warn') {
    const hasModel = system.checks.some(
      (c) =>
        (c.id.includes('model') || c.id.includes('vad') || c.id.includes('asr')) &&
        (c.status === 'warn' || c.status === 'error'),
    )
    if (hasModel) {
      selectTab('models')
      return
    }
  }
  selectTab('system')
}

$effect(() => {
  if (settings.summaryFeature === true) {
    void loadSummaryPresets()
  }
})

$effect(() => {
  if (
    ui.activeTab === 'studio' ||
    ui.transcriptOpen ||
    !settings.autoDetectSupported ||
    settings.autoDetectMode === 'off'
  ) {
    return
  }
  let timer: ReturnType<typeof setTimeout> | null = null
  let stopped = false
  const poll = async (): Promise<void> => {
    if (stopped) return
    await refreshAutoDetectStatus()
    if (stopped) return
    timer = setTimeout(() => void poll(), 3000)
  }
  void poll()
  return () => {
    stopped = true
    if (timer) clearTimeout(timer)
  }
})

const coreModels = $derived(settings.models.filter(isCoreModel))
const coreInstalled = $derived(coreModels.length > 0 && coreModels.every((m) => m.is_installed))
const anyCoreDownloading = $derived(coreModels.some((m) => engine.downloading[m.id] !== undefined))
const coreLeftMb = $derived(coreModels.reduce((s, m) => s + remainingMb(m), 0))
const statusTone = $derived(
  system.error || system.unacknowledged > 0 || system.summary?.status === 'error'
    ? 'error'
    : system.summary?.status === 'warn' || system.snapshot?.models?.core_ready === false
      ? 'warn'
      : system.snapshot || system.summary
        ? 'ok'
        : 'info',
)
const statusLabel = $derived(
  system.loading || system.checksLoading
    ? 'Проверка…'
    : system.error
      ? 'Сервер не отвечает'
      : statusTone === 'error'
        ? 'Есть проблема'
        : statusTone === 'warn'
          ? 'Замечание'
          : statusTone === 'ok'
            ? 'Всё в порядке'
            : 'Не проверялось',
)

const activePresetWords = $derived(
  settings.hotwordPresets
    .filter((p) => settings.activeHotwordPresets.includes(p.id))
    .reduce((sum, p) => sum + p.terms.length, 0),
)

const TAB_TITLES: Record<string, string> = {
  studio: 'Запись',
  queue: 'Очередь',
  kb: 'Поиск',
  people: 'Участники',
  dict: 'Словарь',
  templates: 'Шаблоны',
  models: 'Модели ИИ',
  system: 'Система и логи',
}

const closeIntro = (): void => {
  introOpen = false
  introStep = 1
  try {
    localStorage.setItem('mr_intro_seen', '1')
  } catch {}
}

const onWindowKey = (e: KeyboardEvent): void => {
  if (introOpen && e.key === 'Escape') closeIntro()
}

onMount(() => {
  initRouting()
  if (typeof window !== 'undefined' && !readLocal('mr_intro_seen')) {
    introStep = 1
    introOpen = true
  }
  on('recordings-changed', () => void loadRecordings())
  on('support-changed', () => void loadSupportInfo())
  on('models-changed', () => void loadModels())
  // Привязка/удаление голоса меняет содержимое пакетов — счётчики в «Голосах»
  // должны перечитаться, а не ждать следующего запуска приложения.
  on('voiceprints-changed', () => void loadVoicePacks())
  on('transcript-reload', () => {
    if (ui.currentTranscriptPath) void openTranscriptFile(ui.currentTranscriptPath)
  })
  void Promise.allSettled([
    loadPeople(),
    loadHotwords(),
    loadRecordings(),
    loadQueue().then(() => syncEngineFromStatus(queueState.running, queueState.currentFile || '')),
    loadVoicePacks(),
    loadModels(),
    loadRecordMode(),
    loadAutoTranscribe(),
    loadAutoDetect(),
    loadSummaryFeature(),
    loadSupportInfo(),
    checkUpdate(),
    loadSystem(),
    runChecks(false),
  ])
  // Снимок иначе остаётся с момента запуска: после установки моделей и ffmpeg
  // индикатор продолжал бы показывать старое состояние.
  const refreshSystem = (): void => {
    if (document.visibilityState === 'visible') {
      void loadSystem()
      if (settings.autoDetectSupported && settings.autoDetectMode !== 'off') {
        void refreshAutoDetectStatus()
      }
    }
  }
  window.addEventListener('focus', refreshSystem)
  document.addEventListener('visibilitychange', refreshSystem)
  const systemTimer = setInterval(refreshSystem, 5 * 60 * 1000)
  const updateTimer = setInterval(() => void checkUpdate(), 60 * 60 * 1000)
  return () => {
    window.removeEventListener('focus', refreshSystem)
    document.removeEventListener('visibilitychange', refreshSystem)
    clearInterval(systemTimer)
    clearInterval(updateTimer)
  }
})
</script>

<svelte:window onkeydown={onWindowKey} />

{#if ui.transcriptOpen && ui.currentTranscriptPath}
  <TranscriptPage />
{:else}
  <div class="app-shell">
    <!-- Десктопный сайдбар: строгий левый фрейм, скрыт на мобильных -->
    <aside class="shell-sidebar" aria-label="Разделы приложения">
      <div class="sidebar-brand">
        <img src="/favicon.svg" class="app-brand-logo" alt="" width="22" height="22" />
        <span class="app-title-text">Подтекст</span>
        <button
          type="button"
          class="sidebar-version-btn {update.isNewer ? 'has-update' : ''}"
          title={update.isNewer && update.latest
            ? `Доступна версия ${update.latest} — открыть обновления`
            : 'Версия и история изменений'}
          onclick={openUpdateModal}
        >
          {#if update.isNewer}
            <span class="sidebar-version-dot" aria-hidden="true"></span>
          {/if}
          <span>{update.current ? `v${update.current}` : '…'}</span>
        </button>
      </div>

      <nav class="sidebar-nav" aria-label="Основная навигация">
        <div class="sidebar-group-label">Работа</div>
        <button
          type="button"
          class="sidebar-btn"
          class:active={ui.activeTab === 'studio'}
          onclick={() => selectTab('studio')}
        >
          <svg class="nav-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true">
            <path d="M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z" />
            <path d="M19 10v2a7 7 0 0 1-14 0v-2" />
            <line x1="12" y1="19" x2="12" y2="22" />
          </svg>
          <span class="sidebar-btn-label">Запись</span>
        </button>

        <button
          type="button"
          class="sidebar-btn"
          class:active={ui.activeTab === 'queue'}
          onclick={() => selectTab('queue')}
        >
          <svg class="nav-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <line x1="8" y1="6" x2="21" y2="6" />
            <line x1="8" y1="12" x2="21" y2="12" />
            <line x1="8" y1="18" x2="21" y2="18" />
            <line x1="3" y1="6" x2="3.01" y2="6" />
            <line x1="3" y1="12" x2="3.01" y2="12" />
            <line x1="3" y1="18" x2="3.01" y2="18" />
          </svg>
          <span class="sidebar-btn-label">Очередь</span>
          {#if queueState.total > 0}
            <span class="sidebar-count">{queueState.total}</span>
          {/if}
        </button>

        <div class="sidebar-group-label spaced">База знаний</div>
        <button
          type="button"
          class="sidebar-btn"
          class:active={ui.activeTab === 'kb'}
          onclick={() => selectTab('kb')}
        >
          <svg class="nav-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <circle cx="11" cy="11" r="7" />
            <line x1="21" y1="21" x2="16.65" y2="16.65" />
          </svg>
          <span class="sidebar-btn-label">Поиск</span>
        </button>

        <button
          type="button"
          class="sidebar-btn"
          class:active={ui.activeTab === 'people'}
          onclick={() => selectTab('people')}
        >
          <svg class="nav-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true">
            <circle cx="12" cy="7" r="4" />
            <path d="M5.5 21a6.5 6.5 0 0 1 13 0" />
          </svg>
          <span class="sidebar-btn-label">Участники</span>
          {#if peopleState.list.length > 0}
            <span class="sidebar-count">{peopleState.list.length}</span>
          {/if}
        </button>

        <button
          type="button"
          class="sidebar-btn"
          class:active={ui.activeTab === 'dict'}
          onclick={() => selectTab('dict')}
        >
          <svg class="nav-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M4 19.5v-15A2.5 2.5 0 0 1 6.5 2H20v20H6.5a2.5 2.5 0 0 1-2.5-2.5Z" />
            <path d="M6 6h10" />
            <path d="M6 10h10" />
          </svg>
          <span class="sidebar-btn-label">Словарь</span>
          {#if settings.hotwords.length > 0}
            <span class="sidebar-count">{settings.hotwords.length}</span>
          {:else if activePresetWords > 0}
            <span class="sidebar-count">+{activePresetWords}</span>
          {/if}
        </button>

        {#if settings.summaryFeature === true}
          <button
            type="button"
            class="sidebar-btn"
            class:active={ui.activeTab === 'templates'}
            onclick={() => selectTab('templates')}
          >
            <svg class="nav-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <rect x="3" y="3" width="18" height="18" rx="2" />
              <path d="M9 3v18M9 9h12" />
            </svg>
            <span class="sidebar-btn-label">Шаблоны</span>
            {#if summaryState.presets.length > 0}
              <span class="sidebar-count">{summaryState.presets.length}</span>
            {/if}
          </button>
        {/if}

        <div class="sidebar-group-label spaced">Система</div>
        <button
          type="button"
          class="sidebar-btn"
          class:active={ui.activeTab === 'models'}
          onclick={() => selectTab('models')}
        >
          <svg class="nav-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <rect x="4" y="4" width="16" height="16" rx="2" />
            <rect x="9" y="9" width="6" height="6" />
            <path d="M9 1v3M15 1v3M9 20v3M15 20v3M20 9h3M20 14h3M1 9h3M1 14h3" />
          </svg>
          <span class="sidebar-btn-label">Модели ИИ</span>
          {#if coreModels.length > 0 && !coreInstalled}
            <span class="sidebar-dot-warn" title="Не все базовые модели скачаны" aria-hidden="true"></span>
          {/if}
        </button>

        <button
          type="button"
          class="sidebar-btn"
          class:active={ui.activeTab === 'system'}
          onclick={() => selectTab('system')}
        >
          <svg class="nav-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <polyline points="22 12 18 12 15 21 9 3 6 12 2 12" />
          </svg>
          <span class="sidebar-btn-label">Система и логи</span>
        </button>
      </nav>

      <div class="sidebar-footer">
        <button
          type="button"
          class="support-sidebar-btn"
          onclick={() => (ui.donateOpen = true)}
        >
          <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M19 14c1.49-1.46 3-3.21 3-5.5A5.5 5.5 0 0 0 16.5 3c-1.76 0-3 .5-4.5 2-1.5-1.5-2.74-2-4.5-2A5.5 5.5 0 0 0 2 8.5c0 2.3 1.5 4.05 3 5.5l7 7Z" />
          </svg>
          <span>Поддержать проект</span>
        </button>

        <div class="sidebar-footer-row">
          <button
            type="button"
            class="status-pill sidebar-status"
            title="Состояние системы: {statusLabel}"
            aria-label="Открыть состояние системы"
            onclick={openDiagnostics}
          >
            <span class="status-dot {statusTone}" aria-hidden="true"></span>
            <span class="status-pill-text">{statusLabel}</span>
          </button>
        </div>
      </div>
    </aside>

    <!-- Рабочая область приложения -->
    <div class="shell-workspace">
      <!-- Мобильная шапка: отображается только на смартфонах -->
      <header class="mobile-header">
        <div class="app-title">
          <img src="/favicon.svg" class="app-brand-logo" alt="" width="20" height="20" />
          <span class="app-title-text">{TAB_TITLES[ui.activeTab] || 'Подтекст'}</span>
        </div>
        <div class="header-right">
          <button
            type="button"
            class="status-pill mobile-status-btn"
            title="Состояние системы: {statusLabel}"
            aria-label="Открыть состояние системы: {statusLabel}"
            onclick={openDiagnostics}
          >
            <span class="status-dot {statusTone}" aria-hidden="true"></span>
          </button>
          <button
            type="button"
            class="icon-btn mobile-support-btn"
            title="Поддержать проект"
            aria-label="Поддержать проект"
            onclick={() => (ui.donateOpen = true)}
          >
            <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <path d="M19 14c1.49-1.46 3-3.21 3-5.5A5.5 5.5 0 0 0 16.5 3c-1.76 0-3 .5-4.5 2-1.5-1.5-2.74-2-4.5-2A5.5 5.5 0 0 0 2 8.5c0 2.3 1.5 4.05 3 5.5l7 7Z" />
            </svg>
          </button>
        </div>
      </header>

      <main class="main-column shell-main">
        <CrashBanner />
        {#if settings.autoDetectPrompt}
          <section class="card call-prompt-card" aria-label="Обнаружен звонок">
            <div class="card-header">
              <span class="card-title">
                {settings.autoDetectPrompt.app && settings.autoDetectPrompt.app !== 'Звонок'
                  ? `Обнаружен звонок (${settings.autoDetectPrompt.app}). Начать запись?`
                  : 'Обнаружен звонок. Начать запись?'}
              </span>
            </div>
            <div class="row-start">
              <button
                type="button"
                class="btn-primary"
                disabled={startingFromPrompt}
                onclick={() => void startRecordingFromPrompt()}
              >
                {startingFromPrompt ? 'Запуск…' : 'Начать запись'}
              </button>
              <button
                type="button"
                class="btn-secondary"
                disabled={startingFromPrompt}
                onclick={() => void dismissAutoDetectPrompt()}
              >
                Пропустить
              </button>
            </div>
          </section>
        {/if}
        {#if update.isNewer && !update.dismissed}
          <section class="card update-card" aria-label="Доступно обновление">
            <div class="card-header">
              <span class="card-title">Доступна версия {update.latest}</span>
              <button class="icon-btn" aria-label="Скрыть предложение обновления" onclick={dismissUpdate}>
                ✕
              </button>
            </div>
            <div class="help-text">
              У вас установлена версия {update.current}.
              {#if update.applying}
                Скачиваю обновление… {update.pct}%.
              {:else if update.selfUpdate}
                Обновление скачается и установится здесь.
              {:else}
                Новую версию можно скачать со страницы релиза.
              {/if}
            </div>
            <div class="row-start">
              <button class="btn-primary" onclick={openUpdateModal}>Что нового и обновить</button>
              <button class="btn-secondary" onclick={dismissUpdate}>Позже</button>
            </div>
          </section>
        {/if}

        {#if ui.activeTab === 'studio'}
          <div class="studio-view">
            <RecordingDeck />
            <Recordings />
          </div>
        {:else if ui.activeTab === 'queue'}
          <div class="card queue-page-card">
            <QueueHub />
          </div>
        {:else if ui.activeTab === 'kb'}
          <div class="card kb-page-card">
            <KbTab />
          </div>
        {:else if ui.activeTab === 'people'}
          <div class="card people-page-card">
            <People />
          </div>
        {:else if ui.activeTab === 'dict'}
          <div class="card dict-page-card">
            <Dictionary />
          </div>
        {:else if ui.activeTab === 'templates' && settings.summaryFeature === true}
          <div class="card templates-page-card">
            <Templates />
          </div>
        {:else if ui.activeTab === 'models'}
          <div class="card models-page-card">
            <ModelsTab />
          </div>
        {:else if ui.activeTab === 'system'}
          <div class="card system-page-card">
            <SystemSettingsTab />
          </div>
        {/if}
      </main>

      <!-- Мобильный таббар: отображается только на смартфонах -->
      <nav class="mobile-bottom-nav" aria-label="Мобильная навигация">
        <button
          type="button"
          class="mobile-tab-btn"
          class:active={ui.activeTab === 'studio'}
          onclick={() => selectTab('studio')}
        >
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true">
            <path d="M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z" />
            <path d="M19 10v2a7 7 0 0 1-14 0v-2" />
            <line x1="12" y1="19" x2="12" y2="22" />
          </svg>
          <span>Запись</span>
        </button>

        <button
          type="button"
          class="mobile-tab-btn"
          class:active={ui.activeTab === 'queue'}
          onclick={() => selectTab('queue')}
        >
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <line x1="8" y1="6" x2="21" y2="6" />
            <line x1="8" y1="12" x2="21" y2="12" />
            <line x1="8" y1="18" x2="21" y2="18" />
            <line x1="3" y1="6" x2="3.01" y2="6" />
            <line x1="3" y1="12" x2="3.01" y2="12" />
            <line x1="3" y1="18" x2="3.01" y2="18" />
          </svg>
          <span>Очередь</span>
        </button>

        <button
          type="button"
          class="mobile-tab-btn"
          class:active={ui.activeTab === 'kb'}
          onclick={() => selectTab('kb')}
        >
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <circle cx="11" cy="11" r="7" />
            <line x1="21" y1="21" x2="16.65" y2="16.65" />
          </svg>
          <span>Поиск</span>
        </button>

        <button
          type="button"
          class="mobile-tab-btn"
          class:active={ui.activeTab === 'people'}
          onclick={() => selectTab('people')}
        >
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" aria-hidden="true">
            <circle cx="12" cy="7" r="4" />
            <path d="M5.5 21a6.5 6.5 0 0 1 13 0" />
          </svg>
          <span>Участники</span>
        </button>

        <button
          type="button"
          class="mobile-tab-btn"
          class:active={ui.activeTab === 'dict'}
          onclick={() => selectTab('dict')}
        >
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M4 19.5v-15A2.5 2.5 0 0 1 6.5 2H20v20H6.5a2.5 2.5 0 0 1-2.5-2.5Z" />
            <path d="M6 6h10" />
            <path d="M6 10h10" />
          </svg>
          <span>Словарь</span>
        </button>

        {#if settings.summaryFeature === true}
          <button
            type="button"
            class="mobile-tab-btn"
            class:active={ui.activeTab === 'templates'}
            onclick={() => selectTab('templates')}
          >
            <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <rect x="3" y="3" width="18" height="18" rx="2" />
              <path d="M9 3v18M9 9h12" />
            </svg>
            <span>Шаблоны</span>
          </button>
        {/if}

        <button
          type="button"
          class="mobile-tab-btn"
          class:active={ui.activeTab === 'models'}
          onclick={() => selectTab('models')}
        >
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <rect x="4" y="4" width="16" height="16" rx="2" />
            <rect x="9" y="9" width="6" height="6" />
            <path d="M9 1v3M15 1v3M9 20v3M15 20v3M20 9h3M20 14h3M1 9h3M1 14h3" />
          </svg>
          <span>Модели</span>
        </button>

        <button
          type="button"
          class="mobile-tab-btn"
          class:active={ui.activeTab === 'system'}
          onclick={() => selectTab('system')}
        >
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <polyline points="22 12 18 12 15 21 9 3 6 12 2 12" />
          </svg>
          <span>Система</span>
        </button>
      </nav>
    </div>
  </div>
{/if}

{#if introOpen}
  <div
    class="modal-overlay open"
    role="dialog"
    tabindex="-1"
    aria-modal="true"
    aria-label="Добро пожаловать в Подтекст"
    onmousedown={(e) => {
      if (e.target === e.currentTarget) closeIntro()
    }}
  >
    <div class="modal-box intro-box">
      <div class="modal-top">
        <div class="modal-title">Добро пожаловать в Подтекст</div>
        <button class="icon-btn" aria-label="Закрыть справку" title="Закрыть" onclick={closeIntro}>✕</button>
      </div>

      <!-- Навигация по шагам -->
      <div class="intro-steps-nav" role="tablist" aria-label="Шаги знакомства">
        <button
          type="button"
          class="intro-step-tab {introStep === 1 ? 'active' : ''}"
          role="tab"
          aria-selected={introStep === 1}
          onclick={() => (introStep = 1)}
        >
          1. Запись
        </button>
        <button
          type="button"
          class="intro-step-tab {introStep === 2 ? 'active' : ''}"
          role="tab"
          aria-selected={introStep === 2}
          onclick={() => (introStep = 2)}
        >
          2. Офлайн
        </button>
        <button
          type="button"
          class="intro-step-tab {introStep === 3 ? 'active' : ''}"
          role="tab"
          aria-selected={introStep === 3}
          onclick={() => (introStep = 3)}
        >
          3. Модели
        </button>
      </div>

      <!-- Контент шагов -->
      <div class="intro-step-body">
        {#if introStep === 1}
          <div class="intro-step-pane">
            <div class="intro-step-tag">Аудиозахват</div>
            <div class="intro-step-heading">Запись встреч и заметок в один клик</div>
            <p class="intro-step-text">
              На компьютере поддерживается раздельная запись микрофона и системного звука собеседников (горячая клавиша: <kbd class="intro-kbd">Ctrl+Shift+R</kbd> или <kbd class="intro-kbd">Cmd+Shift+R</kbd>).
            </p>
            <div class="intro-fact-box">
              <span class="intro-fact-title">Готово к работе сразу:</span>
              <span class="intro-fact-desc">Звук сохраняется в формате WAV 16 кГц. Записывать можно прямо сейчас без загрузки моделей.</span>
            </div>
          </div>
        {:else if introStep === 2}
          <div class="intro-step-pane">
            <div class="intro-step-tag">Безопасность</div>
            <div class="intro-step-heading">100% локальная обработка без сети</div>
            <p class="intro-step-text">
              Никаких облачных серверов, аналитики и передачи данных. Все записи, расшифровки и биометрические профили голосов хранятся строго в локальной памяти вашего устройства.
            </p>
            <div class="intro-fact-box">
              <span class="intro-fact-title">Принцип Zero-Leak:</span>
              <span class="intro-fact-desc">Все операции выполняются локально на процессоре, в том числе в авиарежиме без доступа к интернету.</span>
            </div>
          </div>
        {:else}
          <div class="intro-step-pane">
            <div class="intro-step-tag">Расшифровка</div>
            <div class="intro-step-heading">Базовый пакет распознавания речи</div>
            <p class="intro-step-text">
              Для автоматического перевода аудио в текст и разделения по спикерам приложению требуются локальные веса моделей (~{coreLeftMb} МБ).
            </p>

            {#if coreInstalled}
              <div class="intro-fact-box intro-fact-ok">
                <span class="intro-fact-title">✓ Модели уже установлены</span>
                <span class="intro-fact-desc">Локальное распознавание речи и разделение спикеров готовы к работе.</span>
              </div>
            {:else if anyCoreDownloading || downloadingCore.active}
              <div class="intro-download-progress">
                <div class="intro-fact-row">
                  <span class="intro-fact-title">Загрузка базовых моделей…</span>
                  <span class="intro-tag-mono">{coreModels.filter((m) => m.is_installed).length}/{coreModels.length}</span>
                </div>
                <div class="intro-progress-list">
                  {#each coreModels as m (m.id)}
                    {@const pct = engine.downloading[m.id]}
                    {@const isQueued = downloadingCore.queued.includes(m.id) && pct === undefined}
                    <div class="intro-progress-row">
                      <span class="intro-progress-name">{m.title}</span>
                      <span class="intro-progress-status">
                        {#if pct !== undefined}
                          {pct}%
                        {:else if isQueued}
                          В очереди…
                        {:else if m.is_installed}
                          ✓ Готово
                        {:else}
                          {remainingMb(m)} МБ
                        {/if}
                      </span>
                    </div>
                    {#if pct !== undefined}
                      <div class="vu-track progress-track" role="progressbar" aria-valuenow={pct} aria-label={`Прогресс ${m.title}`}>
                        <div class="vu-bar" style={`width: ${pct}%`}></div>
                      </div>
                    {/if}
                  {/each}
                </div>
              </div>
            {:else}
              <div class="intro-fact-box">
                <div class="intro-fact-row">
                  <span class="intro-fact-title">Пакет «Русский язык» (SOTA)</span>
                  <span class="intro-tag-mono">{coreLeftMb} МБ</span>
                </div>
                <span class="intro-fact-desc">
                  Включает Silero VAD, GigaAM RNN-T и PyAnnote. Рекомендуется загружать по Wi-Fi. Если вы сейчас на мобильном интернете — можно пропустить и скачать в любой момент в «Настройках».
                </span>
              </div>
            {/if}
          </div>
        {/if}
      </div>

      <!-- Действия снизу -->
      <div class="intro-footer">
        {#if introStep === 1}
          <div class="intro-nav-row">
            <button type="button" class="btn-secondary" onclick={closeIntro}>
              Пропустить
            </button>
            <button type="button" class="btn-primary" onclick={() => (introStep = 2)}>
              Далее →
            </button>
          </div>
        {:else if introStep === 2}
          <div class="intro-nav-row">
            <button type="button" class="btn-secondary" onclick={() => (introStep = 1)}>
              ← Назад
            </button>
            <button type="button" class="btn-primary" onclick={() => (introStep = 3)}>
              Далее →
            </button>
          </div>
        {:else}
          <div class="intro-actions-final">
            {#if coreInstalled}
              <div class="intro-nav-row">
                <button type="button" class="btn-secondary" onclick={() => (introStep = 2)}>
                  ← Назад
                </button>
                <button type="button" class="btn-primary" onclick={closeIntro}>
                  Всё готово, начать работу
                </button>
              </div>
            {:else if anyCoreDownloading || downloadingCore.active}
              <div class="intro-nav-row">
                <button type="button" class="btn-secondary" onclick={() => (introStep = 2)}>
                  ← Назад
                </button>
                <button type="button" class="btn-primary" onclick={closeIntro}>
                  Продолжить в фоне
                </button>
              </div>
            {:else}
              <div class="intro-download-actions">
                <button
                  type="button"
                  class="btn-primary intro-btn-main"
                  onclick={() => void downloadAllCoreModels()}
                >
                  Скачать базовые модели (~{coreLeftMb} МБ)
                </button>
                <div class="intro-sub-actions">
                  <button type="button" class="btn-secondary btn-sm" onclick={() => (introStep = 2)}>
                    ← Назад
                  </button>
                  <button type="button" class="btn-secondary btn-sm" onclick={closeIntro}>
                    Начать без моделей (скачать позже)
                  </button>
                </div>
              </div>
            {/if}
          </div>
        {/if}
      </div>
    </div>
  </div>
{/if}

<style>
  .intro-box {
    max-width: 520px;
    gap: 14px;
    padding: 20px 22px;
  }
  .intro-steps-nav {
    display: flex;
    gap: 6px;
    border-bottom: 1px solid var(--border-soft);
    padding-bottom: 2px;
  }
  .intro-step-tab {
    background: transparent;
    border: none;
    border-bottom: 2px solid transparent;
    padding: 6px 12px;
    font-family: inherit;
    font-size: 13px;
    font-weight: 600;
    color: var(--text-muted);
    cursor: pointer;
    transition: all 140ms var(--ease-spring);
    margin-bottom: -1px;
    white-space: nowrap;
  }
  .intro-step-tab:hover {
    color: var(--text-primary);
  }
  .intro-step-tab.active {
    color: var(--text-primary);
    border-bottom-color: var(--text-primary);
  }
  .intro-step-body {
    min-height: 180px;
    display: flex;
    flex-direction: column;
    justify-content: center;
  }
  .intro-step-pane {
    display: flex;
    flex-direction: column;
    gap: 9px;
  }
  .intro-step-tag {
    font-family: var(--font-mono);
    font-size: 10.5px;
    font-weight: 700;
    text-transform: uppercase;
    letter-spacing: 0.04em;
    color: var(--accent-blue);
  }
  .intro-step-heading {
    font-size: 15.5px;
    font-weight: 700;
    line-height: 1.35;
    letter-spacing: -0.01em;
    color: var(--text-primary);
  }
  .intro-step-text {
    font-size: 12.5px;
    line-height: 1.55;
    color: var(--text-muted);
    margin: 0;
  }
  .intro-kbd {
    display: inline-block;
    padding: 1px 5px;
    font-family: var(--font-mono);
    font-size: 11px;
    background: var(--bg-inset);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius-sm);
    color: var(--text-primary);
  }
  .intro-fact-box {
    display: flex;
    flex-direction: column;
    gap: 4px;
    padding: 10px 12px;
    background: var(--bg-inset);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius-inner);
    font-size: 12px;
  }
  .intro-fact-ok {
    background: rgba(34, 197, 94, 0.06);
    border-color: rgba(34, 197, 94, 0.2);
  }
  .intro-fact-ok .intro-fact-title {
    color: var(--accent-ok);
  }
  .intro-fact-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .intro-fact-title {
    font-weight: 600;
    color: var(--text-primary);
  }
  .intro-fact-desc {
    font-size: 11.5px;
    color: var(--text-muted);
    line-height: 1.45;
  }
  .intro-tag-mono {
    font-family: var(--font-mono);
    font-size: 11px;
    font-weight: 700;
    color: var(--text-primary);
    background: var(--border-soft);
    padding: 1px 6px;
    border-radius: var(--radius-sm);
  }
  .intro-download-progress {
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding: 10px 12px;
    background: var(--bg-inset);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius-inner);
    font-size: 12px;
  }
  .intro-progress-list {
    display: flex;
    flex-direction: column;
    gap: 6px;
  }
  .intro-progress-row {
    display: flex;
    justify-content: space-between;
    align-items: center;
    font-size: 11.5px;
  }
  .intro-progress-name {
    color: var(--text-primary);
    font-weight: 500;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .intro-progress-status {
    color: var(--accent-blue);
    font-family: var(--font-mono);
    font-weight: 600;
    white-space: nowrap;
    margin-left: 8px;
  }
  .intro-footer {
    display: flex;
    flex-direction: column;
    gap: 8px;
    padding-top: 10px;
    border-top: 1px solid var(--border-soft);
  }
  .intro-nav-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
  }
  .intro-actions-final {
    display: flex;
    flex-direction: column;
    gap: 8px;
    width: 100%;
  }
  .intro-download-actions {
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .intro-btn-main {
    width: 100%;
    min-height: 38px;
  }
  .intro-sub-actions {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  @media (max-width: 640px) {
    .intro-box {
      padding: 16px 14px;
      gap: 12px;
    }
    .intro-step-body {
      min-height: auto;
    }
    .intro-step-tab {
      padding: 6px 8px;
      font-size: 12px;
    }
    .intro-step-heading {
      font-size: 14.5px;
    }
    .intro-step-text {
      font-size: 12px;
    }
    .intro-sub-actions {
      flex-direction: column-reverse;
      gap: 6px;
    }
    .intro-sub-actions .btn-sm {
      width: 100%;
      min-height: 36px;
    }
  }
  .status-pill {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    padding: 6px 11px;
    border: 1px solid var(--border-card);
    border-radius: var(--radius-pill);
    background: #fff;
    color: var(--text-muted);
    font: inherit;
    font-size: 11.5px;
    font-weight: 600;
    cursor: pointer;
    white-space: nowrap;
    transition: background 180ms var(--ease-spring), border-color 180ms var(--ease-spring);
  }
  .status-pill:hover {
    background: var(--bg-inset);
    border-color: #cbd5e1;
  }
  .status-pill:focus-visible {
    outline: 2px solid var(--accent-blue);
    outline-offset: 2px;
  }
  .status-dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: #94a3b8;
    flex-shrink: 0;
  }
  .status-dot.ok { background: var(--accent-ok); }
  .status-dot.warn { background: var(--accent-amber); }
  .status-dot.error { background: var(--accent-rec); }

  /* ---------- App Shell Desktop ---------- */
  :global(html) {
    height: 100%;
  }

  .app-brand-logo {
    width: 22px;
    height: 22px;
    flex-shrink: 0;
    display: block;
    border-radius: 4px;
  }

  .sidebar-brand {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 4px 4px 14px;
    border-bottom: 1px solid var(--border-soft);
  }
  .sidebar-nav {
    display: flex;
    flex-direction: column;
    gap: 3px;
  }
  .sidebar-btn {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 8px 12px;
    border-radius: var(--radius-inner);
    border: 1px solid transparent;
    background: transparent;
    color: var(--text-muted);
    font: inherit;
    font-size: 13px;
    font-weight: 600;
    cursor: pointer;
    text-align: left;
    transition: all 140ms ease;
    width: 100%;
  }
  .sidebar-btn:hover {
    background: var(--bg-inset);
    color: var(--text-primary);
  }
  .sidebar-btn.active {
    background: #edf3ff;
    color: var(--accent-blue);
  }
  .sidebar-btn.active .nav-icon {
    color: inherit;
  }
  .sidebar-group-label {
    font-size: 10.5px;
    font-weight: 700;
    letter-spacing: 0.04em;
    text-transform: uppercase;
    color: var(--text-faint);
    padding: 2px 12px 1px;
  }
  .sidebar-group-label.spaced {
    margin-top: 10px;
  }
  .sidebar-count {
    margin-left: auto;
    font-size: 11px;
    font-family: var(--font-mono);
    color: var(--text-faint);
    background: var(--bg-inset);
    border: 1px solid var(--border-soft);
    border-radius: var(--radius-pill);
    padding: 0 6px;
  }
  .sidebar-dot-warn {
    margin-left: auto;
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--accent-amber);
    flex-shrink: 0;
  }
  .sidebar-footer {
    margin-top: auto;
    padding-top: 12px;
    border-top: 1px solid var(--border-soft);
    display: flex;
    flex-direction: column;
    gap: 8px;
  }
  .sidebar-footer-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
  }
  .support-sidebar-btn {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 6px 10px;
    border-radius: var(--radius-inner);
    border: 1px solid transparent;
    background: transparent;
    color: var(--text-muted);
    font: inherit;
    font-size: 12.5px;
    font-weight: 600;
    cursor: pointer;
    width: 100%;
    text-align: left;
    transition: all 140ms ease;
  }
  .support-sidebar-btn:hover {
    background: var(--bg-inset);
    color: var(--accent-blue);
  }
  .support-sidebar-btn svg,
  .mobile-support-btn svg {
    color: var(--accent-rec);
    flex-shrink: 0;
  }
  .sidebar-version-btn {
    margin-left: auto;
    display: inline-flex;
    align-items: center;
    gap: 5px;
    padding: 2px 6px;
    border: none;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-faint);
    font-family: var(--font-mono);
    font-size: 11px;
    cursor: pointer;
    flex-shrink: 0;
    transition:
      background 140ms ease,
      color 140ms ease;
  }
  .sidebar-version-btn:hover {
    background: var(--bg-inset);
    color: var(--text-primary);
  }
  .sidebar-version-btn.has-update {
    color: var(--accent-ok);
    background: var(--accent-ok-bg);
  }
  .sidebar-version-dot {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--accent-ok);
    flex-shrink: 0;
  }
  .sidebar-status {
    flex: 1;
    min-width: 0;
  }
  .sidebar-status .status-pill-text {
    overflow: hidden;
    text-overflow: ellipsis;
  }
  /* Десктоп: окно строго зафиксировано, никакого скролла окна/body */
  @media (min-width: 641px) {
    :global(body) {
      height: 100vh;
      height: 100dvh;
      overflow: hidden !important;
      padding: 0 !important;
      margin: 0 !important;
    }
    .app-shell {
      display: flex;
      align-items: stretch;
      gap: 20px;
      max-width: 1500px;
      width: 100%;
      height: 100vh;
      height: 100dvh;
      margin: 0 auto;
      padding: 12px 16px;
      box-sizing: border-box;
      overflow: hidden;
    }
    .shell-sidebar {
      width: 200px;
      flex-shrink: 0;
      display: flex;
      flex-direction: column;
      gap: 14px;
      height: 100%;
      padding: 4px 16px 8px 0;
      border-right: 1px solid var(--border-soft);
      box-sizing: border-box;
    }
    .shell-workspace {
      flex: 1 1 auto;
      min-width: 0;
      height: 100%;
      display: flex;
      flex-direction: column;
      gap: 12px;
      overflow: hidden;
    }
    .shell-main,
    .main-column {
      flex: 1 1 auto;
      min-height: 0;
      display: flex;
      flex-direction: column;
      gap: 12px;
      overflow: hidden;
    }
    .studio-view {
      flex: 1 1 auto;
      min-height: 0;
      display: flex;
      flex-direction: column;
      gap: 12px;
    }
    .studio-view :global(.studio-deck) {
      flex-shrink: 0;
    }
    .studio-view :global(#recordingsCard) {
      flex: 1 1 auto;
      min-height: 0;
      display: flex;
      flex-direction: column;
    }
    .studio-view :global(#recordingsList) {
      flex: 1 1 auto;
      min-height: 0;
      max-height: none !important;
      overflow-y: auto;
    }
    .people-page-card,
    .queue-page-card,
    .kb-page-card,
    .dict-page-card,
    .models-page-card,
    .system-page-card,
    .templates-page-card {
      flex: 1 1 auto;
      min-height: 0;
      overflow-y: auto;
      padding: 18px 20px;
    }
    .templates-page-card {
      padding: 0;
    }
  }

  .people-page-card,
  .queue-page-card,
  .dict-page-card,
  .models-page-card,
  .system-page-card,
  .templates-page-card {
    border-color: transparent;
  }
  .update-card {
    border-color: #9fd8c0;
  }

  /* На десктопе мобильная шапка и мобильный таббар СТРОГО скрыты */
  .mobile-header {
    display: none !important;
  }
  .mobile-bottom-nav {
    display: none !important;
  }

  @media (max-width: 640px) {
    .app-shell {
      display: flex;
      flex-direction: column;
      gap: 10px;
    }
    .shell-sidebar {
      display: none !important;
    }
    .shell-workspace {
      display: flex;
      flex-direction: column;
      gap: 16px;
      padding-bottom: calc(72px + env(safe-area-inset-bottom, 0px));
    }
    .studio-view :global(#recordingsList) {
      max-height: none !important;
      overflow: visible !important;
    }
    .people-page-card,
    .queue-page-card,
    .kb-page-card,
    .dict-page-card,
    .models-page-card,
    .system-page-card {
      padding: 14px 14px;
    }
    .templates-page-card {
      padding: 0;
      overflow: hidden;
    }
    .mobile-header {
      display: flex !important;
      justify-content: space-between;
      align-items: center;
      gap: 8px;
      padding: 2px 2px;
      width: 100%;
    }
    .mobile-bottom-nav {
      display: flex !important;
      position: fixed;
      bottom: 0;
      left: 0;
      right: 0;
      height: calc(56px + env(safe-area-inset-bottom, 0px));
      z-index: 40;
      background: rgba(255, 255, 255, 0.94);
      backdrop-filter: blur(12px);
      border-top: 1px solid var(--border-card);
      align-items: flex-start;
      justify-content: space-around;
      padding-top: 6px;
      padding-bottom: env(safe-area-inset-bottom, 0px);
      box-shadow: 0 -2px 10px rgba(15, 30, 51, 0.04);
    }
    .mobile-tab-btn {
      flex: 1;
      min-height: 44px;
      display: flex;
      flex-direction: column;
      align-items: center;
      justify-content: center;
      gap: 2px;
      background: transparent;
      border: none;
      color: var(--text-faint);
      font: inherit;
      font-size: 11px;
      font-weight: 600;
      cursor: pointer;
      transition: color 140ms ease;
    }
    .mobile-tab-btn.active {
      color: var(--text-primary);
      font-weight: 700;
    }
    .mobile-tab-btn.active svg {
      color: var(--text-primary);
    }
    .mobile-status-btn {
      width: 44px;
      height: 44px;
      padding: 0;
      border-radius: 50%;
      display: inline-flex;
      align-items: center;
      justify-content: center;
      flex-shrink: 0;
    }
    .mobile-status-btn .status-dot {
      width: 9px;
      height: 9px;
    }
    .status-pill {
      width: 44px;
      height: 44px;
      padding: 0;
      border-radius: 50%;
      display: inline-flex;
      align-items: center;
      justify-content: center;
      flex-shrink: 0;
    }
    .status-pill-text { display: none; }
    .status-dot {
      width: 9px;
      height: 9px;
    }
  }
</style>

<UpdateModal />
<DonateModal />
<Toasts />

