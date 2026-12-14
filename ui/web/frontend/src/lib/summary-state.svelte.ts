import type {
  SummaryBlockReason,
  SummaryCapabilities,
  SummaryClassification,
  SummaryGpuStatus,
  SummaryLimits,
  SummaryModelInfo,
  SummaryPhase,
  SummaryPreset,
  SummaryRecord,
  SummaryRerankerInfo,
  SummarySettings,
  SummaryStateName,
} from './api'

type SummaryState = {
  file: string
  phase: SummaryPhase
  panelOpen: boolean
  presets: SummaryPreset[]
  classification: SummaryClassification | null
  chosenPresetId: string
  pendingPresetId: string
  pendingDowngrade: boolean
  pendingForce: boolean
  record: SummaryRecord | null
  sourceRev: string
  stale: boolean
  generating: boolean
  jobId: string
  stage: string
  pct: number
  elapsedSec: number
  note: string
  notice: string
  error: { code: string; message: string; scope: 'load' | 'generate' } | null
  model: SummaryModelInfo | null
  models: SummaryModelInfo[]
  reranker: SummaryRerankerInfo | null
  gpu: SummaryGpuStatus | null
  settings: SummarySettings | null
  qualitySupported: boolean
  blockReason: SummaryBlockReason | null
  stateName: SummaryStateName
  capabilities: SummaryCapabilities | null
  limits: SummaryLimits | null
}

export const summaryState: SummaryState = $state({
  file: '',
  phase: 'idle',
  panelOpen: false,
  presets: [],
  classification: null,
  chosenPresetId: '',
  pendingPresetId: '',
  pendingDowngrade: false,
  pendingForce: false,
  record: null,
  sourceRev: '',
  stale: false,
  generating: false,
  jobId: '',
  stage: '',
  pct: 0,
  elapsedSec: 0,
  note: '',
  notice: '',
  error: null,
  model: null,
  models: [],
  reranker: null,
  gpu: null,
  settings: null,
  qualitySupported: false,
  blockReason: null,
  stateName: 'missing',
  capabilities: null,
  limits: null,
})
