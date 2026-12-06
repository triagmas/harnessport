import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, mkdirSync, writeFileSync, rmSync, symlinkSync, realpathSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createAdapter } from '../adapter.mjs'
import { sdk } from './fixtures.mjs'

const ENV = 'env-pi'
const INSTALL = 'pi-install'

function entry(id, parentId, message, timestamp = '2026-01-01T00:00:00.000Z') {
  return { type: 'message', id, parentId, timestamp, message }
}

function makeRoot() {
  const root = mkdtempSync(join(tmpdir(), 'hp-pi-'))
  const project = join(root, '--proj--')
  mkdirSync(project)
  const header = { type: 'session', version: 3, id: 'session-branch', timestamp: '2026-01-01T00:00:00.000Z', cwd: '/work/proj' }
  const entries = [
    header,
    { type: 'model_change', id: 'mc', parentId: null, timestamp: '2026-01-01T00:00:00.000Z', provider: 'p', modelId: 'm' },
    entry('m1', 'mc', { role: 'user', content: [{ type: 'text', text: 'q1' }] }),
    entry('m2', 'm1', { role: 'assistant', content: [{ type: 'text', text: 'a1' }] }),
    entry('m3', 'm2', { role: 'user', content: [{ type: 'text', text: 'branch-q' }] }),
    entry('m4', 'm2', { role: 'user', content: [{ type: 'text', text: 'branch-2' }] }),
  ]
  writeFileSync(join(project, 'session-branch.jsonl'), entries.map(item => JSON.stringify(item)).join('\n') + '\n')
  // Вторая ветка от m2.
  const branchFile = join(project, 'session-two.jsonl')
  const entries2 = [
    { type: 'session', version: 3, id: 'session-two', timestamp: '2026-01-02T00:00:00.000Z', cwd: '/work/proj' },
    entry('b1', null, { role: 'user', content: [{ type: 'text', text: 'hello' }] }),
  ]
  writeFileSync(branchFile, entries2.map(item => JSON.stringify(item)).join('\n') + '\n')
  writeFileSync(join(project, 'corrupt.jsonl'), '{bad json\n')
  return root
}

function ref(native = 'session-branch', env = ENV, installation = INSTALL) {
  return {
    installation: { environment_id: env, engine_id: 'pi', installation_id: installation },
    native_session_id: native,
    project_id: null,
  }
}

test('listSessions нормализует только разрешённый корень', async () => {
  const root = makeRoot()
  const adapter = createAdapter({ sdk, sessionsRoot: root, installationId: INSTALL })
  const result = await adapter.listSessions({}, { environment_id: ENV })
  assert.deepEqual(result.sessions.map(s => s.native_session_id).sort(), ['session-branch', 'session-two'])
  assert.ok(result.sessions.every(s => s.installation.engine_id === 'pi' && s.installation.environment_id === ENV))
  assert.ok(result.sessions.every(s => s.installation.installation_id === INSTALL))
  assert.equal(result.mode, 'read-only')
  rmSync(root, { recursive: true, force: true })
})

test('getHistory сохраняет ветки и выбранный leaf', async () => {
  const root = makeRoot()
  const adapter = createAdapter({ sdk, sessionsRoot: root, installationId: INSTALL })
  const full = await adapter.getHistory({ sessionRef: ref() }, { environment_id: ENV })
  assert.equal(full.leaf_id, 'm4')
  assert.deepEqual(full.tree.map(node => node.id), ['mc', 'm1', 'm2', 'm3', 'm4'])
  assert.equal(full.branches.length, 1)
  assert.equal(full.branches[0].id, 'm2')
  assert.deepEqual(full.messages.map(m => m.blocks[0].text), ['q1', 'a1', 'branch-2'])

  const earlier = await adapter.getHistory({ sessionRef: ref(), leafId: 'm3' }, { environment_id: ENV })
  assert.equal(earlier.leaf_id, 'm3')
  assert.deepEqual(earlier.messages.map(m => m.blocks[0].text), ['q1', 'a1', 'branch-q'])
  assert.ok(earlier.entries.some(item => item.id === 'm4'), 'ветка m4 видна в дереве')
  rmSync(root, { recursive: true, force: true })
})

test('watchSession отдаёт bounded snapshot после cursor', async () => {
  const root = makeRoot()
  const adapter = createAdapter({ sdk, sessionsRoot: root, installationId: INSTALL })
  const first = await adapter.watchSession(
    { sessionRef: ref(), cursor: 'm1', maxEvents: 10 },
    { environment_id: ENV },
  )
  assert.deepEqual(first.events.map(event => event.id), ['m2', 'm3', 'm4'])
  assert.equal(first.cursor, 'm4')
  assert.equal(first.mode, 'file-snapshot')
  assert.equal(first.events[0].session_ref.native_session_id, 'session-branch')

  const limited = await adapter.watchSession(
    { sessionRef: ref(), maxEvents: 1 },
    { environment_id: ENV },
  )
  assert.equal(limited.events.length, 1)
  assert.equal(limited.cursor, 'm1')
  rmSync(root, { recursive: true, force: true })
})

test('чужой scope и неизвестная сессия отклоняются typed error', async () => {
  const root = makeRoot()
  const adapter = createAdapter({ sdk, sessionsRoot: root, installationId: INSTALL })
  await assert.rejects(
    () => adapter.getHistory({ sessionRef: ref('session-branch', 'env-other') }, { environment_id: ENV }),
    error => error.code === 'PERMISSION_REQUIRED',
  )
  await assert.rejects(
    () => adapter.getHistory({ sessionRef: ref('session-branch', ENV, 'other-install') }, { environment_id: ENV }),
    error => error.code === 'PERMISSION_REQUIRED',
  )
  await assert.rejects(
    () => adapter.getHistory({ sessionRef: ref('missing') }, { environment_id: ENV }),
    error => error.code === 'SESSION_NOT_FOUND',
  )
  await assert.rejects(
    () => adapter.sendMessage({}, { environment_id: ENV }),
    error => error.code === 'UNSUPPORTED',
  )
  rmSync(root, { recursive: true, force: true })
})

test('missing root fail-closed с NOT_INSTALLED, detect честный', async () => {
  const adapter = createAdapter({ sdk, sessionsRoot: join(tmpdir(), 'hp-pi-missing-does-not-exist') })
  const detect = await adapter.detect({ environment_id: ENV })
  assert.equal(detect.capabilities.find(c => c.name === 'session.read').supported, false)
  await assert.rejects(
    () => adapter.listSessions({}, { environment_id: ENV }),
    error => error.code === 'NOT_INSTALLED',
  )
})

test('discovery не читает симлинки наружу: canonical path до SDK', async t => {
  const root = makeRoot()
  const outside = mkdtempSync(join(tmpdir(), 'hp-pi-outside-'))
  writeFileSync(join(outside, 'outside.jsonl'),
    JSON.stringify({ type: 'session', version: 3, id: 'session-outside', timestamp: '2026-01-03T00:00:00.000Z', cwd: '/outside' }) + '\n'
    + JSON.stringify({ type: 'message', id: 'o1', parentId: null, timestamp: '2026-01-03T00:00:01.000Z', message: { role: 'user', content: [{ type: 'text', text: 'secret' }] } }) + '\n')
  try {
    symlinkSync(outside, join(root, '--outside--'), 'dir')
    symlinkSync(join(outside, 'outside.jsonl'), join(root, '--proj--', 'linked-outside.jsonl'))
  } catch (error) {
    t.skip(`symlink недоступен: ${error.code}`)
    rmSync(root, { recursive: true, force: true })
    rmSync(outside, { recursive: true, force: true })
    return
  }
  const calls = []
  class RecordingSessionManager extends sdk.SessionManager {
    static async listAll(dir) { calls.push(dir); return super.listAll(dir) }
  }
  const adapter = createAdapter({
    sessionsRoot: root,
    installationId: INSTALL,
    sdk: { SessionManager: RecordingSessionManager, buildSessionContext: sdk.buildSessionContext },
  })
  const result = await adapter.listSessions({}, { environment_id: ENV })
  assert.ok(!result.sessions.some(item => item.native_session_id === 'session-outside'))
  const outsideReal = realpathSync(outside)
  assert.ok(!calls.some(dir => realpathSync(dir) === outsideReal), 'SDK не должен получать каталог наружу')
  // Каталог с симлинк-файлом наружу не читается целиком (fail-closed).
  assert.ok(!calls.some(dir => dir.endsWith('--proj--')), 'проект с symlink-файлом наружу не читается')
  rmSync(root, { recursive: true, force: true })
  rmSync(outside, { recursive: true, force: true })
})
