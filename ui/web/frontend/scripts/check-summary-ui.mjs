import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import nodeModule from 'node:module'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { compile, compileModule } from 'svelte/compiler'
import { render } from 'svelte/server'
import { transformWithOxc } from 'vite'

const root = join(dirname(fileURLToPath(import.meta.url)), '..')

const transpileTs = (filePath) =>
  nodeModule.stripTypeScriptTypes(readFileSync(filePath, 'utf8'), {
    mode: 'strip',
    sourceUrl: filePath,
  })

const { code: summaryUiCode } = await transformWithOxc(
  readFileSync(join(root, 'src/lib/summary-ui.ts'), 'utf8'),
  'summary-ui.ts',
)

const { summaryErrorText, summaryItemConfidenceNote, summaryLowMemoryText } = await import(
  `data:text/javascript;base64,${Buffer.from(summaryUiCode).toString('base64')}`
)

const DEFAULT_RAM =
  'Для модели нужно не меньше 16 ГБ ОЗУ и около 8,0 ГБ свободно. Закройте приложения и повторите.'
assert.equal(summaryLowMemoryText(), DEFAULT_RAM)
assert.equal(
  summaryLowMemoryText({ min_system_ram_mb: 12288, min_free_ram_mb: 6656 }),
  'Для модели нужно не меньше 12 ГБ ОЗУ и около 6,5 ГБ свободно. Закройте приложения и повторите.',
)
assert.equal(summaryErrorText('low_memory'), DEFAULT_RAM)

const LOW_FALLBACK = 'Умеренная уверенность — проверьте исходные реплики'
const noteCases = [
  [{ text: 'Пункт без поля.', role: 'plain' }, undefined],
  [{ text: 'Высокая.', role: 'plain', confidence: 'high', confidence_note: 'Лишняя' }, undefined],
  [{ text: 'Умеренная.', role: 'decision', confidence: 'low' }, LOW_FALLBACK],
  [{ text: 'Умеренная.', role: 'task', confidence: 'low', confidence_note: null }, LOW_FALLBACK],
  [{ text: 'Умеренная.', role: 'task', confidence: 'low', confidence_note: '   ' }, LOW_FALLBACK],
  [
    { text: 'Умеренная.', role: 'task', confidence: 'low', confidence_note: 'Косвенно' },
    'Косвенно',
  ],
]
for (const [item, expected] of noteCases) {
  assert.equal(summaryItemConfidenceNote(item), expected)
}

const sveltePath = join(root, 'src/components/summary-result.svelte')
const compiled = compile(readFileSync(sveltePath, 'utf8'), {
  filename: sveltePath,
  generate: 'server',
  css: 'external',
})
const css = compiled.css?.code ?? ''
const lowIdx = css.indexOf('.summary-item.is-low-confidence')
const activeIdx = css.indexOf('.summary-item.is-low-confidence.is-active')
const playingIdx = css.indexOf('.summary-item.is-low-confidence.is-playing')
assert.ok(lowIdx >= 0 && activeIdx > lowIdx && playingIdx > activeIdx)

const mkRecord = (sections = []) => ({
  id: 'sum-synthetic-1',
  job_id: 'job-synthetic-1',
  file: 'records/synthetic-01.wav',
  preset_id: 'legal',
  preset_label: 'Юридический разбор',
  model_id: 'model-synthetic',
  model_title: 'Synthetic Model',
  created_at: '2026-11-07T10:00:00Z',
  duration_ms: 1000,
  source_rev: 'rev-synthetic',
  detail: 'long',
  language: 'ru',
  output_language: 'ru',
  sections,
  markdown: '# Итоги',
  truncated: false,
  warnings: [],
  schema: 'podtekst.summary/v1',
  schema_minor: 2,
})

const jsonRes = (body, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } })

// registerHooks доступен с Node 22.15+: на более старом Node 20.19/22.12 не роняем check.
if (typeof nodeModule.registerHooks === 'function') {
  nodeModule.registerHooks({
    load(url, context, nextLoad) {
      if (url.endsWith('.svelte')) {
        const p = fileURLToPath(url)
        const { js } = compile(readFileSync(p, 'utf8'), {
          filename: p,
          generate: 'server',
          css: 'external',
        })
        return { format: 'module', source: js.code, shortCircuit: true }
      }
      if (url.endsWith('.svelte.ts')) {
        const p = fileURLToPath(url)
        const { js } = compileModule(transpileTs(p), { filename: p, generate: 'server' })
        return { format: 'module', source: js.code, shortCircuit: true }
      }
      if (url.endsWith('.ts')) {
        return { format: 'module', source: transpileTs(fileURLToPath(url)), shortCircuit: true }
      }
      return nextLoad(url, context)
    },
    resolve(specifier, context, nextResolve) {
      if (specifier.startsWith('.') && !/\.(svelte|ts|js|mjs)$/.test(specifier)) {
        return nextResolve(`${specifier}.ts`, context)
      }
      return nextResolve(specifier, context)
    },
  })

  const { default: SummaryResult } = await import('../src/components/summary-result.svelte')
  const noop = () => {}
  const { body } = render(SummaryResult, {
    props: {
      record: mkRecord([
        {
          id: 'brief',
          title: 'Кратко',
          role: 'plain',
          items: [
            { text: 'Пункт без поля уверенности.', role: 'plain' },
            { text: 'Пункт высокой уверенности.', role: 'plain', confidence: 'high' },
            { text: 'Пункт без заметки.', role: 'plain', confidence: 'low' },
            {
              text: 'Пункт с опорой.',
              role: 'decision',
              confidence: 'low',
              confidence_note: 'Уточнить по репликам',
              source_turns: [0],
            },
            {
              text: 'Активный пункт.',
              role: 'task',
              confidence: 'low',
              confidence_note: null,
              source_turns: [1],
              task: { assignee: null, deadline: 'до среды', deadline_source: 'extracted' },
            },
            { text: 'Воспроизводимый пункт.', role: 'plain', confidence: 'low', source_turns: [1] },
          ],
        },
      ]),
      utterances: [
        { start: 1, end: 3, speaker: 'Спикер 1', text: 'Синтетическая реплика один.' },
        { start: 4, end: 6, speaker: 'Спикер 2', text: 'Синтетическая реплика два.' },
      ],
      activeEvidenceKey: 'brief:4',
      playingEvidenceKey: 'brief:5',
      stale: false,
      onregenerate: noop,
      onupdate: noop,
      onchange: noop,
      oncopy: noop,
      onexport: noop,
    },
  })

  const items = body.match(/<li[\s\S]*?<\/li>/g) ?? []
  assert.equal(items.length, 6)
  assert.ok(!items[0].includes('is-low-confidence') && !items[0].includes('data-confidence'))
  assert.ok(!items[0].includes('title='))
  assert.ok(!items[1].includes('is-low-confidence') && items[1].includes('data-confidence="high"'))
  assert.ok(!items[1].includes('title='))
  assert.ok(items[2].includes('is-low-confidence') && items[2].includes('data-confidence="low"'))
  assert.ok(items[2].includes(`title="${LOW_FALLBACK}"`))
  assert.ok(items[3].includes('has-evidence is-low-confidence'))
  assert.ok(items[3].includes('title="Уточнить по репликам"'))
  assert.ok(items[3].includes('title="Уточнить по репликам · Подсветить реплики в расшифровке"'))
  assert.match(items[4], /class="[^"]*\bhas-evidence\b[^"]*\bis-low-confidence\b[^"]*\bis-active\b/)
  assert.match(
    items[5],
    /class="[^"]*\bhas-evidence\b[^"]*\bis-low-confidence\b[^"]*\bis-playing\b/,
  )

  const actions = await import('../src/lib/summary-actions.ts')
  const load = await import('../src/lib/summary-load.ts')
  const { summaryState } = await import('../src/lib/summary-state.svelte.ts')
  const { transcript } = await import('../src/lib/transcript.svelte.ts')

  assert.equal(load.sameRecording('/rec/2026/a.wav', '2026/a.wav'), true)
  assert.equal(load.sameRecording('C:\\rec\\2026\\a.wav', '2026/a.wav'), true)
  assert.equal(load.sameRecording('/rec/a.wav', '/rec/b.wav'), false)

  const posted = []
  const origFetch = globalThis.fetch
  const origEventSource = globalThis.EventSource
  globalThis.EventSource = class {
    close() {}
  }
  const flush = () => new Promise((r) => setTimeout(r, 0))
  const sensitivePreset = {
    id: 'legal',
    label: 'Юридический разбор',
    short: 'Тест',
    caution: 'Проверьте формулировки.',
    sections: ['brief'],
    sensitive: true,
  }
  const fakeRecord = mkRecord()

  try {
    globalThis.fetch = async (url, init) => {
      if (String(url) === '/api/summary/generate') {
        posted.push(JSON.parse(String(init?.body ?? '{}')))
        return jsonRes({ ok: true, job_id: 'job-test', started: true }, 202)
      }
      throw new Error(`unexpected fetch: ${url}`)
    }
    summaryState.file = 'records/synthetic-01.wav'
    summaryState.sourceRev = 'rev-synthetic'
    summaryState.presets = [sensitivePreset]
    summaryState.settings = {
      auto_suggest: true,
      default_preset: null,
      detail: 'long',
      classifier: 'heuristic',
      enabled: true,
      gpu: 'auto',
    }
    summaryState.model = { id: 'm', title: 'M', kind: 'summary', is_installed: true }
    summaryState.blockReason = null
    summaryState.stale = false

    const confirmCases = [
      ['result', fakeRecord, () => actions.generateSummary('legal', { force: true }), true],
      ['result', fakeRecord, () => actions.pickPreset('legal'), true],
      ['suggest', null, () => actions.pickPreset('legal'), false],
    ]
    for (const [phase, rec, trigger, expectedForce] of confirmCases) {
      summaryState.phase = phase
      summaryState.record = rec
      await trigger()
      assert.equal(summaryState.phase, 'confirm-sensitive')
      actions.confirmSensitive()
      await flush()
      load.finishGenerating()
      assert.equal(posted.at(-1)?.force, expectedForce)
      assert.equal(posted.at(-1)?.confirm_sensitive, true)
    }

    transcript.rev = 'stale-rev'
    summaryState.generating = true
    summaryState.jobId = 'job-lost'
    summaryState.phase = 'generating'
    globalThis.fetch = async (url) => {
      if (String(url).startsWith('/api/summary?')) {
        return jsonRes({
          ok: true,
          state: 'fresh',
          source_rev: 'fresh-disk-rev',
          summary: fakeRecord,
          classification: null,
          settings: summaryState.settings,
          model: summaryState.model,
          busy: null,
          active: null,
          last_error: { job_id: 'job-lost', code: 'timeout', phase: 'map', retryable: true },
          capabilities: { summary_supported: true, runtime: 'sidecar', classifier: 'heuristic' },
          limits: {
            max_chars: 100000,
            max_seconds: 3600,
            min_free_ram_mb: 6656,
            min_system_ram_mb: 12288,
            warn_chars: 80000,
          },
          block_reason: null,
        })
      }
      if (String(url) === '/api/summary/presets') {
        return jsonRes({ ok: true, catalog_version: 2, presets: [sensitivePreset] })
      }
      throw new Error(`unexpected fetch: ${url}`)
    }
    await load.loadSummary('records/synthetic-01.wav', { silent: true })
    assert.equal(summaryState.sourceRev, 'fresh-disk-rev')
    assert.equal(summaryState.phase, 'error')
    assert.equal(summaryState.error?.code, 'timeout')

    let resolveGenerate
    globalThis.fetch = async (url) => {
      if (String(url) === '/api/summary/generate') {
        return await new Promise((resolve) => {
          resolveGenerate = () => resolve(jsonRes({ ok: false, code: 'oom', error: 'oom' }, 500))
        })
      }
      throw new Error(`unexpected fetch: ${url}`)
    }
    summaryState.file = 'records/file-a.wav'
    summaryState.sourceRev = 'rev-a'
    summaryState.phase = 'suggest'
    summaryState.error = null
    const pending = actions.generateSummary('legal', { confirmSensitive: true })
    await flush()
    summaryState.file = 'records/file-b.wav'
    summaryState.phase = 'suggest'
    summaryState.generating = false
    resolveGenerate()
    await pending
    assert.equal(summaryState.file, 'records/file-b.wav')
    assert.equal(summaryState.phase, 'suggest')
    assert.equal(summaryState.error, null)
  } finally {
    load.finishGenerating()
    globalThis.fetch = origFetch
    globalThis.EventSource = origEventSource
  }
}

console.log('summary ui: OK')
