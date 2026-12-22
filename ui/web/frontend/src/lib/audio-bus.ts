let active: HTMLMediaElement | null = null
let activeStop: (() => void) | null = null

export const claimAudio = (audio: HTMLMediaElement, onStop?: () => void): void => {
  if (active && active !== audio) {
    const prevStop = activeStop
    active.pause()
    prevStop?.()
  }
  active = audio
  activeStop = onStop ?? null
}

export const releaseAudio = (audio: HTMLMediaElement): void => {
  if (active === audio) {
    active = null
    activeStop = null
  }
}

export const pauseActiveAudio = (except?: HTMLMediaElement): void => {
  if (except && active === except) return
  const prevStop = activeStop
  active?.pause()
  active = null
  activeStop = null
  prevStop?.()
}
