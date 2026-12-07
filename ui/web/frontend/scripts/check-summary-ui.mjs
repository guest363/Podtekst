import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import nodeModule, { createRequire } from 'node:module'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { compile, compileModule } from 'svelte/compiler'
import { render } from 'svelte/server'

const root = join(dirname(fileURLToPath(import.meta.url)), '..')
const require = createRequire(import.meta.url)
const ts = require('typescript')

const transpileTs = (filePath) => {
  const source = readFileSync(filePath, 'utf8')
  return ts.transpileModule(source, {
    compilerOptions: { module: ts.ModuleKind.ESNext, target: ts.ScriptTarget.ES2022 },
    fileName: filePath,
  }).outputText
}

const uiModUrl = `data:text/javascript;base64,${Buffer.from(
  transpileTs(join(root, 'src/lib/summary-ui.ts')),
).toString('base64')}`
const { summaryErrorText, summaryItemConfidenceNote, summaryLowMemoryText } = await import(uiModUrl)

assert.equal(
  summaryLowMemoryText(),
  'Для модели нужно не меньше 16 ГБ ОЗУ и около 8,0 ГБ свободно. Закройте приложения и повторите.',
)
assert.equal(
  summaryLowMemoryText({ min_system_ram_mb: 16384, min_free_ram_mb: 8192 }),
  'Для модели нужно не меньше 16 ГБ ОЗУ и около 8,0 ГБ свободно. Закройте приложения и повторите.',
)
assert.equal(
  summaryLowMemoryText({ min_system_ram_mb: 12288, min_free_ram_mb: 6656 }),
  'Для модели нужно не меньше 12 ГБ ОЗУ и около 6,5 ГБ свободно. Закройте приложения и повторите.',
)
assert.equal(
  summaryErrorText('low_memory'),
  'Для модели нужно не меньше 16 ГБ ОЗУ и около 8,0 ГБ свободно. Закройте приложения и повторите.',
)
assert.equal(summaryErrorText('model_corrupt'), 'Модель итогов повреждена. Скачайте её заново.')

assert.equal(summaryItemConfidenceNote({ text: 'Пункт без поля.', role: 'plain' }), undefined)
assert.equal(
  summaryItemConfidenceNote({ text: 'Высокая уверенность.', role: 'plain', confidence: 'high' }),
  undefined,
)
assert.equal(
  summaryItemConfidenceNote({
    text: 'Высокая уверенность.',
    role: 'plain',
    confidence: 'high',
    confidence_note: 'Лишняя заметка',
  }),
  undefined,
)
assert.equal(
  summaryItemConfidenceNote({ text: 'Умеренная.', role: 'decision', confidence: 'low' }),
  'Умеренная уверенность — проверьте исходные реплики',
)
assert.equal(
  summaryItemConfidenceNote({
    text: 'Умеренная.',
    role: 'task',
    confidence: 'low',
    confidence_note: null,
  }),
  'Умеренная уверенность — проверьте исходные реплики',
)
assert.equal(
  summaryItemConfidenceNote({
    text: 'Умеренная.',
    role: 'task',
    confidence: 'low',
    confidence_note: '   ',
  }),
  'Умеренная уверенность — проверьте исходные реплики',
)
assert.equal(
  summaryItemConfidenceNote({
    text: 'Умеренная.',
    role: 'task',
    confidence: 'low',
    confidence_note: 'Подтверждено косвенно по контексту',
  }),
  'Подтверждено косвенно по контексту',
)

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
assert.ok(lowIdx >= 0, 'отсутствует стиль .summary-item.is-low-confidence')
assert.ok(activeIdx > lowIdx, '.is-active должен перекрывать .is-low-confidence')
assert.ok(playingIdx > activeIdx, '.is-playing должен перекрывать .is-active и .is-low-confidence')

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
        const p = fileURLToPath(url)
        return { format: 'module', source: transpileTs(p), shortCircuit: true }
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
  const { body } = render(SummaryResult, {
    props: {
      record: {
        id: 'sum-synthetic-1',
        job_id: 'job-synthetic-1',
        file: 'records/synthetic-01.json',
        preset_id: 'meeting',
        preset_label: 'Встреча',
        model_id: 'model-synthetic',
        model_title: 'Synthetic Model',
        created_at: '2026-11-07T10:00:00Z',
        duration_ms: 1000,
        source_rev: 'rev-synthetic',
        detail: 'normal',
        language: 'ru',
        output_language: 'ru',
        sections: [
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
                confidence_note: 'Уточнить формулировку по репликам',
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
              {
                text: 'Воспроизводимый пункт.',
                role: 'plain',
                confidence: 'low',
                source_turns: [1],
              },
            ],
          },
        ],
        markdown: '# Итоги',
        truncated: false,
        warnings: [],
        schema: 'podtekst.summary/v1',
        schema_minor: 2,
      },
      utterances: [
        { start: 1, end: 3, speaker: 'Спикер 1', text: 'Синтетическая реплика один.' },
        { start: 4, end: 6, speaker: 'Спикер 2', text: 'Синтетическая реплика два.' },
      ],
      activeEvidenceKey: 'brief:4',
      playingEvidenceKey: 'brief:5',
      stale: false,
      onregenerate: () => {},
      onupdate: () => {},
      onchange: () => {},
      oncopy: () => {},
      onexport: () => {},
    },
  })

  const items = body.match(/<li[\s\S]*?<\/li>/g) ?? []
  assert.equal(items.length, 6)

  assert.ok(!items[0].includes('is-low-confidence'))
  assert.ok(!items[0].includes('data-confidence'))
  assert.ok(!items[0].includes('title='))

  assert.ok(!items[1].includes('is-low-confidence'))
  assert.ok(items[1].includes('data-confidence="high"'))
  assert.ok(!items[1].includes('title='))

  assert.ok(items[2].includes('is-low-confidence'))
  assert.ok(items[2].includes('data-confidence="low"'))
  assert.ok(items[2].includes('title="Умеренная уверенность — проверьте исходные реплики"'))

  assert.ok(items[3].includes('has-evidence is-low-confidence'))
  assert.ok(items[3].includes('title="Уточнить формулировку по репликам"'))
  assert.ok(
    items[3].includes(
      'title="Уточнить формулировку по репликам · Подсветить реплики в расшифровке"',
    ),
  )

  assert.match(items[4], /class="[^"]*\bhas-evidence\b[^"]*\bis-low-confidence\b[^"]*\bis-active\b/)
  assert.match(
    items[5],
    /class="[^"]*\bhas-evidence\b[^"]*\bis-low-confidence\b[^"]*\bis-playing\b/,
  )

  const { confirmSensitive, generateSummary, pickPreset } = await import(
    '../src/lib/summary-actions.ts'
  )
  const { finishGenerating, loadSummary, sameRecording } = await import(
    '../src/lib/summary-load.ts'
  )
  const { summaryState } = await import('../src/lib/summary-state.svelte.ts')
  const { transcript } = await import('../src/lib/transcript.svelte.ts')

  assert.equal(sameRecording('/rec/2026/a.wav', '2026/a.wav'), true)
  assert.equal(sameRecording('C:\\rec\\2026\\a.wav', '2026/a.wav'), true)
  assert.equal(sameRecording('/rec/a.wav', '/rec/b.wav'), false)

  const posted = []
  const origFetch = globalThis.fetch
  const origEventSource = globalThis.EventSource
  globalThis.EventSource = class {
    close() {}
  }
  globalThis.fetch = async (url, init) => {
    if (String(url) === '/api/summary/generate') {
      posted.push(JSON.parse(String(init?.body ?? '{}')))
      return new Response(JSON.stringify({ ok: true, job_id: 'job-test', started: true }), {
        status: 202,
        headers: { 'Content-Type': 'application/json' },
      })
    }
    throw new Error(`unexpected fetch: ${url}`)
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
  const fakeRecord = {
    id: 'sum-1',
    job_id: 'job-prev',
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
    sections: [],
    markdown: '# Итоги',
    truncated: false,
    warnings: [],
    schema: 'podtekst.summary/v1',
    schema_minor: 2,
  }

  try {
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

    // 1. «Собрать заново» для свежего чувствительного шаблона не должен терять force.
    summaryState.phase = 'result'
    summaryState.record = fakeRecord
    await generateSummary('legal', { force: true })
    assert.equal(summaryState.phase, 'confirm-sensitive')
    confirmSensitive()
    await flush()
    finishGenerating()
    assert.equal(posted.at(-1)?.force, true)
    assert.equal(posted.at(-1)?.confirm_sensitive, true)

    // 2. Повторный выбор того же чувствительного шаблона из списка тоже идёт с force.
    summaryState.phase = 'result'
    summaryState.record = fakeRecord
    await pickPreset('legal')
    assert.equal(summaryState.phase, 'confirm-sensitive')
    confirmSensitive()
    await flush()
    finishGenerating()
    assert.equal(posted.at(-1)?.force, true)
    assert.equal(posted.at(-1)?.confirm_sensitive, true)

    // 3. Первая сборка чувствительного шаблона без готовых итогов остаётся без force.
    summaryState.phase = 'suggest'
    summaryState.record = null
    await pickPreset('legal')
    assert.equal(summaryState.phase, 'confirm-sensitive')
    confirmSensitive()
    await flush()
    finishGenerating()
    assert.equal(posted.at(-1)?.force, false)
    assert.equal(posted.at(-1)?.confirm_sensitive, true)

    // 4. d.source_rev главнее устаревшего transcript.rev, а last_error восстанавливает потерянную ошибку SSE.
    transcript.rev = 'stale-rev'
    summaryState.file = 'records/synthetic-01.wav'
    summaryState.generating = true
    summaryState.jobId = 'job-lost'
    summaryState.phase = 'generating'
    globalThis.fetch = async (url) => {
      if (String(url).startsWith('/api/summary?')) {
        return new Response(
          JSON.stringify({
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
          }),
          { status: 200, headers: { 'Content-Type': 'application/json' } },
        )
      }
      if (String(url) === '/api/summary/presets') {
        return new Response(
          JSON.stringify({ ok: true, catalog_version: 2, presets: [sensitivePreset] }),
          {
            status: 200,
            headers: { 'Content-Type': 'application/json' },
          },
        )
      }
      throw new Error(`unexpected fetch: ${url}`)
    }
    await loadSummary('records/synthetic-01.wav', { silent: true })
    assert.equal(summaryState.sourceRev, 'fresh-disk-rev')
    assert.equal(summaryState.phase, 'error')
    assert.equal(summaryState.error?.code, 'timeout')

    // 5. Переключение файла во время POST /api/summary/generate не портит состояние нового файла.
    let resolveGenerate
    globalThis.fetch = async (url) => {
      if (String(url) === '/api/summary/generate') {
        return await new Promise((resolve) => {
          resolveGenerate = () =>
            resolve(
              new Response(JSON.stringify({ ok: false, code: 'oom', error: 'oom' }), {
                status: 500,
                headers: { 'Content-Type': 'application/json' },
              }),
            )
        })
      }
      throw new Error(`unexpected fetch: ${url}`)
    }
    summaryState.file = 'records/file-a.wav'
    summaryState.sourceRev = 'rev-a'
    summaryState.phase = 'suggest'
    summaryState.error = null
    const pending = generateSummary('legal', { confirmSensitive: true })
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
    finishGenerating()
    globalThis.fetch = origFetch
    globalThis.EventSource = origEventSource
  }
}

console.log('summary ui: OK')
