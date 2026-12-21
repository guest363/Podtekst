let active: HTMLAudioElement | null = null
let activeStop: (() => void) | null = null

export const claimAudio = (audio: HTMLAudioElement, onStop?: () => void): void => {
  if (active && active !== audio) {
    const prevStop = activeStop
    active.pause()
    prevStop?.()
  }
  active = audio
  activeStop = onStop ?? null
}

export const releaseAudio = (audio: HTMLAudioElement): void => {
  if (active === audio) {
    active = null
    activeStop = null
  }
}

export const pauseActiveAudio = (): void => {
  const prevStop = activeStop
  active?.pause()
  active = null
  activeStop = null
  prevStop?.()
}
