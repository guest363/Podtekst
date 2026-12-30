<script lang="ts">
import { onMount } from 'svelte'
import CrashBanner from './components/crash-banner.svelte'
import Dictionary from './components/dictionary.svelte'
import DonateModal from './components/donate-modal.svelte'
import KbTab from './components/kb-tab.svelte'
import ModelsTab from './components/models-tab.svelte'
import People from './components/people.svelte'
import RecordingDeck from './components/recording-deck.svelte'
import Recordings from './components/recordings.svelte'
import Templates from './components/templates.svelte'
import Toasts from './components/toasts.svelte'
import TranscriptPage from './components/transcript-page.svelte'
import UpdateModal from './components/update-modal.svelte'
import type { OkResponse } from './lib/api'
import { readJsonSafe } from './lib/api'
import { errText } from './lib/guards.ts'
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
import { themeState, toggleTheme } from './lib/theme.svelte.ts'
import { toast } from './lib/toast.svelte.ts'
import {
  coreModelsProgress,
  downloadingCore,
  openTranscriptFile,
  pauseCoreDownloads,
  resumeOrStartCoreDownloads,
  syncEngineFromStatus,
} from './lib/transcript.svelte.ts'
import { initRouting, on, openTranscript, selectTab, ui } from './lib/ui.svelte.ts'
import { checkUpdate, dismissUpdate, openUpdateModal, update } from './lib/update.svelte.ts'

let startingFromPrompt = $state(false)

const SIDEBAR_COLLAPSED_KEY = 'mr_sidebar_collapsed_v1'
let sidebarCollapsed = $state(
  typeof localStorage !== 'undefined' && localStorage.getItem(SIDEBAR_COLLAPSED_KEY) === 'true',
)

const toggleSidebar = (): void => {
  sidebarCollapsed = !sidebarCollapsed
  try {
    localStorage.setItem(SIDEBAR_COLLAPSED_KEY, String(sidebarCollapsed))
  } catch {}
}

type RecordStartResponse = OkResponse & {
  mic_muted?: boolean
  sys_error?: string
}

const startRecordingFromPrompt = async (): Promise<void> => {
  if (startingFromPrompt) return
  startingFromPrompt = true
  try {
    if (anyCoreDownloading || downloadingCore.active) {
      await pauseCoreDownloads('recording')
    }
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

const coreProgress = $derived(coreModelsProgress())
const coreModels = $derived(coreProgress.models)
const coreDoneCount = $derived(coreProgress.doneCount)
const coreTotalCount = $derived(coreProgress.totalCount)
const coreInstalled = $derived(coreProgress.installed)
const anyCoreDownloading = $derived(coreProgress.anyDownloading)
const coreLeftMb = $derived(coreProgress.leftMb)
const corePct = $derived(coreProgress.pct)
const coreActive = $derived(anyCoreDownloading || downloadingCore.active)

$effect(() => {
  if (
    settings.models.length > 0 &&
    coreModels.length > 0 &&
    !coreInstalled &&
    !downloadingCore.autoAttempted &&
    (system.snapshot !== null || system.error !== '')
  ) {
    downloadingCore.autoAttempted = true
    if (system.snapshot?.recording?.active === true) {
      downloadingCore.pausedForRecording = true
    } else if (
      typeof system.snapshot?.disk?.free_bytes === 'number' &&
      system.snapshot.disk.free_bytes < 1024 * 1024 * 1024
    ) {
      downloadingCore.failed = true
      downloadingCore.error = 'Недостаточно места на диске (нужно от 1 ГБ).'
    } else if (!downloadingCore.pausedByUser) {
      void resumeOrStartCoreDownloads({ auto: true })
    }
  }
})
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
  kb: 'Поиск',
  people: 'Участники',
  dict: 'Словарь',
  templates: 'Шаблоны',
  models: 'Модели ИИ',
  system: 'Диагностика',
}

onMount(() => {
  const stopRouting = initRouting()
  const offs = [
    on('recordings-changed', () => void loadRecordings()),
    on('support-changed', () => void loadSupportInfo()),
    on('models-changed', () => {
      void loadModels()
      void loadSystem()
      if (system.summary) void runChecks(false)
    }),
    // Привязка/удаление голоса меняет содержимое пакетов — счётчики в «Голосах»
    // должны перечитаться, а не ждать следующего запуска приложения.
    on('voiceprints-changed', () => void loadVoicePacks()),
    on('transcript-reload', () => {
      if (ui.currentTranscriptPath) void openTranscriptFile(ui.currentTranscriptPath)
    }),
  ]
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
    stopRouting()
    for (const off of offs) off()
    window.removeEventListener('focus', refreshSystem)
    document.removeEventListener('visibilitychange', refreshSystem)
    clearInterval(systemTimer)
    clearInterval(updateTimer)
  }
})
</script>

<svelte:window />

{#if ui.transcriptOpen && ui.currentTranscriptPath}
  <TranscriptPage />
{:else}
<div class="app-shell">
    <!-- Десктопный сайдбар: строгий левый фрейм, скрыт на мобильных -->
    <aside
      class={["shell-sidebar", { collapsed: sidebarCollapsed }]}
      aria-label="Разделы приложения"
    >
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
        <button
          type="button"
          class="sidebar-collapse-btn"
          title={sidebarCollapsed ? 'Развернуть меню' : 'Свернуть меню'}
          aria-label={sidebarCollapsed ? 'Развернуть боковое меню' : 'Свернуть боковое меню'}
          aria-expanded={!sidebarCollapsed}
          onclick={toggleSidebar}
        >
          <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            {#if sidebarCollapsed}
              <polyline points="9 18 15 12 9 6" />
            {:else}
              <polyline points="15 18 9 12 15 6" />
            {/if}
          </svg>
        </button>
      </div>

      <nav class="sidebar-nav" aria-label="Основная навигация">
        <div class="sidebar-group-label">Работа</div>
        <button
          type="button"
          class={["sidebar-btn", { active: ui.activeTab === 'studio' }]}
          title="Запись"
          onclick={() => selectTab('studio')}
        >
          <svg class="nav-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z" />
            <path d="M19 10v2a7 7 0 0 1-14 0v-2" />
            <line x1="12" y1="19" x2="12" y2="22" />
          </svg>
          <span class="sidebar-btn-label">Запись</span>
          {#if queueState.total > 0}
            <span class="sidebar-count">{queueState.total}</span>
          {/if}
        </button>

        <div class="sidebar-group-label spaced">База знаний</div>
        <button
          type="button"
          class={["sidebar-btn", { active: ui.activeTab === 'kb' }]}
          title="Поиск"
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
          class={["sidebar-btn", { active: ui.activeTab === 'people' }]}
          title="Участники"
          onclick={() => selectTab('people')}
        >
          <svg class="nav-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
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
          class={["sidebar-btn", { active: ui.activeTab === 'dict' }]}
          title="Словарь"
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

        <div class="sidebar-group-label spaced">Система</div>
        <button
          type="button"
          class={["sidebar-btn", { active: ui.activeTab === 'models' }]}
          title="Модели ИИ"
          onclick={() => selectTab('models')}
        >
          <svg class="nav-icon" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <rect x="4" y="4" width="16" height="16" rx="2" />
            <rect x="9" y="9" width="6" height="6" />
            <path d="M9 1v3M15 1v3M9 20v3M15 20v3M20 9h3M20 14h3M1 9h3M1 14h3" />
          </svg>
          <span class="sidebar-btn-label">Модели ИИ</span>
          {#if coreModels.length > 0 && !coreInstalled}
            <span
              class="sidebar-count"
              title={anyCoreDownloading || downloadingCore.active
                ? `Загрузка базовых моделей: ${corePct}%`
                : 'Не все базовые модели скачаны'}
            >
              {anyCoreDownloading || downloadingCore.active
                ? `${corePct}%`
                : `${coreDoneCount}/${coreTotalCount}`}
            </span>
          {/if}
        </button>
      </nav>

      <div class="sidebar-footer">
        <button
          type="button"
          class="support-sidebar-btn"
          title="Поддержать проект"
          onclick={() => (ui.donateOpen = true)}
        >
          <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="M19 14c1.49-1.46 3-3.21 3-5.5A5.5 5.5 0 0 0 16.5 3c-1.76 0-3 .5-4.5 2-1.5-1.5-2.74-2-4.5-2A5.5 5.5 0 0 0 2 8.5c0 2.3 1.5 4.05 3 5.5l7 7Z" />
          </svg>
          <span class="sidebar-btn-label">Поддержать проект</span>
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
          <button
            type="button"
            class="icon-btn theme-toggle-btn"
            title={themeState.resolved === 'dark' ? 'Включить светлую тему' : 'Включить тёмную тему'}
            aria-label={themeState.resolved === 'dark' ? 'Переключить на светлую тему' : 'Переключить на тёмную тему'}
            aria-pressed={themeState.resolved === 'dark'}
            onclick={toggleTheme}
          >
            <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              {#if themeState.resolved === 'dark'}
                <circle cx="12" cy="12" r="4" />
                <path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41" />
              {:else}
                <path d="M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z" />
              {/if}
            </svg>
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
            class="icon-btn theme-toggle-btn"
            title={themeState.resolved === 'dark' ? 'Включить светлую тему' : 'Включить тёмную тему'}
            aria-label={themeState.resolved === 'dark' ? 'Переключить на светлую тему' : 'Переключить на тёмную тему'}
            aria-pressed={themeState.resolved === 'dark'}
            onclick={toggleTheme}
          >
            <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              {#if themeState.resolved === 'dark'}
                <circle cx="12" cy="12" r="4" />
                <path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41" />
              {:else}
                <path d="M21 12.79A9 9 0 1 1 11.21 3 7 7 0 0 0 21 12.79z" />
              {/if}
            </svg>
          </button>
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
            {#if coreModels.length > 0 && !coreInstalled}
              <section class="card core-setup-banner" aria-label="Базовые модели распознавания">
                <div class="card-header">
                  <span class="card-title">
                    {#if downloadingCore.pausedForRecording}
                      Загрузка моделей на паузе (идёт запись)
                    {:else if coreActive}
                      Подготовка моделей ИИ · {corePct}%
                    {:else if downloadingCore.failed}
                      Не удалось скачать базовые модели
                    {:else if downloadingCore.pausedByUser}
                      Загрузка моделей приостановлена
                    {:else}
                      Нужны базовые модели (~{coreLeftMb} МБ)
                    {/if}
                  </span>
                </div>
                <div class="help-text">
                  {#if downloadingCore.pausedForRecording}
                    Продолжится автоматически после остановки записи.
                  {:else if coreActive}
                    Записывать встречи можно уже сейчас — при старте записи загрузка встанет на паузу.
                  {:else if downloadingCore.failed}
                    {downloadingCore.error || 'Проверьте соединение и повторите загрузку.'}
                  {:else if downloadingCore.pausedByUser}
                    Записывать встречи можно уже сейчас — для расшифровки нужны модели (~{coreLeftMb} МБ).
                  {:else}
                    Записывать встречи можно уже сейчас — локальные модели нужны для расшифровки.
                  {/if}
                </div>
                {#if coreActive || downloadingCore.pausedForRecording || corePct > 0}
                  <div
                    class="vu-track progress-track"
                    role="progressbar"
                    aria-valuenow={corePct}
                    aria-valuemin="0"
                    aria-valuemax="100"
                    aria-label="Загрузка базовых моделей"
                  >
                    <div class="vu-bar" style={`width: ${corePct}%`}></div>
                  </div>
                {/if}
                <div class="row-start">
                  {#if downloadingCore.pausedForRecording}
                    <button
                      type="button"
                      class="btn-secondary btn-sm"
                      onclick={() => selectTab('models')}
                    >
                      Модели ИИ
                    </button>
                  {:else if coreActive}
                    <button
                      type="button"
                      class="btn-secondary btn-sm"
                      onclick={() => void pauseCoreDownloads('user')}
                    >
                      Пауза
                    </button>
                    <button
                      type="button"
                      class="btn-secondary btn-sm"
                      onclick={() => selectTab('models')}
                    >
                      Модели ИИ
                    </button>
                  {:else if downloadingCore.failed}
                    <button
                      type="button"
                      class="btn-primary btn-sm"
                      onclick={() => void resumeOrStartCoreDownloads()}
                    >
                      Повторить
                    </button>
                    <button
                      type="button"
                      class="btn-secondary btn-sm"
                      onclick={() => selectTab('models')}
                    >
                      Модели ИИ
                    </button>
                  {:else if downloadingCore.pausedByUser}
                    <button
                      type="button"
                      class="btn-primary btn-sm"
                      onclick={() => void resumeOrStartCoreDownloads()}
                    >
                      Продолжить
                    </button>
                    <button
                      type="button"
                      class="btn-secondary btn-sm"
                      onclick={() => selectTab('models')}
                    >
                      Модели ИИ
                    </button>
                  {:else}
                    <button
                      type="button"
                      class="btn-primary btn-sm"
                      onclick={() => void resumeOrStartCoreDownloads()}
                    >
                      Скачать (~{coreLeftMb} МБ)
                    </button>
                    <button
                      type="button"
                      class="btn-secondary btn-sm"
                      onclick={() => selectTab('models')}
                    >
                      Модели ИИ
                    </button>
                  {/if}
                </div>
              </section>
            {/if}
            <RecordingDeck />
            <Recordings />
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
        {:else if ui.activeTab === 'models' || ui.activeTab === 'system'}
          <div class="card models-page-card">
            <ModelsTab />
          </div>
        {/if}
      </main>

      <!-- Мобильный таббар: отображается только на смартфонах -->
      <nav class="mobile-bottom-nav" aria-label="Мобильная навигация">
        <button
          type="button"
          class={["mobile-tab-btn", { active: ui.activeTab === 'studio' }]}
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
          class={["mobile-tab-btn", { active: ui.activeTab === 'models' || ui.activeTab === 'system' }]}
          onclick={() => selectTab('models')}
        >
          <svg width="20" height="20" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <rect x="4" y="4" width="16" height="16" rx="2" />
            <rect x="9" y="9" width="6" height="6" />
            <path d="M9 1v3M15 1v3M9 20v3M15 20v3M20 9h3M20 14h3M1 9h3M1 14h3" />
          </svg>
          <span>Система</span>
        </button>
      </nav>
    </div>
  </div>
{/if}

<style>
  .core-setup-banner {
    border-color: var(--border-card);
  }
  .status-pill {
    display: inline-flex;
    align-items: center;
    gap: 7px;
    padding: 6px 11px;
    border: 1px solid var(--border-card);
    border-radius: var(--radius-pill);
    background: var(--bg-elevated);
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
    border-color: var(--border-strong);
  }
  .status-pill:focus-visible {
    outline: 2px solid var(--accent-blue);
    outline-offset: 2px;
  }
  .status-dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--dot-idle);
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
    background: var(--accent-blue-tint);
    color: var(--accent-blue);
  }
  .sidebar-collapse-btn {
    width: 24px;
    height: 24px;
    border: 1px solid transparent;
    border-radius: var(--radius-sm);
    background: transparent;
    color: var(--text-faint);
    display: inline-flex;
    align-items: center;
    justify-content: center;
    cursor: pointer;
    flex-shrink: 0;
    transition: background 140ms ease, color 140ms ease;
  }
  .sidebar-collapse-btn:hover {
    background: var(--bg-inset);
    color: var(--text-primary);
  }
  .theme-toggle-btn {
    width: 30px;
    height: 30px;
    flex-shrink: 0;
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
      width: 212px;
      flex-shrink: 0;
      display: flex;
      flex-direction: column;
      gap: 14px;
      height: 100%;
      padding: 4px 14px 8px 0;
      border-right: 1px solid var(--border-soft);
      box-sizing: border-box;
      transition: width 180ms var(--ease-spring), padding 180ms var(--ease-spring);
    }
    .shell-sidebar.collapsed {
      width: 60px;
      padding: 4px 10px 8px 0;
      align-items: center;
    }
    .shell-sidebar.collapsed .sidebar-brand {
      flex-direction: column;
      gap: 8px;
      padding: 4px 0 12px;
    }
    .shell-sidebar.collapsed .app-title-text,
    .shell-sidebar.collapsed .sidebar-version-btn,
    .shell-sidebar.collapsed .sidebar-group-label,
    .shell-sidebar.collapsed .sidebar-btn-label,
    .shell-sidebar.collapsed .sidebar-count,
    .shell-sidebar.collapsed .status-pill-text {
      display: none;
    }
    .shell-sidebar.collapsed .sidebar-nav,
    .shell-sidebar.collapsed .sidebar-footer {
      align-items: center;
      width: 100%;
    }
    .shell-sidebar.collapsed .sidebar-btn,
    .shell-sidebar.collapsed .support-sidebar-btn {
      width: 38px;
      height: 38px;
      padding: 0;
      justify-content: center;
    }
    .shell-sidebar.collapsed .sidebar-footer-row {
      flex-direction: column;
      gap: 8px;
    }
    .shell-sidebar.collapsed .sidebar-status {
      width: 30px;
      height: 30px;
      padding: 0;
      justify-content: center;
      flex: none;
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
    .kb-page-card,
    .dict-page-card,
    .models-page-card,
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
  .dict-page-card,
  .models-page-card,
  .templates-page-card {
    border-color: transparent;
  }
  .update-card {
    border-color: var(--accent-ok-border);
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
    .kb-page-card,
    .dict-page-card,
    .models-page-card {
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
      background: var(--bg-bar);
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

