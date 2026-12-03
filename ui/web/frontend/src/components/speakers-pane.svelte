<script lang="ts">
import { onDestroy, tick } from 'svelte'
import type { SpeakerInfo, SpeakerSample, SpeechMetrics, TranscriptData } from '../lib/api'
import { baseName, encPath, fmtClockShort, readJsonSafe, speakerColor } from '../lib/api'
import { errText } from '../lib/guards.ts'
import { loadPeople, peopleState } from '../lib/people.svelte.ts'
import { toast, toastConfirm } from '../lib/toast.svelte.ts'
import { applyTranscriptState, editTranscript, transcript } from '../lib/transcript.svelte.ts'
import { emit, ui } from '../lib/ui.svelte.ts'

type Props = {
  speakers: SpeakerInfo[]
  metrics?: SpeechMetrics | null
  onseek?: (sec: number) => void
}
let { speakers, metrics = null, onseek }: Props = $props()

type MergedSpeaker = Omit<SpeakerInfo, 'samples'> & { key: string; samples: SpeakerSample[] }

// Один человек — одна карточка: кластеры с одинаковым именем (микрофон/система)
// объединяем, семплы склеиваем без дублей.
let mergedSpeakers = $derived.by((): MergedSpeaker[] => {
  const byKey = new Map<string, MergedSpeaker>()
  for (const spk of speakers) {
    const key = String(spk.matched_name || spk.name || 'Спикер')
      .trim()
      .toLowerCase()
    let own = spk.samples?.length ? spk.samples : spk.sample ? [spk.sample] : []
    if (own.length === 0 && transcript.utterances.length > 0) {
      own = transcript.utterances
        .filter((u) => (u.speaker || '') === (spk.name || ''))
        .slice(0, 3)
        .map((u) => {
          const end = u.end ?? u.start
          return {
            start: u.start,
            end,
            dur: Math.max(0, end - u.start),
            text: u.text,
            full_text: u.text,
            channel: u.channel,
          }
        })
    }
    const cur = byKey.get(key)
    if (!cur) {
      byKey.set(key, { ...spk, key, samples: [...own] })
      continue
    }
    // Одинаковые фразы приходят из микрофона и системы с разбегом в доли секунды.
    const seen = new Set(
      cur.samples.map((s) => (s.text || '').trim().toLowerCase()).filter(Boolean),
    )
    for (const s of own) {
      const text = (s.text || '').trim().toLowerCase()
      if (text && seen.has(text)) continue
      cur.samples.push(s)
      if (text) seen.add(text)
    }
    cur.utterances_count = (cur.utterances_count || 0) + (spk.utterances_count || 0)
    if (spk.matched) {
      cur.matched = true
      cur.matched_name = spk.matched_name || cur.matched_name
      cur.matched_pack_id = spk.matched_pack_id || cur.matched_pack_id
      cur.matched_pack_name = spk.matched_pack_name || cur.matched_pack_name
    }
    if (!cur.embedding && spk.embedding) cur.embedding = spk.embedding
    if ((!cur.candidates || cur.candidates.length === 0) && spk.candidates?.length) {
      cur.candidates = spk.candidates
    }
  }
  return [...byKey.values()].filter(
    (spk) => (spk.utterances_count ?? 0) > 0 || (spk.samples?.length ?? 0) > 0,
  )
})

let playingKey = $state('')
let sampleAudio: HTMLAudioElement | null = null

// Доли речи: у одного человека может быть несколько кластеров с одним именем
// (микрофон и система), поэтому строки метрик складываются по имени.
let shareByName = $derived.by((): Map<string, number> => {
  const out = new Map<string, number>()
  for (const m of metrics?.speakers ?? []) {
    const key = m.name.trim().toLowerCase()
    out.set(key, (out.get(key) ?? 0) + m.share)
  }
  return out
})

let shareById = $derived.by((): Map<string, number> => {
  const out = new Map<string, number>()
  for (const m of metrics?.speakers ?? []) {
    if (m.id) out.set(m.id, m.share)
  }
  return out
})

const speechShare = (spk: MergedSpeaker, displayName: string): number | null => {
  const byName = shareByName.get(displayName.trim().toLowerCase())
  if (byName !== undefined) return byName
  if (spk.id) {
    const byId = shareById.get(spk.id)
    if (byId !== undefined) return byId
  }
  return null
}

const sharePercent = (share: number): number => Math.round(Math.max(0, Math.min(1, share)) * 100)

const stopSample = (): void => {
  if (sampleAudio) {
    // Хендлеры глушим до abort: load() без src в части браузеров кидает error.
    sampleAudio.onended = sampleAudio.onpause = sampleAudio.onerror = null
    sampleAudio.pause()
    // Прерываем недокачанный запрос: без этого он догружается в фоне.
    sampleAudio.removeAttribute('src')
    sampleAudio.load()
  }
  playingKey = ''
}

// Фрагмент играет сразу по клику: сервер отдаёт короткий готовый WAV с нуля,
// поэтому не зависает на гигабайтном WAV и не срывается на #t=-перемотке в WebKitGTK.
const toggleSample = (key: string, start: number, end: number, channel?: number | null): void => {
  if (playingKey === key) {
    stopSample()
    return
  }
  stopSample()
  document.querySelectorAll<HTMLMediaElement>('audio, video').forEach((m) => {
    m.pause()
  })

  // Новый элемент на каждый клик: переиспользованный в WebKit иногда остаётся
  // на старом currentTime и играет файл с начала.
  const audio = new Audio()
  sampleAudio = audio
  audio.preload = 'auto'
  playingKey = key
  const done = (): void => {
    if (sampleAudio === audio) playingKey = ''
  }
  audio.onended = done
  audio.onpause = done
  audio.onerror = () => {
    done()
    toast('Не удалось воспроизвести фрагмент', 'error')
  }

  const ch = channel === null || channel === undefined ? '' : `&channel=${channel}`
  audio.src =
    `/api/media/snippet?file=${encPath(baseName(ui.currentTranscriptPath))}` +
    `&start=${start}&end=${Math.max(start, end)}${ch}`
  void audio.play().catch(() => {
    if (audio.paused) done()
  })
}

onDestroy(() => {
  sampleAudio?.pause()
  sampleAudio = null
})

const sampleDur = (s: SpeakerSample): number => s.dur ?? Math.max(0, s.end - s.start)

const bestSample = (list: SpeakerSample[]): SpeakerSample | undefined =>
  list.length > 0
    ? list.reduce((best, s) => (sampleDur(s) > sampleDur(best) ? s : best))
    : undefined

let savingKey = $state('')

const saveVoiceprint = async (
  spkKey: string,
  oldName: string,
  rawName: string,
  embedding: number[] | null | undefined,
  sample?: { start: number; end: number; channel?: number | null },
  targetPackId?: string,
): Promise<void> => {
  const finalName = rawName.trim()
  if (!finalName) {
    toast('Выберите человека из списка или впишите имя')
    return
  }
  savingKey = spkKey
  try {
    const hasEmb = Boolean(embedding && embedding.length > 0)
    const r = await fetch('/api/voiceprints/save', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        name: finalName,
        pack_id: targetPackId || undefined,
        embedding: hasEmb ? embedding : null,
        audio_file: ui.currentTranscriptPath,
        old_name: oldName,
        sample_start: sample?.start,
        sample_end: sample ? Math.max(sample.start, sample.end) : undefined,
        sample_channel: sample?.channel,
      }),
    })
    const d = await readJsonSafe<
      TranscriptData & { ok?: boolean; error?: string; voiceprint_saved?: boolean }
    >(r)
    if (d.ok) {
      stopSample()
      delete expandedCards[spkKey]
      delete inputValues[spkKey]
      delete cardPack[spkKey]
      delete showAltCandidates[spkKey]
      if (d.voiceprint_saved || hasEmb) {
        toast(`Голос спикера «${oldName}» привязан к «${finalName}». Текст обновлён.`)
      } else {
        toast(`Спикер «${oldName}» переименован в «${finalName}». Участник сохранён.`)
      }
      if (Array.isArray(d.utterances)) applyTranscriptState(d, ui.currentTranscriptPath)
      else emit('transcript-reload')
      emit('voiceprints-changed')
      await loadPeople()
    } else {
      toast(`Не удалось сохранить: ${d.error || 'неизвестная ошибка'}`, 'error')
    }
  } catch (e) {
    toast(`Сетевая ошибка: ${errText(e)}`, 'error')
  } finally {
    if (savingKey === spkKey) savingKey = ''
  }
}

const unmatchSpeaker = async (speakerName: string, spkKey: string): Promise<void> => {
  if (!ui.currentTranscriptPath || !speakerName) return
  try {
    const r = await fetch('/api/transcript/edit', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        audio_file: ui.currentTranscriptPath,
        old_speaker: speakerName,
        speaker: speakerName,
        unmatch: true,
      }),
    })
    const d = await readJsonSafe<TranscriptData & { ok?: boolean; error?: string }>(r)
    if (d.ok) {
      stopSample()
      delete expandedCards[spkKey]
      delete showAltCandidates[spkKey]
      delete inputValues[spkKey]
      delete cardPack[spkKey]
      toast(`Опознание спикера «${speakerName}» снято в этой записи`)
      if (Array.isArray(d.utterances)) applyTranscriptState(d, ui.currentTranscriptPath)
      else emit('transcript-reload')
    } else {
      toast(`Не удалось снять опознание: ${d.error || 'ошибка'}`, 'error')
    }
  } catch (e) {
    toast(`Сетевая ошибка: ${errText(e)}`, 'error')
  }
}

const detachSample = async (s: {
  start: number
  end: number
  channel?: number | null
}): Promise<void> => {
  if (!ui.currentTranscriptPath) return
  const utts = transcript.utterances
  const idx = utts.findIndex(
    (u) =>
      Math.abs(u.start - s.start) < 0.05 &&
      (s.channel == null || u.channel == null || u.channel === s.channel),
  )
  if (idx < 0) {
    toast('Не удалось найти реплику для открепления', 'error')
    return
  }
  const allSpeakers = new Set(utts.map((u) => u.speaker || ''))
  let newName = 'Новый собеседник'
  if (allSpeakers.has(newName)) {
    let num = 2
    while (allSpeakers.has(`Новый собеседник ${num}`)) num += 1
    newName = `Новый собеседник ${num}`
  }
  try {
    await editTranscript(ui.currentTranscriptPath, { index: idx, speaker: newName })
    toast(`Реплика вынесена в карточку «${newName}»`)
    await tick()
    const cards = Array.from(document.querySelectorAll<HTMLElement>('.speaker-card'))
    const targetCard =
      cards.find((c) => (c.querySelector('.speaker-name')?.textContent || '').trim() === newName) ||
      document.querySelector<HTMLElement>('.speaker-card:not(.matched)')
    targetCard?.scrollIntoView({ behavior: 'auto', block: 'nearest' })
    const input = targetCard?.querySelector<HTMLInputElement>('.assign-name-input')
    input?.focus()
  } catch (e) {
    toast(`Не удалось вынести реплику: ${errText(e)}`, 'error')
  }
}

let inputValues = $state<Record<string, string>>({})
let cardPack = $state<Record<string, string>>({})
let expandedCards = $state<Record<string, boolean>>({})
let showAltCandidates = $state<Record<string, boolean>>({})

// Набранное имя не должно переезжать на другую запись: ключ карточки —
// имя спикера, и в новой встрече он совпадает.
$effect(() => {
  void ui.currentTranscriptPath
  stopSample()
  inputValues = {}
  cardPack = {}
  expandedCards = {}
  showAltCandidates = {}
})

const isCardExpanded = (spk: MergedSpeaker): boolean => expandedCards[spk.key] ?? !spk.matched

const toggleCardExpanded = (spk: MergedSpeaker): void => {
  const next = !isCardExpanded(spk)
  expandedCards[spk.key] = next
  if (!next) {
    if (activeDropdown?.spkKey === spk.key) closeDropdown()
    if (playingKey.startsWith(`${spk.key}-`)) stopSample()
  }
}

const toggleAltCandidates = (key: string): void => {
  showAltCandidates[key] = !showAltCandidates[key]
}

type VisibleCandidate = { name: string; packId?: string; label: string }

const getVisibleCandidates = (spk: MergedSpeaker, displayName: string): VisibleCandidate[] => {
  const list = (spk.candidates ?? []).slice(0, 4).map((c) => {
    const name = Array.isArray(c) ? String(c[0]) : c.name
    const sim = Array.isArray(c) ? Number(c[1]) : c.similarity
    const packId = Array.isArray(c) ? undefined : c.pack_id
    const pSuffix = !Array.isArray(c) && c.pack_name ? ` (${c.pack_name})` : ''
    const label =
      typeof sim === 'number' && !Number.isNaN(sim)
        ? `${name}${pSuffix} · ${sim.toFixed(2)}`
        : `${name}${pSuffix}`
    return { name, packId, label }
  })
  if (!spk.matched) return list
  const cur = displayName.trim().toLowerCase()
  return list.filter((c) => c.name.trim().toLowerCase() !== cur)
}

const getCardValue = (key: string, fallback: string): string => {
  return inputValues[key] ?? fallback
}

const setCardValue = (key: string, val: string): void => {
  inputValues[key] = val
  delete cardPack[key]
}

const getCardPack = (key: string, currentVal?: string): string => {
  if (cardPack[key]) return cardPack[key]
  const val = (currentVal || '').trim().toLowerCase()
  if (val) {
    const match = peopleState.list.find((p) => p.name.toLowerCase() === val)
    if (match?.pack_id) return match.pack_id
  }
  return peopleState.packs[0]?.id || 'default'
}

type DropdownState = {
  spkKey: string
  x: number
  y: number
  w: number
}
let activeDropdown = $state<DropdownState | null>(null)
let dropdownEl = $state<HTMLElement | null>(null)

const openDropdownFor = async (key: string, anchorEl: HTMLElement): Promise<void> => {
  const card = anchorEl.closest<HTMLElement>('.speaker-card')
  const cardRect = card?.getBoundingClientRect()
  const rect = anchorEl.getBoundingClientRect()
  const estW = Math.max(270, cardRect ? cardRect.right - rect.left : rect.width)
  activeDropdown = {
    spkKey: key,
    x: Math.max(8, Math.min(rect.left, window.innerWidth - estW - 8)),
    y: rect.bottom + 4,
    w: estW,
  }
  await tick()
  if (dropdownEl && activeDropdown) {
    const r = dropdownEl.getBoundingClientRect()
    let { x, y } = activeDropdown
    if (r.right > window.innerWidth - 8) x = Math.max(8, x - (r.right - (window.innerWidth - 8)))
    if (r.bottom > window.innerHeight - 8) {
      const above = rect.top - r.height - 4
      y = above >= 8 ? above : Math.max(8, window.innerHeight - r.height - 8)
    }
    activeDropdown = { ...activeDropdown, x, y }
  }
}

const closeDropdown = (): void => {
  activeDropdown = null
}

let currentInputVal = $derived.by(() => {
  if (!activeDropdown) return ''
  const k = activeDropdown.spkKey
  return (inputValues[k] ?? mergedSpeakers.find((s) => s.key === k)?.matched_name ?? '').trim()
})

let filteredPeople = $derived.by(() => {
  if (!activeDropdown) return []
  const q = currentInputVal.toLowerCase()
  if (!q) return peopleState.list
  return peopleState.list.filter(
    (p) => p.name.toLowerCase().includes(q) || p.role?.toLowerCase().includes(q),
  )
})

let otherSpeakersInMeeting = $derived.by(() => {
  if (!activeDropdown) return []
  const activeKey = activeDropdown.spkKey
  const q = currentInputVal.toLowerCase()
  const peopleNames = new Set(peopleState.list.map((p) => p.name.toLowerCase()))
  return mergedSpeakers
    .filter((s) => s.key !== activeKey)
    .filter((s) => {
      const name = (s.matched_name || s.name || 'Спикер').trim()
      if (peopleNames.has(name.toLowerCase())) return false
      if (!q) return true
      return name.toLowerCase().includes(q)
    })
})

let showCreateOption = $derived.by(() => {
  if (!activeDropdown || !currentInputVal) return false
  const lower = currentInputVal.toLowerCase()
  const inPeople = peopleState.list.some((p) => p.name.toLowerCase() === lower)
  const inOther = otherSpeakersInMeeting.some(
    (s) => (s.matched_name || s.name || '').toLowerCase() === lower,
  )
  return !inPeople && !inOther
})

const selectPerson = (name: string, packId?: string): void => {
  if (!activeDropdown) return
  const k = activeDropdown.spkKey
  setCardValue(k, name)
  if (packId) {
    cardPack[k] = packId
  } else {
    const match = peopleState.list.find((p) => p.name.toLowerCase() === name.trim().toLowerCase())
    if (match?.pack_id) cardPack[k] = match.pack_id
    else delete cardPack[k]
  }
  closeDropdown()
}

const onInputKey = (e: KeyboardEvent, btn: HTMLButtonElement | null): void => {
  if (e.key === 'Escape' && activeDropdown) {
    e.preventDefault()
    e.stopPropagation()
    closeDropdown()
  } else if (e.key === 'Enter') {
    e.preventDefault()
    closeDropdown()
    if (btn && !btn.disabled) btn.click()
  }
}
</script>

{#snippet sampleRow(s: { start: number; end: number; text?: string; full_text?: string; channel?: number | null }, key: string)}
  <div class="sample-row">
    <button
      class="sample-play {playingKey === key ? 'playing' : ''}"
      title={playingKey === key ? 'Остановить фрагмент' : `Прослушать фрагмент: ${(s.text || '').slice(0, 80)}`}
      aria-label={playingKey === key ? 'Остановить фрагмент' : `Прослушать фрагмент: ${(s.text || '').slice(0, 60)}`}
      aria-pressed={playingKey === key}
      onclick={() => toggleSample(key, s.start, s.end ?? s.start, s.channel)}
    >
      {#if playingKey === key}
        <svg width="10" height="10" viewBox="0 0 12 12" aria-hidden="true">
          <rect x="2.4" y="2" width="2.8" height="8" rx="1" fill="currentColor" />
          <rect x="6.8" y="2" width="2.8" height="8" rx="1" fill="currentColor" />
        </svg>
      {:else}
        <svg width="11" height="11" viewBox="0 0 12 12" aria-hidden="true">
          <path d="M3.6 2.1v7.8L10.2 6z" fill="currentColor" />
        </svg>
      {/if}
    </button>
    <button
      type="button"
      class="sample-text"
      title={`Перейти к этой части записи: ${s.full_text || s.text || ''}`}
      onclick={() => {
        stopSample()
        onseek?.(s.start)
      }}
    >
      {fmtClockShort(s.start)} · «{s.text || ''}»
    </button>
    <button
      type="button"
      class="sample-detach-btn"
      title="Вынести эту реплику в отдельную карточку"
      onclick={() => void detachSample(s)}
    >
      Открепить
    </button>
  </div>
{/snippet}

<aside class="transcript-speakers">
  <div class="pane-title">Спикеры</div>
  <div class="speakers-deck">
    {#if mergedSpeakers.length === 0}
      <div class="empty-note">Спикеры появятся после расшифровки</div>
    {:else}
      {#each mergedSpeakers as spk (spk.key)}
        {@const matchedName = spk.matched_name || ''}
        {@const displayName = spk.matched_name || spk.name || 'Спикер'}
        {@const cardVal = getCardValue(spk.key, matchedName)}
        {@const expanded = isCardExpanded(spk)}
        {@const isSaving = savingKey === spk.key}
        {@const packChanged = cardPack[spk.key] !== undefined && cardPack[spk.key] !== (spk.matched_pack_id || '')}
        {@const canSave = !isSaving && cardVal.trim().length > 0 && (!spk.matched || cardVal.trim() !== matchedName.trim() || packChanged)}
        {@const meta = [
          spk.utterances_count ? `реплик: ${spk.utterances_count}` : '',
          expanded && spk.matched_pack_name ? spk.matched_pack_name : '',
        ].filter(Boolean).join(' • ')}
        {@const share = speechShare(spk, displayName)}
        {@const sharePct = share === null ? null : sharePercent(share)}
        <div
          class="speaker-card {spk.matched ? 'matched' : ''}"
          style={`--spk: ${speakerColor(displayName)}`}
        >
          <div class="speaker-header">
            <div class="speaker-top">
              <span class="speaker-name">{displayName}</span>
              <div class="speaker-top-actions">
                {#if !expanded && spk.utterances_count}
                  <span class="speaker-count" title={`Реплик: ${spk.utterances_count}`}>
                    {spk.utterances_count}
                  </span>
                {/if}
                {#if spk.matched}
                  <span
                    class="speaker-status ok"
                    title={typeof spk.similarity === 'number' ? `Сходство: ${spk.similarity.toFixed(2)}` : 'Опознан по голосу'}
                  >узнан</span>
                {/if}
                <button
                  type="button"
                  class="speaker-expand-btn"
                  aria-expanded={expanded}
                  title={expanded ? 'Свернуть карточку' : 'Развернуть карточку'}
                  aria-label={expanded ? `Свернуть ${displayName}` : `Развернуть ${displayName}`}
                  onclick={() => toggleCardExpanded(spk)}
                >
                  <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                    <polyline points="6 9 12 15 18 9"></polyline>
                  </svg>
                </button>
              </div>
            </div>
            {#if expanded && meta}
              <div class="speaker-meta">{meta}</div>
            {/if}
          </div>

          {#if sharePct !== null}
            <div class="speaker-share">
              <span class="speaker-share-track" aria-hidden="true">
                <span class="speaker-share-fill" style={`width: ${sharePct}%`}></span>
              </span>
              <span class="speaker-share-label">доля речи: {sharePct} %</span>
            </div>
          {/if}

          {#if expanded}
            {@const samples = [...spk.samples].sort((a, b) => a.start - b.start)}
            {@const visibleCandidates = getVisibleCandidates(spk, displayName)}
            {#if visibleCandidates.length > 0}
              {#if !spk.matched}
                <div class="assign-label">Похожие голоса:</div>
              {:else}
                <button
                  type="button"
                  class="btn-alt-candidates"
                  aria-expanded={Boolean(showAltCandidates[spk.key])}
                  onclick={() => toggleAltCandidates(spk.key)}
                >
                  {showAltCandidates[spk.key] ? 'Скрыть похожие голоса' : `Похожие голоса (${visibleCandidates.length})`}
                </button>
              {/if}
              {#if !spk.matched || showAltCandidates[spk.key]}
                <div class="candidates">
                  {#each visibleCandidates as c (`${c.name}\0${c.packId ?? ''}`)}
                    <button
                      type="button"
                      class="candidate"
                      title="Подставить это имя"
                      onclick={() => {
                        setCardValue(spk.key, c.name)
                        if (c.packId) cardPack[spk.key] = c.packId
                        closeDropdown()
                      }}
                    >
                      {c.label}
                    </button>
                  {/each}
                </div>
              {/if}
            {/if}

            {#if samples.length > 0}
              <div class="speaker-samples">
                {#each samples.slice(0, 3) as s, i (`${s.start}-${i}`)}
                  {@render sampleRow(s, `${spk.key}-${i}-${s.start}`)}
                {/each}
              </div>
            {/if}

            <div class="assign-row">
              <div class="assign-input-wrap">
                <input
                  class="assign-name-input"
                  role="combobox"
                  aria-expanded={activeDropdown?.spkKey === spk.key}
                  aria-controls="speaker-select-listbox"
                  aria-haspopup="listbox"
                  placeholder="Имя участника"
                  value={cardVal}
                  autocomplete="off"
                  aria-label="Имя человека"
                  oninput={(e) => {
                    setCardValue(spk.key, e.currentTarget.value)
                    const wrap = e.currentTarget.closest<HTMLElement>('.assign-input-wrap')
                    if (wrap) void openDropdownFor(spk.key, wrap)
                  }}
                  onfocus={(e) => {
                    const wrap = e.currentTarget.closest<HTMLElement>('.assign-input-wrap')
                    if (wrap) void openDropdownFor(spk.key, wrap)
                  }}
                  onclick={(e) => {
                    const wrap = e.currentTarget.closest<HTMLElement>('.assign-input-wrap')
                    if (wrap) void openDropdownFor(spk.key, wrap)
                  }}
                  onkeydown={(e) => {
                    const card = e.currentTarget.closest('.speaker-card')
                    const btn = card?.querySelector<HTMLButtonElement>('.btn-save-voiceprint') ?? null
                    onInputKey(e, btn)
                  }}
                />
                <button
                  type="button"
                  class="assign-chevron-btn"
                  title="Показать список участников"
                  aria-label="Показать список участников"
                  tabindex="-1"
                  onclick={(e) => {
                    e.stopPropagation()
                    const wrap = e.currentTarget.closest<HTMLElement>('.assign-input-wrap')
                    if (activeDropdown?.spkKey === spk.key) {
                      closeDropdown()
                    } else if (wrap) {
                      void openDropdownFor(spk.key, wrap)
                    }
                  }}
                >
                  <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                    <polyline points="6 9 12 15 18 9"></polyline>
                  </svg>
                </button>
              </div>
              <button
                type="button"
                class="btn-primary btn-sm btn-save-voiceprint"
                disabled={!canSave}
                title={canSave ? 'Сохранить голос за этим человеком и обновить текст' : 'Выберите или введите имя'}
                onclick={() => {
                  const best = bestSample(spk.samples)
                  void saveVoiceprint(
                    spk.key,
                    spk.name,
                    cardVal,
                    spk.embedding ?? null,
                    best
                      ? { start: best.start, end: best.end, channel: best.channel }
                      : undefined,
                    getCardPack(spk.key, cardVal),
                  )
                }}
              >
                {spk.matched ? 'Обновить' : 'Запомнить'}
              </button>
            </div>
            {#if spk.matched}
              <button
                type="button"
                class="btn-unmatch-link"
                onclick={() => void unmatchSpeaker(spk.name || displayName, spk.key)}
              >
                Снять опознание в этой записи
              </button>
            {/if}
          {/if}
        </div>
      {/each}
    {/if}
  </div>

  {#if activeDropdown}
    <button
      type="button"
      class="speaker-popover-backdrop"
      aria-label="Закрыть список"
      onclick={closeDropdown}
    ></button>
    <div
      id="speaker-select-listbox"
      class="speaker-select-popover"
      role="listbox"
      aria-label="Выбор участника"
      bind:this={dropdownEl}
      style={`left: ${activeDropdown.x}px; top: ${activeDropdown.y}px; width: ${activeDropdown.w}px`}
    >
      {#if showCreateOption}
        <button
          type="button"
          class="speaker-select-item is-create"
          title={`Запомнить «${currentInputVal}»`}
          onclick={() => selectPerson(currentInputVal)}
        >
          <span class="speaker-select-item-left">
            <svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
              <line x1="12" y1="5" x2="12" y2="19"></line>
              <line x1="5" y1="12" x2="19" y2="12"></line>
            </svg>
            <span class="speaker-select-item-name">Запомнить «{currentInputVal}»</span>
          </span>
        </button>
      {/if}

      {#if filteredPeople.length > 0}
        <div class="speaker-select-section-title">Участники из базы</div>
        {#each filteredPeople as p (`${p.name}\0${p.pack_id ?? ''}`)}
          <button
            type="button"
            class="speaker-select-item"
            title={p.role ? `${p.name} - ${p.role}` : p.name}
            onclick={() => selectPerson(p.name, p.pack_id)}
          >
            <span class="speaker-select-item-left">
              <span class="speaker-select-item-dot" style={`background: ${speakerColor(p.name)}`}></span>
              <span class="speaker-select-item-name">{p.name}</span>
            </span>
            <span class="speaker-select-item-sub">
              {p.role ? `${p.role} · ` : ''}{p.pack_name || (p.is_external ? 'Гость' : 'Основной профиль')}
            </span>
          </button>
        {/each}
      {/if}

      {#if otherSpeakersInMeeting.length > 0}
        <div class="speaker-select-section-title">Спикеры встречи</div>
        {#each otherSpeakersInMeeting as s (s.key)}
          {@const sName = s.matched_name || s.name || 'Спикер'}
          <button
            type="button"
            class="speaker-select-item"
            title={s.utterances_count ? `${sName} - ${s.utterances_count} реплик` : sName}
            onclick={() => selectPerson(sName)}
          >
            <span class="speaker-select-item-left">
              <span class="speaker-select-item-dot" style={`background: ${speakerColor(sName)}`}></span>
              <span class="speaker-select-item-name">{sName}</span>
            </span>
            {#if s.utterances_count}
              <span class="speaker-select-item-sub">{s.utterances_count} реплик</span>
            {/if}
          </button>
        {/each}
      {/if}

      {#if !showCreateOption && filteredPeople.length === 0 && otherSpeakersInMeeting.length === 0}
        <div class="speaker-select-empty">Ничего не найдено</div>
      {/if}
    </div>
  {/if}
</aside>

<style>
  .speaker-share {
    display: flex;
    align-items: center;
    gap: 8px;
    min-width: 0;
  }

  .speaker-share-track {
    flex: 1;
    height: 3px;
    border-radius: var(--radius-pill);
    background: rgba(15, 30, 51, 0.09);
    overflow: hidden;
  }

  .speaker-share-fill {
    display: block;
    height: 100%;
    border-radius: inherit;
    background: var(--spk);
  }

  .speaker-share-label {
    flex-shrink: 0;
    font-size: 10.5px;
    line-height: 1.3;
    color: var(--text-faint);
    font-variant-numeric: tabular-nums;
  }

  .speaker-top-actions {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    flex-shrink: 0;
  }

  .speaker-count {
    font-size: 11px;
    color: var(--text-faint);
    font-variant-numeric: tabular-nums;
  }

  .speaker-expand-btn {
    width: 22px;
    height: 22px;
    border: none;
    border-radius: 6px;
    background: transparent;
    color: var(--text-faint);
    cursor: pointer;
    display: inline-flex;
    align-items: center;
    justify-content: center;
    transition:
      background 120ms ease,
      color 120ms ease;
  }

  .speaker-expand-btn:hover {
    background: rgba(15, 30, 51, 0.06);
    color: var(--text-primary);
  }

  .speaker-expand-btn:focus-visible,
  .btn-alt-candidates:focus-visible,
  .btn-unmatch-link:focus-visible {
    outline: 2px solid var(--accent-blue);
    outline-offset: 2px;
  }

  .speaker-expand-btn svg {
    transition: transform 160ms var(--ease-spring);
  }

  .speaker-expand-btn[aria-expanded='true'] svg {
    transform: rotate(180deg);
  }

  .btn-alt-candidates,
  .btn-unmatch-link {
    align-self: flex-start;
    border: none;
    background: transparent;
    padding: 3px 0;
    min-height: 24px;
    border-radius: 4px;
    font-size: 11px;
    font-weight: 600;
    color: var(--accent-blue);
    cursor: pointer;
  }

  .btn-unmatch-link {
    font-weight: 500;
    color: var(--text-faint);
  }

  .btn-alt-candidates:hover {
    text-decoration: underline;
  }

  .btn-unmatch-link:hover {
    color: var(--accent-rec);
  }
</style>
