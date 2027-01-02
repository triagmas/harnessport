import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, mkdirSync, writeFileSync, rmSync, readFileSync, readdirSync, statSync, renameSync, symlinkSync, truncateSync } from 'node:fs'
import { zstdCompressSync } from 'node:zlib'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createAdapter } from '../adapter.mjs'
import { CodexSource } from '../sdk.mjs'

const ENV = 'env-codex'
const INSTALL = 'codex-install'

function makeRoot(id = 'codex-1') {
  const root = mkdtempSync(join(tmpdir(), 'hp-codex-'))
  mkdirSync(join(root, '2026', '01', '01'), { recursive: true })
  const file = join(root, '2026', '01', '01', `rollout-2026-01-01T00-00-00-${id}.jsonl`)
  const records = [
    { type: 'session_meta', ordinal: 0, timestamp: '2026-01-01T00:00:00.000Z', payload: { id, cwd: '/work', cli_version: '0.172.0', model_provider: 'openai' } },
    { type: 'response_item', ordinal: 1, timestamp: '2026-01-01T00:00:01.000Z', payload: { type: 'message', role: 'user', content: [{ type: 'input_text', text: 'hello' }] } },
    { type: 'response_item', ordinal: 2, timestamp: '2026-01-01T00:00:02.000Z', payload: { type: 'message', role: 'assistant', content: [{ type: 'output_text', text: 'hi' }] } },
    { type: 'turn_context', ordinal: 3, timestamp: '2026-01-01T00:00:03.000Z', payload: { model: 'gpt-5.2-codex' } },
  ]
  writeFileSync(file, records.map(r => JSON.stringify(r)).join('\n') + '\n')
  return { root, file }
}
function ref(id, environment = ENV) {
  return { installation: { environment_id: environment, engine_id: 'codex', installation_id: INSTALL }, native_session_id: id }
}

test('Codex list/history/watch read-only with binding', async () => {
  const { root } = makeRoot()
  const adapter = createAdapter({ sessionsRoot: root, environmentId: ENV, installationId: INSTALL })
  const detect = await adapter.detect({ environment_id: ENV })
  assert.ok(Array.isArray(detect))
  assert.equal(detect.find(c => c.name === 'session.read').supported, true)
  const listed = await adapter.listSessions({}, { environment_id: ENV })
  assert.equal(listed.sessions.length, 1)
  assert.equal(listed.sessions[0].installation.engine_id, 'codex')
  const history = await adapter.getHistory({ sessionRef: ref('codex-1') }, { environment_id: ENV })
  assert.equal(history.messages.length, 2)
  assert.equal(history.messages[0].role, 'user')
  assert.equal(history.model, 'gpt-5.2-codex')
  const page = await adapter.watchSession({ sessionRef: ref('codex-1'), maxEvents: 1 }, { environment_id: ENV })
  assert.equal(page.events.length, 1)
  const next = await adapter.watchSession({ sessionRef: ref('codex-1'), cursor: page.cursor }, { environment_id: ENV })
  assert.equal(next.events.length, 1)
  rmSync(root, { recursive: true, force: true })
})

test('Codex foreign scope, malformed session и unsupported send/resume', async () => {
  const { root, file } = makeRoot()
  const adapter = createAdapter({ sessionsRoot: root, environmentId: ENV, installationId: INSTALL })
  await assert.rejects(() => adapter.listSessions({}, { environment_id: 'env-other' }), e => e.code === 'PERMISSION_REQUIRED')
  await assert.rejects(() => adapter.getHistory({ sessionRef: ref('codex-1', 'env-other') }, { environment_id: ENV }), e => e.code === 'PERMISSION_REQUIRED')
  await assert.rejects(() => adapter.sendMessage({ sessionRef: ref('codex-1') }, { environment_id: ENV }), e => e.code === 'UNSUPPORTED')
  await assert.rejects(() => adapter.resumeSession({ sessionRef: ref('codex-1') }, { environment_id: ENV }), e => e.code === 'UNSUPPORTED')
  writeFileSync(file, readFileSync(file, 'utf8').split('\n').slice(0, -2).join('\n') + '\n{"broken"')
  await assert.rejects(() => adapter.getHistory({ sessionRef: ref('codex-1') }, { environment_id: ENV }), e => e.code === 'SESSION_NOT_FOUND' || e.code === 'ENGINE_ERROR')
  rmSync(root, { recursive: true, force: true })
})

test('Codex missing root is NOT_INSTALLED and detect false', async () => {
  const adapter = createAdapter({ sessionsRoot: join(tmpdir(), 'hp-codex-missing'), environmentId: ENV, installationId: INSTALL })
  const detect = await adapter.detect({ environment_id: ENV })
  assert.equal(detect.find(c => c.name === 'session.read').supported, false)
  await assert.rejects(() => adapter.listSessions({}, { environment_id: ENV }), e => e.code === 'NOT_INSTALLED')
})

test('Codex discovery не удерживает rollouts и общий byte budget работает', async () => {
  const { root } = makeRoot('codex-budget-1')
  const dir = join(root, '2026', '01', '02')
  mkdirSync(dir, { recursive: true })
  for (let i = 2; i <= 4; i += 1) {
    const records = [
      { type: 'session_meta', ordinal: 0, timestamp: '2026-01-01T00:00:00.000Z', payload: { id: `codex-budget-${i}`, cwd: '/work', cli_version: '0.172.0' } },
      { type: 'response_item', ordinal: 1, payload: { type: 'message', role: 'user', content: [{ type: 'input_text', text: 'x'.repeat(80) }] } },
    ]
    writeFileSync(join(dir, `rollout-2026-01-02T00-00-0${i}-codex-budget-${i}.jsonl`), records.map(r => JSON.stringify(r)).join('\n') + '\n')
  }
  const source = new CodexSource({ sessionsRoot: root })
  const files = await source.list()
  assert.ok(files.length >= 4)
  assert.ok(files.every(file => !('records' in file)), 'discovery хранит только metadata')
  assert.deepEqual(source.scanInfo(), { truncated: false, reason: null })
  const sizes = [
    statSync(join(root, '2026', '01', '01', 'rollout-2026-01-01T00-00-00-codex-budget-1.jsonl')).size,
    ...[2, 3, 4].map(i => statSync(join(dir, `rollout-2026-01-02T00-00-0${i}-codex-budget-${i}.jsonl`)).size),
  ]
  // Synthetic injected budget: discovery отдаёт bounded partial + явный reason
  // вместо неограниченного чтения или общего отказа.
  const budget = Math.max(...sizes)
  const adapter = createAdapter({ sessionsRoot: root, environmentId: ENV, installationId: INSTALL, limits: { max_scan_bytes: budget } })
  const listed = await adapter.listSessions({}, { environment_id: ENV })
  assert.ok(listed.sessions.length >= 1 && listed.sessions.length < files.length, `partial sessions: ${listed.sessions.length}/${files.length}`)
  assert.equal(listed.truncated, true)
  assert.equal(listed.reason, 'max_scan_bytes')
  assert.ok(listed.skipped && typeof listed.skipped === 'object')
  const detect = await adapter.detect({ environment_id: ENV })
  assert.equal(detect.find(c => c.name === 'session.read').supported, true)
  assert.equal(detect.find(c => c.name === 'session.read').limits.truncated, true)
  rmSync(root, { recursive: true, force: true })
})

test('zstd discovery читает только header; compressed multi-file budget', async () => {
  const root = mkdtempSync(join(tmpdir(), 'hp-codex-zst-'))
  const dir = join(root, '2026', '02', '01'); mkdirSync(dir, { recursive: true })
  const sizes = []
  for (let i = 1; i <= 4; i += 1) {
    const id = `codex-zst-${i}`
    const records = [
      { type: 'session_meta', ordinal: 0, timestamp: '2026-02-01T00:00:00.000Z', payload: { id, cwd: '/z', cli_version: '0.172.0' } },
      { type: 'response_item', ordinal: 1, payload: { type: 'message', role: 'user', content: [{ type: 'input_text', text: 'x'.repeat(4 * 1024 * 1024) }] } },
    ]
    const file = join(dir, `rollout-2026-02-01T00-00-0${i}-${id}.jsonl.zst`)
    writeFileSync(file, zstdCompressSync(Buffer.from(records.map(r => JSON.stringify(r)).join('\n') + '\n')))
    sizes.push(statSync(file).size)
  }
  // Полный rollout (4 MiB) не должен разворачиваться при discovery.
  const ok = createAdapter({ sessionsRoot: root, environmentId: ENV, installationId: INSTALL, limits: { max_expanded_bytes: 1024 } })
  const listed = await ok.listSessions({}, { environment_id: ENV })
  assert.equal(listed.sessions.length, 4)
  await assert.rejects(() => ok.getHistory({ sessionRef: listed.sessions[0] }, { environment_id: ENV }), e => e.code === 'ENGINE_ERROR')
  // Общий compressed budget останавливает обход до разворачивания всех файлов,
  // но возвращает bounded partial с явным reason, а не молча пустой/полный список.
  const budget = createAdapter({ sessionsRoot: root, environmentId: ENV, installationId: INSTALL, limits: { max_scan_bytes: Math.max(...sizes) } })
  const partial = await budget.listSessions({}, { environment_id: ENV })
  assert.ok(partial.sessions.length >= 1 && partial.sessions.length < 4, `partial zstd sessions: ${partial.sessions.length}`)
  assert.equal(partial.truncated, true)
  assert.equal(partial.reason, 'max_scan_bytes')
  const listedIds = new Set(partial.sessions.map(session => session.native_session_id))
  const unlisted = ['codex-zst-1', 'codex-zst-2', 'codex-zst-3', 'codex-zst-4'].find(id => !listedIds.has(id))
  assert.ok(unlisted, 'часть сессий должна остаться за бюджетом')
  await assert.rejects(
    () => budget.getHistory({ sessionRef: ref(unlisted) }, { environment_id: ENV }),
    e => e.code === 'ENGINE_ERROR' && /ограничена/.test(e.message),
  )
  rmSync(root, { recursive: true, force: true })
})

test('Codex cursor: rewrite, rotation, append, repeat, invalid', async () => {
  const { root, file } = makeRoot('codex-cursor')
  const adapter = createAdapter({ sessionsRoot: root, environmentId: ENV, installationId: INSTALL })
  const page = await adapter.watchSession({ sessionRef: ref('codex-cursor'), maxEvents: 1 }, { environment_id: ENV })
  assert.deepEqual(page.events.map(e => e.id), ['codex-cursor:1'])
  const repeat = await adapter.watchSession({ sessionRef: ref('codex-cursor'), cursor: page.cursor }, { environment_id: ENV })
  assert.deepEqual(repeat.events.map(e => e.id), ['codex-cursor:2'], 'repeat того же cursor стабилен')
  const next = await adapter.watchSession({ sessionRef: ref('codex-cursor'), cursor: page.cursor, maxEvents: 1 }, { environment_id: ENV })
  assert.equal(next.events.length, 1)

  // append сохраняет cursor
  const before = readFileSync(file, 'utf8')
  writeFileSync(file, before + JSON.stringify({ type: 'response_item', ordinal: 99, payload: { type: 'message', role: 'user', content: [{ type: 'input_text', text: 'later' }] } }) + '\n')
  const afterAppend = await adapter.watchSession({ sessionRef: ref('codex-cursor'), cursor: page.cursor }, { environment_id: ENV })
  assert.ok(afterAppend.events.length >= 2)

  // in-place rewrite prefix → gap
  writeFileSync(file, before.replace('hello', 'hello-rewritten'))
  await assert.rejects(() => adapter.watchSession({ sessionRef: ref('codex-cursor'), cursor: page.cursor }, { environment_id: ENV }), e => e.code === 'CURSOR_GAP')

  // rename replacement → gap
  const page2 = await adapter.watchSession({ sessionRef: ref('codex-cursor'), maxEvents: 1 }, { environment_id: ENV })
  const replacement = `${file}.new`
  writeFileSync(replacement, before)
  renameSync(replacement, file)
  await assert.rejects(() => adapter.watchSession({ sessionRef: ref('codex-cursor'), cursor: page2.cursor }, { environment_id: ENV }), e => e.code === 'CURSOR_GAP')

  // invalid ordinals
  for (const ordinal of [-1, 1.5, 1e9, '1']) {
    const raw = JSON.parse(Buffer.from(page2.cursor, 'base64url').toString('utf8'))
    raw.ordinal = ordinal
    const bad = Buffer.from(JSON.stringify(raw), 'utf8').toString('base64url')
    await assert.rejects(() => adapter.watchSession({ sessionRef: ref('codex-cursor'), cursor: bad }, { environment_id: ENV }), e => e.code === 'CURSOR_GAP')
  }
  rmSync(root, { recursive: true, force: true })
})

test('Codex duplicate id, symlink и oversize не выдают неоднозначный SessionRef', async () => {
  const { root, file } = makeRoot('codex-dup')
  const dir2 = join(root, '2026', '01', '03'); mkdirSync(dir2, { recursive: true })
  writeFileSync(join(dir2, 'rollout-2026-01-03T00-00-00-codex-dup.jsonl'), readFileSync(file, 'utf8'))
  if (process.platform !== 'win32') symlinkSync(file, join(dir2, 'rollout-link.jsonl'))
  const oversize = join(dir2, 'rollout-oversize.jsonl')
  writeFileSync(oversize, '')
  truncateSync(oversize, 64 * 1024 * 1024 + 1)
  const adapter = createAdapter({ sessionsRoot: root, environmentId: ENV, installationId: INSTALL })
  const listed = await adapter.listSessions({}, { environment_id: ENV })
  assert.equal(listed.sessions.length, 0, 'duplicate id не выдаётся')
  await assert.rejects(() => adapter.getHistory({ sessionRef: ref('codex-dup') }, { environment_id: ENV }), e => e.code === 'SESSION_NOT_FOUND')
  rmSync(root, { recursive: true, force: true })
})

test('Codex shared projection: duplicate ordinal, invalid content, oversized zstd skip', async () => {
  const root = mkdtempSync(join(tmpdir(), 'hp-codex-norm-'))
  const dir = join(root, '2026', '04', '01'); mkdirSync(dir, { recursive: true })
  const id = 'codex-norm'
  const records = [
    { type: 'session_meta', ordinal: 0, timestamp: '2026-04-01T00:00:00.000Z', payload: { id, cwd: '/n' } },
    { type: 'response_item', ordinal: 7, payload: { type: 'message', role: 'user', content: [{ type: 'input_text', text: 'a' }] } },
    { type: 'response_item', ordinal: 7, payload: { type: 'message', role: 'assistant', content: [{ type: 'output_text', text: 'b' }] } },
  ]
  const file = join(dir, `rollout-2026-04-01T00-00-00-${id}.jsonl`)
  writeFileSync(file, records.map(r => JSON.stringify(r)).join('\n') + '\n')
  const adapter = createAdapter({ sessionsRoot: root, environmentId: ENV, installationId: INSTALL })
  const history = await adapter.getHistory({ sessionRef: ref(id) }, { environment_id: ENV })
  assert.deepEqual(history.messages.map(m => m.id), [`${id}:1`, `${id}:2`])
  assert.equal(new Set(history.messages.map(m => m.id)).size, 2)
  const page = await adapter.watchSession({ sessionRef: ref(id) }, { environment_id: ENV })
  assert.deepEqual(page.events.map(e => e.id), [`${id}:1`, `${id}:2`])

  writeFileSync(file, [records[0], { type: 'response_item', ordinal: 1, payload: { type: 'message', role: 'user', content: 'bad' } }].map(r => JSON.stringify(r)).join('\n') + '\n')
  await assert.rejects(() => adapter.getHistory({ sessionRef: ref(id) }, { environment_id: ENV }), e => e.code === 'ENGINE_ERROR')
  await assert.rejects(() => adapter.watchSession({ sessionRef: ref(id) }, { environment_id: ENV }), e => e.code === 'ENGINE_ERROR')

  const zst = join(dir, 'rollout-2026-04-01T00-01-00-codex-zst-big.jsonl.zst')
  writeFileSync(zst, zstdCompressSync(Buffer.from(JSON.stringify(records[0]) + '\n')))
  const limited = createAdapter({ sessionsRoot: root, environmentId: ENV, installationId: INSTALL, limits: { max_file_bytes: 10 } })
  const listed = await limited.listSessions({}, { environment_id: ENV })
  assert.equal(listed.sessions.length, 0)
  rmSync(root, { recursive: true, force: true })
})

test('Codex empty zstd не течёт fd и не скрывает валидную сессию', async () => {
  const { root, file } = makeRoot('codex-empty-zst')
  const dir = join(root, '2026', '06', '01'); mkdirSync(dir, { recursive: true })
  writeFileSync(join(dir, 'rollout-empty.jsonl.zst'), Buffer.alloc(0))
  const adapter = createAdapter({ sessionsRoot: root, environmentId: ENV, installationId: INSTALL })
  const before = process.platform === 'linux' ? readdirSync('/proc/self/fd').length : null
  for (let i = 0; i < 25; i += 1) {
    const listed = await adapter.listSessions({}, { environment_id: ENV })
    assert.equal(listed.sessions.length, 1)
  }
  if (before !== null) assert.ok(readdirSync('/proc/self/fd').length - before <= 2, 'fd не должны накапливаться')
  rmSync(root, { recursive: true, force: true })
})
