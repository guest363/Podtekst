<script lang="ts">
import { isAndroid, isMobile, remainingMb } from '../lib/api'
import {
  downloadFfmpeg,
  ffmpeg,
  loadFfmpeg,
  loadModels,
  settings,
  statusBadge,
} from '../lib/settings.svelte.ts'
import { openTarget, system } from '../lib/system.svelte.ts'
import { downloadModel, engine } from '../lib/transcript.svelte.ts'
import SummarySettingsTab from './summary-settings-tab.svelte'

const coreReady = $derived(system.snapshot?.models?.core_ready === true)
const visibleModels = $derived(settings.models.filter((m) => m.kind !== 'summary'))
const systemModels = $derived(
  (system.snapshot?.models?.items || []).filter((m) => m.kind !== 'summary'),
)
const allInstalled = $derived(
  Boolean(
    systemModels.length &&
      systemModels.every((m) => m.is_installed && !m.has_update && !m.needs_reinstall),
  ),
)
const modelsBadgeKind = $derived(allInstalled ? 'ok' : coreReady ? 'ok' : 'warn')
const modelsBadgeLabel = $derived(
  allInstalled ? 'Все готовы' : coreReady ? 'Базовые готовы' : 'Не всё',
)
const manifestDate = $derived(
  settings.manifestUpdatedAt
    ? settings.manifestUpdatedAt.slice(0, 10).split('-').reverse().join('.')
    : '',
)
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
          : statusBadge('ok', 'Готов'),
)

void loadFfmpeg()
</script>

<div class="settings-pane models-pane" role="tabpanel" tabindex="0" aria-label="Модели ИИ">
  <div class="row-between">
    <div class="card-title">Модели ИИ и компоненты</div>
    {@html statusBadge(modelsBadgeKind, modelsBadgeLabel)}
  </div>
  <div class="help-text">
    Нейросети работают полностью офлайн на вашем процессоре. Для первой расшифровки достаточно Silero VAD и GigaAM.
  </div>
  <div id="modelsListSettings">
    {#if !isMobile}
      <div class="rec-item">
        <div class="rec-info">
          <span class="rec-name">ffmpeg</span>
          <span class="rec-meta">
            Нужен для записи экрана, импорта видео (MP4, MKV, MOV, WEBM) и экспорта MP3.
            Для записи звука и расшифровки не нужен.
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
                <a href={ffmpeg.manualUrl} target="_blank" rel="noreferrer">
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
    {/if}
    {#if visibleModels.length === 0}
      <div class="empty-note">Не удалось загрузить модели</div>
    {:else}
      {#each visibleModels as m (m.id)}
        {@const sizeMb = remainingMb(m)}
        {@const pct = engine.downloading[m.id]}
        {@const badge = pct !== undefined
          ? statusBadge('info', `Скачивание ${pct}%`)
          : m.is_installed
            ? m.needs_reinstall
              ? statusBadge('warn', 'Нужна переустановка')
              : m.has_update
                ? statusBadge('warn', `Обновление до v${m.version}`)
                : statusBadge('ok', `Скачана v${m.installed_version ?? m.version}`)
            : statusBadge('info', `${sizeMb} МБ`)}
        <div class="rec-item">
          <div class="rec-info">
            <span class="rec-name">{m.title}</span>
            <span class="rec-meta">{m.description || m.id}</span>
            {#if pct !== undefined}
              <div class="vu-track progress-track" role="progressbar" aria-valuenow={pct} aria-label={`Прогресс скачивания ${m.title}`}>
                <div class="vu-bar" style={`width: ${pct}%`}></div>
              </div>
            {/if}
          </div>
          <div class="rec-actions">
            {@html badge}
            {#if !m.is_installed}
              <button
                class="btn-secondary btn-sm"
                disabled={pct !== undefined}
                onclick={() => void downloadModel(m)}
              >
                Скачать
              </button>
            {:else if m.has_update || m.needs_reinstall}
              <button
                class="btn-primary btn-sm"
                disabled={pct !== undefined}
                onclick={() => void downloadModel(m)}
              >
                {m.has_update ? 'Обновить' : 'Переустановить'}
              </button>
            {/if}
          </div>
        </div>
      {/each}
    {/if}
  </div>
  {#if isAndroid}
    <div class="help-text">
      На Android ffmpeg не используется: запись экрана и импорт видео там недоступны.
    </div>
  {/if}
  <div class="help-text">
    Версии этой сборки. {#if manifestDate}Манифест моделей от {manifestDate}.{/if}
    Новые версии моделей приходят с обновлением приложения, ffmpeg
    устанавливается по кнопке.
  </div>
  <div class="row-start">
    <button class="btn-secondary" onclick={() => void loadModels()}>Обновить список</button>
    {#if !isMobile}
      <button class="btn-secondary" onclick={() => void openTarget('models')}>
        Открыть папку моделей
      </button>
    {/if}
  </div>
  {#if settings.summaryFeature === true && !isAndroid}
    <div class="models-summary-divider">
      <SummarySettingsTab />
    </div>
  {/if}
</div>

<style>
  .settings-pane {
    display: flex;
    flex-direction: column;
    gap: 14px;
    padding-top: 2px;
  }
  .models-pane {
    gap: 10px;
  }
  .models-pane :global(.status-badge) {
    border: 0;
    background: transparent;
    padding-inline: 0;
    white-space: normal;
  }
  #modelsListSettings .rec-item {
    align-items: start;
    padding-block: 7px;
  }
  #modelsListSettings .rec-item:first-child {
    border-top: 0;
    padding-top: 4px;
  }
  #modelsListSettings .rec-name {
    white-space: normal;
    overflow-wrap: anywhere;
  }
  #modelsListSettings .rec-actions {
    min-height: 22px;
    flex-wrap: wrap;
  }
  #modelsListSettings .progress-track {
    max-width: 33rem;
  }
  #modelsListSettings .rec-item:has(.progress-track) .rec-actions button:disabled {
    display: none;
  }
  .system-facts {
    display: grid;
    grid-template-columns: minmax(100px, max-content) minmax(0, 1fr);
    gap: 4px 12px;
    font-size: 12.5px;
  }
  .system-key {
    color: var(--text-muted);
  }
  .system-val {
    color: var(--text-primary);
    word-break: break-word;
  }
  @media (min-width: 1240px) {
    #modelsListSettings .system-facts {
      grid-template-columns: repeat(3, max-content minmax(0, max-content));
      column-gap: 8px;
      padding-top: 2px;
    }
    #modelsListSettings .system-key:not(:first-child) {
      margin-inline-start: 16px;
    }
  }
  .models-summary-divider {
    border-top: 1px solid var(--border-soft);
    padding-top: 16px;
    margin-top: 6px;
  }
  .ffmpeg-error {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    color: var(--accent-rec);
  }
</style>
