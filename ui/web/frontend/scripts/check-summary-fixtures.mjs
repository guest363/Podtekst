import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const dir = join(dirname(fileURLToPath(import.meta.url)), '../src/lib/fixtures')
const read = (name) => JSON.parse(readFileSync(join(dir, name), 'utf8'))

const artifact = read('summary-artifact.golden.json')
const record = read('summary-record.golden.json')

assert.equal(record.id, artifact.id)
assert.equal(record.source_rev, artifact.source.rev)
assert.equal(record.sections.length, artifact.summary.sections.length)
assert.ok(record.markdown.startsWith('#'))
console.log(`summary fixtures: ok (${record.sections.length} sections)`)
