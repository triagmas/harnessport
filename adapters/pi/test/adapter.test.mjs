import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, mkdirSync, writeFileSync, readFileSync, rmSync, symlinkSync, realpathSync, truncateSync, renameSync, unlinkSync, opendirSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createAdapter } from '../adapter.mjs'
import { LIMITS } from '../sdk.mjs'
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
  const adapter = createAdapter({ sdk, sessionsRoot: root, environmentId: ENV, installationId: INSTALL })
  const result = await adapter.listSessions({}, { environment_id: ENV })
  assert.deepEqual(result.sessions.map(s => s.native_session_id).sort(), ['session-branch', 'session-two'])
  assert.ok(result.sessions.every(s => s.installation.engine_id === 'pi' && s.installation.environment_id === ENV))
  assert.ok(result.sessions.every(s => s.installation.installation_id === INSTALL))
  assert.equal(result.mode, 'read-only')
  assert.ok(result.skipped.malformed >= 1, 'битый JSONL явно учтён, а не молча пропущен')
  rmSync(root, { recursive: true, force: true })
})

test('getHistory сохраняет ветки и выбранный leaf', async () => {
  const root = makeRoot()
  const adapter = createAdapter({ sdk, sessionsRoot: root, environmentId: ENV, installationId: INSTALL })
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
  const adapter = createAdapter({ sdk, sessionsRoot: root, environmentId: ENV, installationId: INSTALL })
  const limited = await adapter.watchSession(
    { sessionRef: ref(), maxEvents: 1 },
    { environment_id: ENV },
  )
  assert.equal(limited.events.length, 1)
  assert.equal(limited.events[0].id, 'm1')
  assert.notEqual(limited.cursor, 'm1', 'cursor opaque, не raw entry id')

  const first = await adapter.watchSession(
    { sessionRef: ref(), cursor: limited.cursor, maxEvents: 10 },
    { environment_id: ENV },
  )
  assert.deepEqual(first.events.map(event => event.id), ['m2', 'm3', 'm4'])
  assert.equal(first.mode, 'file-snapshot')
  assert.equal(first.events[0].session_ref.native_session_id, 'session-branch')
  rmSync(root, { recursive: true, force: true })
})

test('чужой scope и неизвестная сессия отклоняются typed error', async () => {
  const root = makeRoot()
  const adapter = createAdapter({ sdk, sessionsRoot: root, environmentId: ENV, installationId: INSTALL })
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
  const adapter = createAdapter({ sdk, sessionsRoot: join(tmpdir(), 'hp-pi-missing-does-not-exist'), environmentId: ENV })
  const detect = await adapter.detect({ environment_id: ENV })
  assert.equal(detect.find(c => c.name === 'session.read').supported, false)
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
    environmentId: ENV,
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

test('root regular session не читает escaping root symlink', async t => {
  const root = makeRoot()
  writeFileSync(join(root, 'root-session.jsonl'),
    JSON.stringify({ type: 'session', version: 3, id: 'root-ok', timestamp: '2026-01-04T00:00:00.000Z', cwd: '/root' }) + '\n'
    + JSON.stringify(entry('r1', null, { role: 'user', content: [{ type: 'text', text: 'root' }] })) + '\n')
  const outside = mkdtempSync(join(tmpdir(), 'hp-pi-outside-root-'))
  writeFileSync(join(outside, 'outside.jsonl'),
    JSON.stringify({ type: 'session', version: 3, id: 'outside-root', timestamp: '2026-01-04T00:00:00.000Z', cwd: '/outside' }) + '\n')
  try {
    symlinkSync(join(outside, 'outside.jsonl'), join(root, 'escape.jsonl'))
  } catch (error) {
    t.skip(`symlink недоступен: ${error.code}`)
    rmSync(root, { recursive: true, force: true }); rmSync(outside, { recursive: true, force: true }); return
  }
  const adapter = createAdapter({ sdk, sessionsRoot: root, environmentId: ENV, installationId: INSTALL })
  const result = await adapter.listSessions({}, { environment_id: ENV })
  assert.ok(result.sessions.some(item => item.native_session_id === 'root-ok'))
  assert.ok(!result.sessions.some(item => item.native_session_id === 'outside-root'))
  rmSync(root, { recursive: true, force: true }); rmSync(outside, { recursive: true, force: true })
})

test('binding проверяется до чтения: env/installation/session_ref', async () => {
  const root = makeRoot()
  const adapter = createAdapter({ sdk, sessionsRoot: root, environmentId: ENV, installationId: INSTALL })
  await assert.rejects(
    () => adapter.listSessions({}, { environment_id: 'env-other' }),
    error => error.code === 'PERMISSION_REQUIRED',
  )
  await assert.rejects(
    () => adapter.listSessions({}, { environment_id: ENV, installation_id: 'other' }),
    error => error.code === 'PERMISSION_REQUIRED',
  )
  await assert.rejects(
    () => adapter.getHistory(
      { sessionRef: ref() },
      { environment_id: ENV, session_ref: ref('session-two') },
    ),
    error => error.code === 'PERMISSION_REQUIRED',
  )
  await assert.rejects(() => adapter.detect({ environment_id: 'env-other' }), error => error.code === 'PERMISSION_REQUIRED')
  rmSync(root, { recursive: true, force: true })
})

test('cursor gap, pagination и append не переигрывают старые события', async () => {
  const root = makeRoot()
  const adapter = createAdapter({ sdk, sessionsRoot: root, environmentId: ENV, installationId: INSTALL })
  await assert.rejects(
    () => adapter.watchSession({ sessionRef: ref(), cursor: 'unknown' }, { environment_id: ENV }),
    error => error.code === 'CURSOR_GAP',
  )
  const page = await adapter.watchSession({ sessionRef: ref(), maxEvents: 2 }, { environment_id: ENV })
  assert.deepEqual(page.events.map(e => e.id), ['m1', 'm2'])
  const next = await adapter.watchSession({ sessionRef: ref(), cursor: page.cursor, maxEvents: 2 }, { environment_id: ENV })
  assert.deepEqual(next.events.map(e => e.id), ['m3', 'm4'])
  const empty = await adapter.watchSession({ sessionRef: ref(), cursor: next.cursor }, { environment_id: ENV })
  assert.deepEqual(empty.events, [])
  // append после cursor: только новая запись.
  const file = join(root, '--proj--', 'session-branch.jsonl')
  const extra = entry('m5', 'm4', { role: 'user', content: [{ type: 'text', text: 'later' }] })
  writeFileSync(file, (await import('node:fs')).readFileSync(file, 'utf8') + JSON.stringify(extra) + '\n')
  const appended = await adapter.watchSession({ sessionRef: ref(), cursor: next.cursor }, { environment_id: ENV })
  assert.deepEqual(appended.events.map(e => e.id), ['m5'])
  rmSync(root, { recursive: true, force: true })
})

test('unknown leaf, duplicate id и unsupported version отклоняются', async () => {
  const root = makeRoot()
  const adapter = createAdapter({ sdk, sessionsRoot: root, environmentId: ENV, installationId: INSTALL })
  await assert.rejects(
    () => adapter.getHistory({ sessionRef: ref(), leafId: 'missing-leaf' }, { environment_id: ENV }),
    error => error.code === 'SESSION_NOT_FOUND',
  )
  // duplicate id в другом проекте.
  const dup = join(root, '--dup--'); mkdirSync(dup)
  writeFileSync(join(dup, 'dup.jsonl'), JSON.stringify({ type: 'session', version: 3, id: 'session-branch', timestamp: '2026-01-05T00:00:00.000Z', cwd: '/dup' }) + '\n')
  await assert.rejects(
    () => adapter.getHistory({ sessionRef: ref() }, { environment_id: ENV }),
    error => error.code === 'ENGINE_ERROR' && /неоднознач/.test(error.message),
  )
  rmSync(root, { recursive: true, force: true })
  const old = makeRoot()
  writeFileSync(join(old, '--proj--', 'old.jsonl'), JSON.stringify({ type: 'session', version: 2, id: 'old', timestamp: '2026-01-01T00:00:00.000Z', cwd: '/old' }) + '\n')
  const oldAdapter = createAdapter({ sdk, sessionsRoot: old, environmentId: ENV, installationId: INSTALL })
  await assert.rejects(
    () => oldAdapter.listSessions({}, { environment_id: ENV }),
    error => error.code === 'INCOMPATIBLE_VERSION',
  )
  rmSync(old, { recursive: true, force: true })
})

test('oversized JSONL не попадает в discovery', async () => {
  const root = makeRoot()
  const file = join(root, '--proj--', 'huge.jsonl')
  writeFileSync(file, JSON.stringify({ type: 'session', version: 3, id: 'huge', timestamp: '2026-01-01T00:00:00.000Z', cwd: '/x' }) + '\n')
  truncateSync(file, LIMITS.max_file_bytes + 1)
  const adapter = createAdapter({ sdk, sessionsRoot: root, environmentId: ENV, installationId: INSTALL })
  const result = await adapter.listSessions({}, { environment_id: ENV })
  assert.ok(!result.sessions.some(item => item.native_session_id === 'huge'))
  rmSync(root, { recursive: true, force: true })
})

test('watchSession сохраняет INCOMPATIBLE_VERSION для старого файла', async () => {
  const root = mkdtempSync(join(tmpdir(), 'hp-pi-old-watch-'))
  const project = join(root, '--proj--'); mkdirSync(project)
  writeFileSync(join(project, 'old.jsonl'), JSON.stringify({ type: 'session', version: 2, id: 'old', timestamp: '2026-01-01T00:00:00.000Z', cwd: '/old' }) + '\n')
  const adapter = createAdapter({ sdk, sessionsRoot: root, environmentId: ENV, installationId: INSTALL })
  await assert.rejects(
    () => adapter.watchSession({ sessionRef: ref('old') }, { environment_id: ENV }),
    error => error.code === 'INCOMPATIBLE_VERSION',
  )
  rmSync(root, { recursive: true, force: true })
})

test('unexpected EACCES маппится в ENGINE_ERROR, не в сырой код', async () => {
  const root = makeRoot()
  const failing = {
    SessionManager: { open() { throw Object.assign(new Error('denied'), { code: 'EACCES' }) } },
    buildSessionContext: sdk.buildSessionContext,
  }
  const adapter = createAdapter({ sdk: failing, sessionsRoot: root, environmentId: ENV, installationId: INSTALL })
  await assert.rejects(
    () => adapter.getHistory({ sessionRef: ref() }, { environment_id: ENV }),
    error => error.code === 'ENGINE_ERROR' && !/EACCES/.test(error.code),
  )
  await assert.rejects(
    () => adapter.watchSession({ sessionRef: ref() }, { environment_id: ENV }),
    error => error.code === 'ENGINE_ERROR',
  )
  rmSync(root, { recursive: true, force: true })
})

test('rotation файла с тем же entry id инвалидирует cursor', async () => {
  const root = makeRoot()
  const adapter = createAdapter({ sdk, sessionsRoot: root, environmentId: ENV, installationId: INSTALL })
  const page = await adapter.watchSession({ sessionRef: ref(), maxEvents: 2 }, { environment_id: ENV })
  const file = join(root, '--proj--', 'session-branch.jsonl')
  const original = readFileSync(file, 'utf8')
  // Replacement: новый файл с теми же id, подменяет старый.
  const replacement = join(root, '--proj--', 'replacement.jsonl')
  writeFileSync(replacement, original)
  try { renameSync(replacement, file) } catch {
    unlinkSync(file); renameSync(replacement, file)
  }
  await assert.rejects(
    () => adapter.watchSession({ sessionRef: ref(), cursor: page.cursor }, { environment_id: ENV }),
    error => error.code === 'CURSOR_GAP',
  )
  rmSync(root, { recursive: true, force: true })
})

test('truncated body отклоняется до SDK open', async () => {
  const root = makeRoot()
  const file = join(root, '--proj--', 'session-branch.jsonl')
  writeFileSync(file, JSON.stringify({ type: 'session', version: 3, id: 'session-branch', timestamp: '2026-01-01T00:00:00.000Z', cwd: '/work/proj' }) + '\n{"type":"message","id":"t1"')
  let opened = 0
  const spy = {
    SessionManager: { open(...args) { opened += 1; return sdk.SessionManager.open(...args) } },
    buildSessionContext: sdk.buildSessionContext,
  }
  const adapter = createAdapter({ sdk: spy, sessionsRoot: root, environmentId: ENV, installationId: INSTALL })
  await assert.rejects(
    () => adapter.getHistory({ sessionRef: ref() }, { environment_id: ENV }),
    error => error.code === 'ENGINE_ERROR' && /поврежд|обрезан/.test(error.message),
  )
  assert.equal(opened, 0, 'SDK open не должен вызываться на повреждённом JSONL')
  rmSync(root, { recursive: true, force: true })
})

test('injected limits останавливают scan/entries до чтения лишнего', async () => {
  const root = makeRoot()
  const broad = createAdapter({
    sdk, sessionsRoot: root, environmentId: ENV, installationId: INSTALL,
    limits: { max_files: 1 },
  })
  await assert.rejects(
    () => broad.listSessions({}, { environment_id: ENV }),
    error => error.code === 'ENGINE_ERROR' && /лимит файлов/.test(error.message),
  )
  const entriesLimit = createAdapter({
    sdk, sessionsRoot: root, environmentId: ENV, installationId: INSTALL,
    limits: { max_entries: 3 },
  })
  await assert.rejects(
    () => entriesLimit.getHistory({ sessionRef: ref() }, { environment_id: ENV }),
    error => error.code === 'UNSUPPORTED' && /лимит записей/.test(error.message),
  )
  const dirLimit = createAdapter({
    sdk, sessionsRoot: root, environmentId: ENV, installationId: INSTALL,
    limits: { max_dirs: 1 },
  })
  await assert.rejects(
    () => dirLimit.listSessions({}, { environment_id: ENV }),
    error => error.code === 'ENGINE_ERROR' && /лимит каталогов/.test(error.message),
  )
  rmSync(root, { recursive: true, force: true })
})

test('wide sibling dir: глобальный budget останавливает enumeration', async () => {
  const root = mkdtempSync(join(tmpdir(), 'hp-pi-wide-'))
  const project = join(root, '--wide--'); mkdirSync(project)
  for (let index = 0; index < 40; index += 1) {
    writeFileSync(join(project, `s${index}.jsonl`), JSON.stringify({ type: 'session', version: 3, id: `s${index}`, timestamp: '2026-01-01T00:00:00.000Z', cwd: '/wide' }) + '\n')
  }
  let opens = 0
  let reads = 0
  const countingOpendir = (dir) => {
    opens += 1
    const handle = opendirSync(dir)
    return {
      readSync() { reads += 1; return handle.readSync() },
      closeSync() { handle.closeSync() },
    }
  }
  const entriesLimit = createAdapter({
    sdk, sessionsRoot: root, environmentId: ENV, installationId: INSTALL,
    limits: { max_entries_scanned: 5 },
    opendir: countingOpendir,
  })
  await assert.rejects(
    () => entriesLimit.listSessions({}, { environment_id: ENV }),
    error => error.code === 'ENGINE_ERROR' && /лимит записей при обходе/.test(error.message),
  )
  assert.ok(opens > 0, 'enumeration должна идти через opendirSync, не readdirSync')
  assert.ok(reads > 0 && reads <= 6, `enumeration остановилась на budget (reads=${reads})`)
  assert.ok(reads < 40, 'не весь wide directory прочитан')
  const filesLimit = createAdapter({
    sdk, sessionsRoot: root, environmentId: ENV, installationId: INSTALL,
    limits: { max_files: 5 },
  })
  await assert.rejects(
    () => filesLimit.listSessions({}, { environment_id: ENV }),
    error => error.code === 'ENGINE_ERROR' && /лимит файлов/.test(error.message),
  )
  rmSync(root, { recursive: true, force: true })
})

function graphRoot(id, entries) {
  const root = mkdtempSync(join(tmpdir(), 'hp-pi-graph-'))
  const project = join(root, '--g--'); mkdirSync(project)
  const header = { type: 'session', version: 3, id, timestamp: '2026-01-01T00:00:00.000Z', cwd: '/g' }
  writeFileSync(join(project, 'g.jsonl'), [header, ...entries].map(item => JSON.stringify(item)).join('\n') + '\n')
  return root
}

function spySdk() {
  let opened = 0
  return {
    sdk: {
      SessionManager: { open(...args) { opened += 1; return sdk.SessionManager.open(...args) } },
      buildSessionContext: sdk.buildSessionContext,
    },
    opened: () => opened,
  }
}

test('длинная линейная сессия >64 записей проходит list/history без снятия лимитов', async () => {
  const entries = []
  let parent = null
  for (let i = 0; i < 70; i += 1) {
    const id = `long-${i}`
    entries.push(entry(id, parent, { role: i % 2 === 0 ? 'user' : 'assistant', content: [{ type: 'text', text: `m${i}` }] }))
    parent = id
  }
  const root = graphRoot('g-long', entries)
  const adapter = createAdapter({ sdk, sessionsRoot: root, environmentId: ENV, installationId: INSTALL })
  const listed = await adapter.listSessions({}, { environment_id: ENV })
  assert.deepEqual(listed.sessions.map(s => s.native_session_id), ['g-long'])
  const history = await adapter.getHistory({ sessionRef: ref('g-long') }, { environment_id: ENV })
  assert.equal(history.entries.length, 70)
  assert.equal(history.tree.length, 70)
  assert.equal(history.messages.length, 70)
  assert.equal(history.tree[69].depth, 69)
  rmSync(root, { recursive: true, force: true })
})

test('self-parent, cycle и over-depth отклоняются до SDK open', async () => {
  const cases = [
    { id: 'g-self', root: graphRoot('g-self', [entry('a', 'a', { role: 'user', content: [{ type: 'text', text: 'x' }] })]) },
    { id: 'g-cycle', root: graphRoot('g-cycle', [
      entry('a', 'b', { role: 'user', content: [{ type: 'text', text: 'a' }] }),
      entry('b', 'a', { role: 'user', content: [{ type: 'text', text: 'b' }] }),
    ]) },
  ]
  for (const item of cases) {
    const spy = spySdk()
    const adapter = createAdapter({ sdk: spy.sdk, sessionsRoot: item.root, environmentId: ENV, installationId: INSTALL })
    await assert.rejects(
      () => adapter.getHistory({ sessionRef: ref(item.id) }, { environment_id: ENV }),
      error => error.code === 'ENGINE_ERROR' && /self-parent|циклический/.test(error.message),
    )
    assert.equal(spy.opened(), 0, 'SDK open не должен вызываться')
    rmSync(item.root, { recursive: true, force: true })
  }

  const deep = graphRoot('g-deep', [
    entry('a', null, { role: 'user', content: [{ type: 'text', text: '0' }] }),
    entry('b', 'a', { role: 'user', content: [{ type: 'text', text: '1' }] }),
    entry('c', 'b', { role: 'user', content: [{ type: 'text', text: '2' }] }),
    entry('d', 'c', { role: 'user', content: [{ type: 'text', text: '3' }] }),
    entry('e', 'd', { role: 'user', content: [{ type: 'text', text: '4' }] }),
  ])
  const spy = spySdk()
  const adapter = createAdapter({ sdk: spy.sdk, sessionsRoot: deep, environmentId: ENV, installationId: INSTALL, limits: { max_tree_depth: 3 } })
  await assert.rejects(
    () => adapter.getHistory({ sessionRef: ref('g-deep') }, { environment_id: ENV }),
    error => error.code === 'UNSUPPORTED' && /глубина parent graph/.test(error.message),
  )
  assert.equal(spy.opened(), 0)
  rmSync(deep, { recursive: true, force: true })
})

test('in-place rewrite того же inode ломает cursor; append — нет', async () => {
  const root = makeRoot()
  const adapter = createAdapter({ sdk, sessionsRoot: root, environmentId: ENV, installationId: INSTALL })
  const page = await adapter.watchSession({ sessionRef: ref(), maxEvents: 2 }, { environment_id: ENV })
  assert.deepEqual(page.events.map(e => e.id), ['m1', 'm2'])

  const file = join(root, '--proj--', 'session-branch.jsonl')
  const before = readFileSync(file, 'utf8')
  // Append: cursor должен остаться валидным.
  const appended = before + JSON.stringify(entry('m5', 'm4', { role: 'user', content: [{ type: 'text', text: 'later' }] })) + '\n'
  writeFileSync(file, appended)
  const next = await adapter.watchSession({ sessionRef: ref(), cursor: page.cursor }, { environment_id: ENV })
  assert.deepEqual(next.events.map(e => e.id), ['m3', 'm4', 'm5'])

  // In-place rewrite того же файла: prefix до cursor изменён.
  writeFileSync(file, appended.replace('"text":"q1"', '"text":"q1-rewritten"'))
  await assert.rejects(
    () => adapter.watchSession({ sessionRef: ref(), cursor: page.cursor }, { environment_id: ENV }),
    error => error.code === 'CURSOR_GAP',
  )
  rmSync(root, { recursive: true, force: true })
})
