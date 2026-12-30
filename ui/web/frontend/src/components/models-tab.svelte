<script lang="ts">
import type { ModelInfo, SummaryProfile } from '../lib/api'
import { isCoreModel, remainingMb } from '../lib/api'
import { errText } from '../lib/guards.ts'
import {
  downloadFfmpeg,
  ffmpeg,
  loadFfmpeg,
  loadModels,
  settings,
  statusBadge,
} from '../lib/settings.svelte.ts'
import {
  installSummaryGpu,
  loadSummarySettings,
  refreshSummaryGpu,
  removeSummaryModel,
  saveSummarySettings,
  summaryState,
} from '../lib/summary.svelte.ts'
import { fmtBytes, loadSystem, openTarget, system } from '../lib/system.svelte.ts'
import { toast, toastConfirm } from '../lib/toast.svelte.ts'
import {
  cancelModelDownload,
  downloadModel,
  engine,
  wasDownloadCancelled,
} from '../lib/transcript.svelte.ts'
import { selectTab, ui } from '../lib/ui.svelte.ts'
import SummarySettingsTab from './summary-settings-tab.svelte'
import SystemSettingsTab from './system-settings-tab.svelte'

type PresetKey = 'min' | 'std' | 'full'

let activePreset = $state<PresetKey | null>(null)
let switchingProfile = $state(false)

const summaryVisible = $derived(settings.summaryFeature === true)
const summaryProfile = $derived<SummaryProfile>(summaryState.settings?.profile ?? 'compact')
const showSummaryPicker = $derived(
  summaryVisible && (summaryState.qualitySupported || summaryProfile === 'quality'),
)
const summaryModels = $derived(settings.models.filter((m) => m.kind === 'summary'))
const compactSummaryModel = $derived(summaryModels.find((m) => m.tier !== 'desktop') ?? null)
const qualitySummaryModel = $derived(summaryModels.find((m) => m.tier === 'desktop') ?? null)
const coreModels = $derived(settings.models.filter(isCoreModel))
const coreReady = $derived(coreModels.length > 0 && coreModels.every((m) => m.is_installed))
const embedderModels = $derived(settings.models.filter((m) => m.kind === 'embedder'))
const visibleModels = $derived(
  settings.models.filter(
    (m) => m.kind !== 'summary' && m.kind !== 'reranker' && m.kind !== 'embedder',
  ),
)
const asrModels = $derived(visibleModels.filter((m) => !m.id.startsWith('diar-')))
const speakerModels = $derived(visibleModels.filter((m) => m.id.startsWith('diar-')))
const countedModels = $derived(
  summaryVisible
    ? settings.models.filter((m) => m.tier !== 'desktop' || m.is_installed)
    : [...visibleModels, ...embedderModels],
)
const allInstalled = $derived(
  Boolean(
    countedModels.length &&
      countedModels.every((m) => m.is_installed && !m.has_update && !m.needs_reinstall),
  ),
)
const modelsBadgeKind = $derived(allInstalled ? 'ok' : coreReady ? 'ok' : 'warn')
const modelsBadgeLabel = $derived(
  allInstalled ? 'Все готовы' : coreReady ? 'База готова' : 'Нужна загрузка',
)
const manifestDate = $derived(
  settings.manifestUpdatedAt
    ? settings.manifestUpdatedAt.slice(0, 10).split('-').reverse().join('.')
    : '',
)
const installedCount = $derived(countedModels.filter((m) => m.is_installed).length)
const diskUsedText = $derived.by(() => {
  const bytes = countedModels.reduce(
    (sum, m) => sum + (m.on_disk_bytes ?? (m.is_installed ? (m.total_size_bytes ?? 0) : 0)),
    0,
  )
  return fmtBytes(bytes) || '0 МБ'
})
const ramText = $derived(
  fmtBytes(system.snapshot?.memory?.total_bytes) ||
    fmtBytes(system.snapshot?.memory?.available_bytes) ||
    '—',
)
const diskFreeText = $derived(fmtBytes(system.snapshot?.disk?.free_bytes) || '—')

const isMinModel = (m: ModelInfo): boolean => {
  const id = m.id.toLowerCase()
  return (
    id.startsWith('vad-') ||
    (id.startsWith('asr-') && !id.includes('ctc') && !id.includes('whisper'))
  )
}

const isStdModel = (m: ModelInfo): boolean => {
  if (m.kind === 'summary' || m.kind === 'reranker' || m.kind === 'embedder') return false
  return !m.id.toLowerCase().includes('whisper')
}

const needsDownload = (m: ModelInfo): boolean =>
  !m.is_installed || Boolean(m.has_update || m.needs_reinstall)

const ffmpegNeedsInstall = $derived(ffmpeg.known && (!ffmpeg.available || ffmpeg.canUpdate))
const gpuNeedsInstall = $derived(
  Boolean(
    summaryVisible &&
      summaryState.gpu?.supported &&
      !summaryState.gpu.bundled &&
      (!summaryState.gpu.installed || summaryState.gpu.has_update),
  ),
)

const presetModels = (key: PresetKey): ModelInfo[] => {
  if (key === 'min') return visibleModels.filter(isMinModel)
  if (key === 'std') return visibleModels.filter(isStdModel)
  return [
    ...visibleModels.filter(isStdModel),
    ...settings.models.filter(
      (m) =>
        (m.kind === 'summary' && m.tier !== 'desktop') ||
        m.kind === 'reranker' ||
        m.kind === 'embedder',
    ),
  ]
}

const presetPendingCount = (key: PresetKey): number => {
  let count = presetModels(key).filter(needsDownload).length
  if (key !== 'min' && ffmpegNeedsInstall) count += 1
  if (key === 'full' && gpuNeedsInstall) count += 1
  return count
}

const presetSizeText = (key: PresetKey): string => {
  const bytes = presetModels(key).reduce((sum, m) => sum + (m.total_size_bytes ?? 0), 0)
  return fmtBytes(bytes) || '—'
}

const presetBusy = (key: PresetKey): boolean =>
  activePreset === key ||
  presetModels(key).some((m) => engine.downloading[m.id] !== undefined) ||
  (key !== 'min' && ffmpeg.downloading) ||
  (key === 'full' && Boolean(summaryState.gpu?.installing))

const installPreset = async (key: PresetKey): Promise<void> => {
  if (activePreset !== null) return
  activePreset = key
  try {
    const queue = presetModels(key).filter(needsDownload)
    let touchedSummary = false
    let cancelled = false
    for (const m of queue) {
      if (engine.downloading[m.id] !== undefined) continue
      const ok = await downloadModel(m)
      if (!ok && wasDownloadCancelled(m.id)) {
        cancelled = true
        break
      }
      if (ok && (m.kind === 'summary' || m.kind === 'reranker')) touchedSummary = true
    }
    if (!cancelled && key !== 'min' && ffmpegNeedsInstall && !ffmpeg.downloading) {
      await downloadFfmpeg(ffmpeg.installed || ffmpeg.pairOk === false)
    }
    if (!cancelled && key === 'full' && gpuNeedsInstall && !summaryState.gpu?.installing) {
      await installSummaryGpu().catch(() => refreshSummaryGpu())
    }
    if (touchedSummary) await loadSummarySettings().catch(() => {})
  } finally {
    activePreset = null
  }
}

const roleTag = (m: ModelInfo): string => {
  if (m.kind === 'embedder') return 'Поиск по смыслу'
  const id = m.id.toLowerCase()
  if (id.startsWith('vad-')) return 'Детектор речи'
  if (id.includes('rnnt')) return 'Основной (RU)'
  if (id.includes('ctc')) return 'Словарь терминов'
  if (id.includes('whisper')) return '30+ языков'
  if (id.includes('pyannote')) return 'Разделение реплик'
  if (id.includes('eres2net')) return 'Голосовые отпечатки'
  return ''
}

const ffmpegSourceText = $derived(
  ffmpeg.source === 'app'
    ? 'управляется приложением'
    : ffmpeg.source === 'path'
      ? 'системный'
      : 'не определён',
)
const ffmpegBadge = $derived(
  ffmpeg.downloading
    ? statusBadge('info', `Скачивание ${ffmpeg.pct}%`)
    : !ffmpeg.known
      ? statusBadge('info', 'Проверка…')
      : !ffmpeg.available
        ? statusBadge('warn', ffmpeg.installed ? 'Нужна переустановка' : 'Не установлен')
        : ffmpeg.canUpdate
          ? statusBadge(
              'warn',
              ffmpeg.pairOk === false
                ? 'Нужна переустановка'
                : `Обновление до ${ffmpeg.expectedVersion || 'версии сборки'}`,
            )
          : statusBadge('ok', ffmpeg.version ? `Готов · ${ffmpeg.version}` : 'Готов'),
)

const selectSummaryProfile = async (
  target: SummaryProfile,
  model: ModelInfo | null,
  autoDownload = false,
): Promise<void> => {
  if (switchingProfile || summaryState.generating) return
  switchingProfile = true
  try {
    if (summaryProfile !== target) {
      await saveSummarySettings({ profile: target })
    }
    if (
      autoDownload &&
      model &&
      needsDownload(model) &&
      engine.downloading[model.id] === undefined
    ) {
      const ok = await downloadModel(model)
      if (ok) await loadSummarySettings().catch(() => {})
    }
  } catch (e) {
    toast(`Не удалось переключить модель: ${errText(e)}`, 'error')
  } finally {
    switchingProfile = false
  }
}

const confirmRemoveSummaryModel = (model: ModelInfo): void => {
  toastConfirm(`Удалить «${model.title}» с диска?`, 'Удалить', () => {
    void removeSummaryModel(model.id).catch((e) => {
      toast(`Не удалось удалить модель: ${errText(e)}`, 'error')
    })
  })
}

const anyTechActive = $derived(
  Object.keys(engine.downloading).length > 0 ||
    ffmpeg.downloading ||
    Boolean(summaryState.gpu?.installing) ||
    countedModels.some((m) => m.needs_reinstall || m.has_update),
)

void loadFfmpeg()
if (!system.snapshot) void loadSystem()
</script>

{#snippet summaryModelCard(
  target: SummaryProfile,
  label: string,
  subtitle: string,
  m: ModelInfo | null,
)}
  {const isActive = $derived(summaryProfile === target)}
  {const pct = $derived(m ? engine.downloading[m.id] : undefined)}
  {const sizeText = $derived(m?.total_size_bytes ? fmtBytes(m.total_size_bytes) : '—')}
  {const badge = $derived(pct !== undefined
    ? statusBadge('info', `Скачивание ${pct}%`)
    : m?.is_installed
      ? m.needs_reinstall
        ? statusBadge('warn', 'Переустановить')
        : m.has_update
          ? statusBadge('warn', 'Есть обновление')
          : isActive
            ? statusBadge('ok', 'Активна')
            : statusBadge('info', 'Установлена')
      : isActive
        ? statusBadge('warn', 'Не скачана')
        : statusBadge('info', 'Не скачана'))}
  <div class={["profile-card", { active: isActive }]}>
    <div>
      <div class="row-between">
        <span class="section-title">{label}</span>
        <span class="preset-size">~{sizeText}</span>
      </div>
      <div class="help-text">{subtitle}</div>
      {#if pct !== undefined}
        <div
          class="vu-track progress-track card-progress"
          role="progressbar"
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={pct}
          aria-label={`Скачивание ${label}`}
        >
          <div class="vu-bar" style={`width: ${pct}%`}></div>
        </div>
      {/if}
    </div>
    <div class="profile-card-foot">
      {@html badge}
      <div class="card-actions">
        {#if pct !== undefined && m}
          <button class="btn-secondary btn-sm" onclick={() => void cancelModelDownload(m.id)}>
            Отменить
          </button>
        {:else if !isActive}
          <button
            class="btn-primary btn-sm"
            disabled={switchingProfile || summaryState.generating || !m}
            onclick={() => void selectSummaryProfile(target, m, !m?.is_installed)}
          >
            {m?.is_installed ? 'Выбрать' : 'Выбрать и скачать'}
          </button>
        {:else if m && needsDownload(m)}
          <button
            class="btn-primary btn-sm"
            disabled={switchingProfile || summaryState.generating}
            onclick={() => void selectSummaryProfile(target, m, true)}
          >
            {m.has_update ? 'Обновить' : m.needs_reinstall ? 'Переустановить' : 'Скачать'}
          </button>
        {/if}
        {#if m?.is_installed && pct === undefined}
          <button
            class="btn-secondary btn-sm"
            disabled={switchingProfile || summaryState.generating}
            onclick={() => confirmRemoveSummaryModel(m)}
          >
            Удалить
          </button>
        {/if}
      </div>
    </div>
  </div>
{/snippet}

{#snippet modelRow(m: ModelInfo)}
  {const sizeMb = $derived(remainingMb(m))}
  {const pct = $derived(engine.downloading[m.id])}
  {const tag = $derived(roleTag(m))}
  {const badge = $derived(pct !== undefined
    ? statusBadge('info', `Скачивание ${pct}%`)
    : m.is_installed
      ? m.needs_reinstall
        ? statusBadge('warn', 'Нужна переустановка')
        : m.has_update
          ? statusBadge('warn', `Обновление до v${m.version}`)
          : statusBadge('ok', `Готов · v${m.installed_version ?? m.version}`)
      : statusBadge('info', `${sizeMb} МБ`))}
  <div class="item-row">
    <div class="item-main">
      <div class="item-title-line">
        <span class="rec-name">{m.title}</span>
        {#if isMinModel(m)}
          <span class="tag-pill req">База</span>
        {/if}
        {#if tag}
          <span class="tag-pill">{tag}</span>
        {/if}
      </div>
      <span class="rec-meta">{m.description || m.id}</span>
      {#if pct !== undefined}
        <div
          class="vu-track progress-track"
          role="progressbar"
          aria-valuenow={pct}
          aria-label={`Прогресс скачивания ${m.title}`}
        >
          <div class="vu-bar" style={`width: ${pct}%`}></div>
        </div>
      {/if}
    </div>
    <div class="rec-actions">
      {@html badge}
      {#if pct !== undefined}
        <button class="btn-secondary btn-sm" onclick={() => void cancelModelDownload(m.id)}>
          Отменить
        </button>
      {:else if !m.is_installed}
        <button
          class={isMinModel(m) ? 'btn-primary btn-sm' : 'btn-secondary btn-sm'}
          onclick={() => void downloadModel(m)}
        >
          Скачать
        </button>
      {:else if m.has_update || m.needs_reinstall}
        <button
          class="btn-primary btn-sm"
          onclick={() => void downloadModel(m)}
        >
          {m.has_update ? 'Обновить' : 'Переустановить'}
        </button>
      {/if}
    </div>
  </div>
{/snippet}

<div class="settings-pane models-pane" role="tabpanel" tabindex="0" aria-label="Модели ИИ">
  {#if ui.activeTab === 'system'}
    <SystemSettingsTab />
  {:else}
    <div class="row-between">
      <div class="models-head-copy">
        <div class="card-title">
          Модели ИИ и компоненты
          {@html statusBadge(modelsBadgeKind, modelsBadgeLabel)}
        </div>
        <div class="help-text">
          Для старта достаточно профиля «Минимум» (распознавание русской речи).
        </div>
      </div>
    </div>

    {#if visibleModels.length > 0}
      <div class={["profiles-grid", { "two-cols": !summaryVisible }]}>
        <div class="profile-card">
          <div>
            <div class="row-between">
              <span class="section-title">Минимум</span>
              <span class="preset-size">~{presetSizeText('min')}</span>
            </div>
            <div class="help-text">Только расшифровка русской речи (VAD + GigaAM).</div>
          </div>
          <div class="profile-card-foot">
            {#if presetPendingCount('min') === 0}
              {@html statusBadge('ok', 'Установлен')}
            {:else}
              <button
                class="btn-primary btn-sm"
                disabled={activePreset !== null || presetBusy('min')}
                onclick={() => void installPreset('min')}
              >
                {presetBusy('min') ? 'Установка…' : 'Установить базу'}
              </button>
            {/if}
          </div>
        </div>

        <div class="profile-card">
          <div>
            <div class="row-between">
              <span class="section-title">Стандарт</span>
              <span class="preset-size">~{presetSizeText('std')}</span>
            </div>
            <div class="help-text">
              Словарь терминов, узнавание спикеров и импорт видео.
            </div>
          </div>
          <div class="profile-card-foot">
            {#if presetPendingCount('std') === 0}
              {@html statusBadge('ok', 'Установлен')}
            {:else}
              <button
                class="btn-primary btn-sm"
                disabled={activePreset !== null || presetBusy('std')}
                onclick={() => void installPreset('std')}
              >
                {presetBusy('std') ? 'Установка…' : `Докачать (${presetPendingCount('std')})`}
              </button>
            {/if}
          </div>
        </div>

        {#if summaryVisible}
          <div class="profile-card">
            <div>
              <div class="row-between">
                <span class="section-title">Полный с ИИ-итогами</span>
                <span class="preset-size">~{presetSizeText('full')}</span>
              </div>
              <div class="help-text">
                Локальная LLM для протоколов встреч, векторный поиск и ускорение GPU.
              </div>
            </div>
            <div class="profile-card-foot">
              {#if presetPendingCount('full') === 0}
                {@html statusBadge('ok', 'Установлен')}
              {:else}
                <button
                  class="btn-primary btn-sm"
                  disabled={activePreset !== null || presetBusy('full')}
                  onclick={() => void installPreset('full')}
                >
                  {presetBusy('full') ? 'Установка…' : `Докачать (${presetPendingCount('full')})`}
                </button>
              {/if}
              <button type="button" class="btn-secondary btn-sm" onclick={() => selectTab('templates')}>
                Настроить шаблоны
              </button>
            </div>
          </div>
        {/if}
      </div>
    {/if}

    {#if showSummaryPicker}
      <div class="models-sections">
        <div class="section-head">
          <span class="section-title">Модель для разбора встреч</span>
          <span class="help-text">Локальная LLM для итогов и вопросов по встречам</span>
        </div>
        <div class="profiles-grid two-cols">
          {@render summaryModelCard(
            'compact',
            'Стандарт · Qwen3.5-9B',
            'Быстрая компактная модель для повседневных встреч · от 16 ГиБ ОЗУ.',
            compactSummaryModel,
          )}
          {@render summaryModelCard(
            'quality',
            'Улучшенная · Qwen4-35B',
            'Точнее роли и сложные обсуждения (RustingStrata) · дискретная GPU, от 24 ГиБ ОЗУ.',
            qualitySummaryModel,
          )}
        </div>
      </div>
    {/if}

    <details class="models-advanced" open={anyTechActive}>
      <summary class="models-advanced-summary">
        <span class="advanced-title">Технические компоненты, ffmpeg и GPU</span>
        <span class="advanced-meta">
          установлено {installedCount} из {countedModels.length} · {diskUsedText}
        </span>
      </summary>
      <div class="models-advanced-body">
        <div class="summary-strip">
          <div class="strip-stats">
            <span>Установлено: <b>{installedCount} из {countedModels.length}</b></span>
            <span>На диске: <b>{diskUsedText}</b></span>
            <span>ОЗУ: <b>{ramText}</b> · свободно на диске <b>{diskFreeText}</b></span>
          </div>
          <div class="row-start">
            {#if manifestDate}
              <span class="strip-date">Манифест от {manifestDate}</span>
            {/if}
            <button
              class="btn-secondary btn-sm"
              onclick={() => {
                void loadModels()
                void loadFfmpeg()
                void loadSystem()
                if (summaryVisible) void loadSummarySettings().catch(() => {})
              }}
            >Обновить список</button>
            <button class="btn-secondary btn-sm" onclick={() => void openTarget('models')}>
              Папка моделей
            </button>
            <button type="button" class="btn-secondary btn-sm" onclick={() => selectTab('system')}>
              Диагностика
            </button>
          </div>
        </div>

        <div id="modelsListSettings" class="models-sections">
          {#if visibleModels.length === 0}
            <div class="empty-note">Не удалось загрузить модели</div>
          {:else}
            <div class="section-head">
              <span class="section-title">1. Распознавание речи</span>
              <span class="help-text">Silero VAD и GigaAM RNNT обязательны</span>
            </div>
            <div class="item-list">
              {#each asrModels as m (m.id)}
                {@render modelRow(m)}
              {/each}
            </div>

            <div class="section-head">
              <span class="section-title">2. Спикеры и медиа</span>
              <span class="help-text">Разделение голосов и импорт видео</span>
            </div>
            <div class="item-list">
              {#each speakerModels as m (m.id)}
                {@render modelRow(m)}
              {/each}
              <div class="item-row">
                <div class="item-main">
                  <div class="item-title-line">
                    <span class="rec-name">ffmpeg + ffprobe</span>
                    <span class="tag-pill">Видео и MP3</span>
                  </div>
                  <span class="rec-meta">
                    Запись экрана, импорт видео (MP4, MKV, MOV, WEBM) и экспорт MP3.
                  </span>
                  {#if ffmpeg.available}
                    <div class="system-facts">
                      <span class="system-key">Версия</span>
                      <span class="system-val">
                        {ffmpeg.version || 'не определена'}{ffmpeg.ffprobeVersion
                          ? ` · ffprobe ${ffmpeg.ffprobeVersion}`
                          : ''}
                      </span>
                      <span class="system-key">Источник</span>
                      <span class="system-val">{ffmpegSourceText}</span>
                      {#if ffmpeg.pairOk !== null}
                        <span class="system-key">ffmpeg и ffprobe</span>
                        <span class="system-val">
                          {ffmpeg.pairOk ? 'версии совпадают' : 'версии не совпадают'}
                        </span>
                      {/if}
                    </div>
                  {/if}
                  {#if ffmpeg.error && !ffmpeg.downloading}
                    <span class="rec-meta ffmpeg-error">
                      {ffmpeg.error}
                      {#if ffmpeg.manualUrl}
                        <a href={ffmpeg.manualUrl} target="_blank" rel="noopener noreferrer">
                          Страница загрузки
                        </a>
                      {/if}
                    </span>
                  {/if}
                  {#if ffmpeg.downloading}
                    <div
                      class="vu-track progress-track"
                      role="progressbar"
                      aria-valuenow={ffmpeg.pct}
                      aria-label="Прогресс установки ffmpeg"
                    >
                      <div class="vu-bar" style={`width: ${ffmpeg.pct}%`}></div>
                    </div>
                  {/if}
                </div>
                <div class="rec-actions">
                  {@html ffmpegBadge}
                  {#if ffmpeg.known && !ffmpeg.available}
                    <button
                      class="btn-primary btn-sm"
                      disabled={ffmpeg.downloading}
                      onclick={() => void downloadFfmpeg(ffmpeg.installed)}
                    >
                      {ffmpeg.installed ? 'Переустановить' : 'Скачать'}
                    </button>
                  {:else if ffmpeg.canUpdate}
                    <button
                      class="btn-primary btn-sm"
                      disabled={ffmpeg.downloading}
                      onclick={() => void downloadFfmpeg(ffmpeg.pairOk === false)}
                    >
                      {ffmpeg.pairOk === false ? 'Переустановить' : 'Обновить'}
                    </button>
                  {/if}
                </div>
              </div>
            </div>
          {/if}
        </div>

        {#if summaryVisible}
          <SummarySettingsTab />
        {/if}

        {#if embedderModels.length > 0}
          <div class="models-sections">
            <div class="section-head">
              <span class="section-title">{summaryVisible ? '4.' : '3.'} Поиск по встречам</span>
              <span class="help-text">Опционально: векторный поиск по смыслу</span>
            </div>
            <div class="item-list">
              {#each embedderModels as m (m.id)}
                {@render modelRow(m)}
              {/each}
            </div>
          </div>
        {/if}
      </div>
    </details>
  {/if}
</div>

<style>
  .settings-pane {
    display: flex;
    flex-direction: column;
    gap: 14px;
    padding-top: 2px;
  }
  .models-advanced {
    overflow: hidden;
    border: 1px solid var(--border-card);
    border-radius: var(--radius-inner);
    background: var(--bg-inset);
  }
  .models-advanced-summary {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 8px 12px;
    list-style: none;
    user-select: none;
    cursor: pointer;
    font-size: 12.5px;
    font-weight: 600;
    color: var(--text-primary);
  }
  .models-advanced-summary::-webkit-details-marker {
    display: none;
  }
  .models-advanced-summary::marker {
    content: '';
  }
  .models-advanced-summary:focus-visible {
    outline: 2px solid var(--accent-blue);
    outline-offset: -2px;
    border-radius: inherit;
  }
  .models-advanced-summary::before {
    content: '';
    flex: none;
    width: 7px;
    height: 7px;
    border-right: 1.5px solid var(--text-muted);
    border-bottom: 1.5px solid var(--text-muted);
    transform: rotate(-45deg);
    transition: transform 120ms ease;
  }
  .models-advanced[open] > .models-advanced-summary::before {
    transform: rotate(45deg);
  }
  .advanced-title {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .advanced-meta {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-weight: 400;
    color: var(--text-muted);
  }
  .models-advanced-body {
    display: flex;
    flex-direction: column;
    gap: 14px;
    padding: 0 12px 12px;
  }
  .models-head-copy {
    display: flex;
    flex-direction: column;
    gap: 2px;
    min-width: 0;
  }
  .models-pane :global(.status-badge) {
    white-space: nowrap;
  }
  .summary-strip {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: 10px 14px;
    flex-wrap: wrap;
    padding: 9px 14px;
    border: 1px solid var(--border-card);
    border-radius: var(--radius-inner);
    background: var(--bg-elevated);
    font-size: 12.5px;
    color: var(--text-muted);
  }
  .strip-stats {
    display: flex;
    align-items: center;
    gap: 8px 14px;
    flex-wrap: wrap;
  }
  .strip-stats b {
    color: var(--text-primary);
    font-variant-numeric: tabular-nums;
  }
  .strip-date {
    font-size: 12px;
    color: var(--text-faint);
  }
  .profiles-grid {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: 10px;
  }
  .profiles-grid.two-cols {
    grid-template-columns: repeat(2, minmax(0, 1fr));
  }
  @media (max-width: 780px) {
    .profiles-grid,
    .profiles-grid.two-cols {
      grid-template-columns: 1fr;
    }
  }
  .profile-card {
    border: 1px solid var(--border-card);
    border-radius: var(--radius-inner);
    padding: 12px 14px;
    background: var(--bg-elevated);
    display: flex;
    flex-direction: column;
    justify-content: space-between;
    gap: 10px;
  }
  .profile-card.active {
    border-color: var(--accent-blue);
    background: color-mix(in srgb, var(--accent-blue) 4%, #fff);
  }
  .card-progress {
    margin-top: 8px;
  }
  .card-actions {
    display: flex;
    align-items: center;
    gap: 6px;
    flex-wrap: wrap;
  }
  .profile-card-foot {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 8px;
    flex-wrap: wrap;
    min-height: 30px;
  }
  .section-head {
    display: flex;
    justify-content: space-between;
    align-items: baseline;
    gap: 8px 12px;
    flex-wrap: wrap;
    margin-top: 2px;
  }
  .section-title {
    font-size: 13px;
    font-weight: 700;
    color: var(--text-primary);
  }
  .preset-size {
    font-family: var(--font-mono);
    font-variant-numeric: tabular-nums;
    font-size: 12px;
    color: var(--text-faint);
  }
  .models-sections {
    display: flex;
    flex-direction: column;
    gap: 10px;
  }
  .models-pane :global(.item-list) {
    display: flex;
    flex-direction: column;
    border: 1px solid var(--border-card);
    border-radius: var(--radius-inner);
    background: var(--bg-elevated);
    overflow: hidden;
  }
  .models-pane :global(.item-row) {
    display: flex;
    justify-content: space-between;
    align-items: flex-start;
    gap: 14px;
    padding: 11px 14px;
    border-top: 1px solid var(--border-soft);
  }
  .models-pane :global(.item-row:first-child) {
    border-top: 0;
  }
  .models-pane :global(.item-main) {
    display: flex;
    flex-direction: column;
    gap: 3px;
    min-width: 0;
    flex: 1;
  }
  .models-pane :global(.item-title-line) {
    display: flex;
    align-items: center;
    gap: 7px;
    flex-wrap: wrap;
  }
  .models-pane :global(.tag-pill) {
    display: inline-flex;
    align-items: center;
    font-size: 11px;
    font-weight: 600;
    padding: 1px 7px;
    border-radius: var(--radius-pill);
    border: 1px solid var(--border-card);
    color: var(--text-muted);
    background: var(--bg-elevated);
    white-space: nowrap;
  }
  .models-pane :global(.tag-pill.req) {
    color: #16233a;
    border-color: #cbd5e1;
    font-weight: 700;
  }
  .models-pane :global(.rec-name) {
    white-space: normal;
    overflow-wrap: anywhere;
  }
  .models-pane :global(.rec-actions) {
    min-height: 22px;
    flex-wrap: wrap;
    flex-shrink: 0;
  }
  .models-pane :global(.progress-track) {
    max-width: 33rem;
  }
  .models-pane :global(.item-row:has(.progress-track) .rec-actions button:disabled) {
    display: none;
  }
  .system-facts {
    display: grid;
    grid-template-columns: minmax(100px, max-content) minmax(0, 1fr);
    gap: 4px 12px;
    font-size: 12px;
    margin-top: 2px;
  }
  .system-key {
    color: var(--text-faint);
  }
  .system-val {
    color: var(--text-primary);
    word-break: break-word;
  }
  @media (min-width: 1240px) {
    #modelsListSettings .system-facts {
      grid-template-columns: repeat(3, max-content minmax(0, max-content));
      column-gap: 8px;
    }
    #modelsListSettings .system-key:not(:first-child) {
      margin-inline-start: 16px;
    }
  }
  .ffmpeg-error {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    color: var(--accent-rec);
  }
  @media (max-width: 640px) {
    .models-pane :global(.item-row) {
      flex-direction: column;
      gap: 10px;
    }
  }
</style>
