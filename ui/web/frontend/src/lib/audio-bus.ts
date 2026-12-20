let active: HTMLAudioElement | null = null

export const claimAudio = (audio: HTMLAudioElement): void => {
  if (active && active !== audio) active.pause()
  active = audio
}

export const releaseAudio = (audio: HTMLAudioElement): void => {
  if (active === audio) active = null
}

export const pauseActiveAudio = (): void => {
  active?.pause()
  active = null
}
