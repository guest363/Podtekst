import type { SummaryItem, Utterance } from './api'
import { claimAudio, releaseAudio } from './audio-bus.ts'

export type SelectedEvidence = {
  key: string
  sectionId: string
  itemIndex: number
  text: string
  turns: number[]
  cursor: number
  scrollSeq: number
}

export type SnippetPlaybackState = {
  playingKey: string
  activeTurn: number
}

const STOP_WORDS = new Set([
  'также',
  'после',
  'перед',
  'через',
  'около',
  'между',
  'более',
  'менее',
  'когда',
  'чтобы',
  'который',
  'которая',
  'которые',
  'будет',
  'будут',
  'было',
  'были',
  'быть',
  'может',
  'можно',
  'нужно',
  'надо',
  'назначен',
  'срок',
  'назван',
  'about',
  'after',
  'before',
  'under',
  'which',
  'there',
  'their',
  'would',
  'should',
])

const tokenizeStems = (raw: string): Set<string> => {
  const normalized = raw
    .toLowerCase()
    .replace(/ё/g, 'е')
    .replace(/[^a-zа-я0-9\s-]/gi, ' ')
  const out = new Set<string>()
  for (const part of normalized.split(/\s+/)) {
    const word = part.replace(/^-+|-+$/g, '')
    if (word.length < 4 || STOP_WORDS.has(word)) continue
    out.add(word.length > 5 ? word.slice(0, 5) : word)
  }
  return out
}

export const resolveItemTurns = (item: SummaryItem, utterances: Utterance[]): number[] => {
  if (!utterances.length) return []
  if (Array.isArray(item.source_turns) && item.source_turns.length > 0) {
    const valid = [...new Set(item.source_turns)]
      .filter((idx) => Number.isInteger(idx) && idx >= 0 && idx < utterances.length)
      .sort((a, b) => a - b)
    if (valid.length > 0) return valid
  }

  const queryParts = [item.text]
  if (item.task?.assignee) queryParts.push(item.task.assignee)
  if (item.task?.deadline) queryParts.push(item.task.deadline)
  const queryStems = tokenizeStems(queryParts.join(' '))
  if (queryStems.size === 0) return []

  const scored: { idx: number; overlap: number }[] = []
  for (let i = 0; i < utterances.length; i += 1) {
    const u = utterances[i]
    if (!u.text?.trim()) continue
    const turnStems = tokenizeStems(`${u.speaker || ''} ${u.text}`)
    let overlap = 0
    for (const stem of queryStems) {
      if (turnStems.has(stem)) overlap += 1
    }
    if (overlap > 0) scored.push({ idx: i, overlap })
  }

  if (scored.length === 0) return []
  scored.sort((a, b) => b.overlap - a.overlap || a.idx - b.idx)
  const minOverlap = scored[0].overlap >= 2 ? 2 : 1
  return scored
    .filter((entry) => entry.overlap >= minOverlap)
    .slice(0, 3)
    .map((entry) => entry.idx)
    .sort((a, b) => a - b)
}

export const createSnippetQueue = (opts: {
  getFile: () => string
  getUtterances: () => Utterance[]
  onChange: (state: SnippetPlaybackState) => void
}): {
  toggle: (key: string, turns: number[], beforePlay?: () => void) => void
  stop: () => void
} => {
  let audio: HTMLAudioElement | null = null
  let activeKey = ''
  let queue: number[] = []
  let pos = 0
  let playToken = 0

  const ensureAudio = (): HTMLAudioElement => {
    if (audio) return audio
    audio = new Audio()
    audio.preload = 'auto'
    claimAudio(audio)
    return audio
  }

  const stop = (): void => {
    playToken += 1
    if (audio) {
      releaseAudio(audio)
      audio.onended = null
      audio.onerror = null
      audio.pause()
    }
    if (activeKey || queue.length > 0) {
      activeKey = ''
      queue = []
      pos = 0
      opts.onChange({ playingKey: '', activeTurn: -1 })
    }
  }

  const playNext = (token: number): void => {
    if (token !== playToken) return
    const file = opts.getFile()
    const utterances = opts.getUtterances()
    while (pos < queue.length) {
      const turnIdx = queue[pos]
      const u = utterances[turnIdx]
      if (!u || !file) {
        pos += 1
        continue
      }
      const rawEnd = u.end ?? utterances[turnIdx + 1]?.start ?? u.start + 3.0
      const start = Math.max(0, u.start - 0.12)
      const end = Math.max(u.start + 0.25, rawEnd + 0.18)
      const url = `/api/media/snippet?file=${encodeURIComponent(file)}&start=${start.toFixed(3)}&end=${end.toFixed(3)}`
      const player = ensureAudio()
      player.onended = () => {
        if (token !== playToken) return
        pos += 1
        playNext(token)
      }
      player.onerror = () => {
        if (token !== playToken) return
        pos += 1
        playNext(token)
      }
      player.src = url
      claimAudio(player)
      opts.onChange({ playingKey: activeKey, activeTurn: turnIdx })
      void player.play().catch(() => {
        if (token !== playToken) return
        stop()
      })
      return
    }
    stop()
  }

  const toggle = (key: string, turns: number[], beforePlay?: () => void): void => {
    if (activeKey === key) {
      stop()
      return
    }
    const valid = turns.filter((idx) => Number.isInteger(idx) && idx >= 0)
    if (valid.length === 0) return
    beforePlay?.()
    stop()
    activeKey = key
    queue = [...valid]
    pos = 0
    playToken += 1
    playNext(playToken)
  }

  return { toggle, stop }
}
