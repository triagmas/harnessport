import test from 'node:test'
import assert from 'node:assert/strict'
import {
  applyHistoryResult,
  canSendTask,
  capabilityFor,
  findEntry,
  groupSessions,
  loadHistory,
  loadInventory,
  makeInitialState,
  normalizeSessionRef,
  sameSession,
  selectSession,
  sessionKey,
} from '../state.mjs'
import { normalizeSessions } from '../../../adapters/pi/normalize.mjs'
import { sessionRef as codexSessionRef } from '../../../adapters/codex/adapter.mjs'

const refA = {
  installation: { environment_id: 'env-a', engine_id: 'dsh', installation_id: 'inst-a' },
  native_session_id: 'shared-native',
  project_id: 'proj-a',
}
const refB = {
  installation: { environment_id: 'env-a', engine_id: 'dsh', installation_id: 'inst-b' },
  native_session_id: 'shared-native',
  project_id: 'proj-b',
}

function ok(data, status = 200) { return { ok: true, status, data } }
function fail(status, code, message, kind = 'http') {
  return { ok: false, status, kind, error: { code, message } }
}

function historyDoc(ref, messages = [{ message_id: 'm1', role: 'user', text: 'q' }, { message_id: 'm2', role: 'assistant', text: 'a' }]) {
  return {
    schema: 'harnessport.history.v1',
    session_ref: ref,
    source: 'r7-fixture',
    messages,
    message_count: messages.length,
    truncated: false,
    persisted: false,
    native: 'NOT_VERIFIED',
  }
}

test('exact SessionRef identity distinguishes installations sharing a native id', () => {
  assert.deepEqual(normalizeSessionRef(refA), refA)
  // Core accepts non-empty opaque IDs, including path-like values; only
  // whitespace-only or wrong-typed values are malformed.
  assert.notEqual(normalizeSessionRef({ ...refA, native_session_id: 'bad/id' }), null)
  assert.notEqual(normalizeSessionRef({ ...refA, project_id: '/home/test/Проект one' }), null)
  for (const bad of ['', '   ', 42, {}, []]) {
    assert.equal(normalizeSessionRef({ ...refA, project_id: bad }), null)
  }
  assert.equal(normalizeSessionRef({ ...refA, project_id: '   ' }), null)
  assert.equal(normalizeSessionRef({ ...refA, native_session_id: ' ' }), null)
  assert.equal(normalizeSessionRef({ ...refA, native_session_id: 7 }), null)
  assert.equal(normalizeSessionRef({ ...refA, installation: { ...refA.installation, environment_id: '' } }), null)
  assert.notEqual(sessionKey(refA), sessionKey(refB))
  assert.notEqual(sessionKey(refA), sessionKey({ ...refA, project_id: 'proj-other' }))
  assert.equal(sameSession(refA, { ...refA }), true)
  assert.equal(sameSession(refA, refB), false)
  const noProject = { ...refA }
  delete noProject.project_id
  assert.equal(normalizeSessionRef(noProject).project_id, undefined)
  assert.deepEqual(normalizeSessionRef({ ...refA, project_id: null }), normalizeSessionRef(noProject))
  assert.equal(sameSession(noProject, { ...refA, project_id: null }), true)
})

test('Pi and Codex normalized POSIX/Windows project paths stay selectable and distinct', async () => {
  const posix = '/home/test/Проект one'
  const windows = 'C:\\Users\\Тест\\Project One'
  const pi = normalizeSessions([
    { id: 'pi-posix', cwd: posix, name: 'Pi POSIX' },
    { id: 'pi-windows', cwd: windows, name: 'Pi Windows' },
  ], { environmentId: 'env-a', installationId: 'inst-pi' })
  assert.equal(pi.length, 2)
  assert.equal(normalizeSessionRef(pi[0])?.project_id, posix)
  assert.equal(normalizeSessionRef(pi[1])?.project_id, windows)
  assert.notEqual(sessionKey(pi[0]), sessionKey(pi[1]))

  const codexPosix = codexSessionRef({
    environmentId: 'env-a', installationId: 'inst-codex', nativeSessionId: 'same-native', projectId: posix,
  })
  const codexWindowsSameNative = codexSessionRef({
    environmentId: 'env-a', installationId: 'inst-codex', nativeSessionId: 'same-native', projectId: windows,
  })
  const codexOtherInstall = codexSessionRef({
    environmentId: 'env-a', installationId: 'inst-codex-b', nativeSessionId: 'same-native', projectId: posix,
  })
  assert.equal(normalizeSessionRef(codexWindowsSameNative)?.project_id, windows)
  assert.notEqual(sessionKey(codexPosix), sessionKey(codexWindowsSameNative))
  assert.notEqual(sessionKey(codexPosix), sessionKey(codexOtherInstall))
  assert.equal(sameSession(codexPosix, codexOtherInstall), false)
  assert.equal(sameSession(codexPosix, { ...codexPosix, project_id: windows }), false)
  assert.equal(sameSession(pi[0], codexPosix), false)

  const caps = [{ name: 'session.read', supported: true }, { name: 'session.send', supported: true }]
  const engines = [
    { environment_id: 'env-a', engine_id: 'pi', installation_id: 'inst-pi', capabilities: caps, sessions: pi },
    { environment_id: 'env-a', engine_id: 'codex', installation_id: 'inst-codex', capabilities: caps, sessions: [codexPosix, codexWindowsSameNative] },
    { environment_id: 'env-a', engine_id: 'codex', installation_id: 'inst-codex-b', capabilities: caps, sessions: [codexOtherInstall] },
  ]
  const api = {
    meta: async () => ok({ protocolVersion: '1', nativeLive: 'NOT_VERIFIED', controller: 'UNSUPPORTED', bridge: 'NOT_INSTALLED' }),
    environments: async () => ok({ items: [{ id: 'env-a', host_os: 'linux', kind: 'native', locator: 'fixture://a', state: 'online' }] }),
    runtimes: async () => ok({ runtimes: [], containers: [], origin: 'external', control: 'observe' }),
    engines: async () => ok({ items: engines, source: 'adapter-detect-listSessions' }),
    projects: async () => ok({ items: [] }),
    models: async () => ok({ supported: false, items: [], reason: 'no verified model discovery', status: 'NOT_VERIFIED' }),
    capabilities: async () => ok({ items: [], r8b: {} }),
    sessions: async () => ok({ items: [] }),
  }
  const inventory = await loadInventory(api)
  assert.equal(inventory.entries.length, 5)
  for (const ref of [...pi, codexPosix, codexWindowsSameNative, codexOtherInstall]) {
    const entry = findEntry(inventory, ref)
    assert.ok(entry, `entry missing for ${ref.project_id}`)
    assert.equal(capabilityFor(entry, 'session.send').supported, true)
  }
  const state = makeInitialState()
  state.inventory = inventory
  selectSession(state, pi[0])
  assert.equal(state.selectedKey, sessionKey(pi[0]))
  const grouped = groupSessions(state, inventory)
  assert.equal(grouped.active.length, 1)
  assert.equal(grouped.active[0].key, sessionKey(pi[0]))
  assert.ok(grouped.workspaces.some(group => group.sessions.some(item => item.key === sessionKey(codexOtherInstall))))
  state.search = 'Тест'
  const filtered = groupSessions(state, inventory)
  assert.ok(filtered.workspaces.some(group => group.sessions.some(item => item.key === sessionKey(codexWindowsSameNative))))
  state.search = ''
  assert.equal(findEntry(inventory, { ...codexPosix, project_id: '/foreign/path' }), null)
})

test('switching sessions clears old transcript and rejects stale responses', () => {
  const state = makeInitialState()
  const epochA = state.selectionEpoch + 1
  selectSession(state, refA)
  assert.equal(state.selectedKey, sessionKey(refA))
  const epochB = state.selectionEpoch + 1
  selectSession(state, refB)
  assert.equal(state.history.status, 'loading')
  assert.equal(state.history.messages.length, 0)
  assert.equal(applyHistoryResult(state, refA, epochA + 1, { status: 'ready', messages: [{ message_id: 'old', role: 'user', text: 'secret' }] }), false)
  assert.equal(applyHistoryResult(state, refB, epochB, { status: 'ready', messages: [] }), true)
  assert.equal(state.history.messages.length, 0)
})

test('loadHistory validates exact session_ref, bounded messages and honest unsupported/denied', async () => {
  const success = {
    sessionHistory: async (ref) => ok(historyDoc(ref)),
  }
  const ready = await loadHistory(success, refA)
  assert.equal(ready.status, 'ready')
  assert.equal(ready.messages.length, 2)
  assert.equal(ready.source, 'r7-fixture')

  const unsupported = await loadHistory({ sessionHistory: async () => fail(501, 'UNSUPPORTED', 'history.read не подтверждён') }, refA)
  assert.equal(unsupported.status, 'unsupported')
  assert.equal(unsupported.messages.length, 0)
  assert.match(unsupported.reason, /history\.read/)

  const denied = await loadHistory({ sessionHistory: async () => fail(403, 'PERMISSION_REQUIRED', 'нет session.read') }, refA)
  assert.equal(denied.status, 'denied')
  assert.equal(denied.messages.length, 0)

  const foreign = await loadHistory({ sessionHistory: async () => ok(historyDoc(refB)) }, refA)
  assert.equal(foreign.status, 'stale')
  assert.equal(foreign.messages.length, 0)

  const metadataOnly = await loadHistory({ sessionHistory: async () => ok({ session_ref: refA, events: [{ type: 'task' }] }) }, refA)
  assert.equal(metadataOnly.status, 'error')
  assert.equal(metadataOnly.messages.length, 0)

  const oversized = await loadHistory({
    sessionHistory: async () => ok(historyDoc(refA, Array.from({ length: 65 }, (_, i) => ({ message_id: `m${i}`, role: 'user', text: 'x' })))),
  }, refA)
  assert.equal(oversized.status, 'error')
  assert.equal(oversized.messages.length, 0)

  const malformed = await loadHistory({
    sessionHistory: async () => ok(historyDoc(refA, [{ message_id: 'm1', role: 'system', text: 'x' }])),
  }, refA)
  assert.equal(malformed.status, 'error')
  assert.equal(malformed.messages.length, 0)

  const truncated = await loadHistory({
    sessionHistory: async () => ok({ ...historyDoc(refA, [{ message_id: 'm1', role: 'assistant', text: 'a' }]), truncated: true }),
  }, refA)
  assert.equal(truncated.status, 'ready')
  assert.equal(truncated.truncated, true)
})

function inventoryApi({ deniedSessions = false, twoInstalls = true } = {}) {
  const engines = [
    {
      environment_id: 'env-a', engine_id: 'dsh', installation_id: 'inst-a',
      capabilities: [
        { name: 'session.read', supported: true },
        { name: 'history.read', supported: true },
        { name: 'session.send', supported: true },
        { name: 'session.attach', supported: true },
      ],
      sessions: [refA],
      native_live: 'NOT_VERIFIED',
    },
  ]
  if (twoInstalls) {
    engines.push({
      environment_id: 'env-a', engine_id: 'dsh', installation_id: 'inst-b',
      capabilities: [
        { name: 'history.read', supported: false, reason: 'web transport has no canonical history' },
        { name: 'session.send', supported: false, reason: 'fixture send disabled' },
      ],
      sessions: [refB],
      native_live: 'NOT_VERIFIED',
    })
  }
  const api = {
    meta: async () => ok({ protocolVersion: '1', nativeLive: 'NOT_VERIFIED', controller: 'UNSUPPORTED', bridge: 'NOT_INSTALLED' }),
    environments: async () => ok({ items: [{ id: 'env-a', host_os: 'linux', kind: 'native', locator: 'fixture://a', state: 'online' }] }),
    runtimes: async () => ok({ runtimes: [], containers: [], origin: 'external', control: 'observe' }),
    engines: async () => ok({ items: engines, source: 'adapter-detect-listSessions' }),
    projects: async () => ok({ items: [{ id: 'proj-a' }, { id: 'proj-b' }] }),
    models: async () => ok({ supported: false, items: [], reason: 'no verified model discovery', status: 'NOT_VERIFIED' }),
    capabilities: async () => ok({ items: [], r8b: {} }),
    sessions: async (env) => deniedSessions
      ? fail(403, 'PERMISSION_REQUIRED', 'нет session.read')
      : ok({ items: [{ session: refA, state: 'discovered' }, { session: refB, state: 'discovered' }] }),
  }
  return api
}

test('loadInventory merges exact installs, preserves registry metadata and reports models unsupported', async () => {
  const state = makeInitialState()
  const inventory = await loadInventory(inventoryApi())
  assert.equal(inventory.authRequired, false)
  assert.equal(inventory.entries.length, 2)
  assert.notEqual(inventory.entries[0].key, inventory.entries[1].key)
  assert.equal(inventory.entries[0].ref.native_session_id, 'shared-native')
  assert.equal(inventory.entries[1].ref.installation.installation_id, 'inst-b')
  assert.equal(inventory.entries[0].registry.state, 'discovered')
  assert.equal(inventory.sections.models.status, 'unsupported')
  assert.equal(inventory.sections.sessions.status, 'ready')
  assert.equal(findEntry(inventory, refB)?.engine_id, 'dsh')
  state.inventory = inventory
  assert.equal(capabilityFor(findEntry(inventory, refB), 'history.read').supported, false)
  assert.equal(capabilityFor(findEntry(inventory, refB), 'session.send').supported, false)
})

test('loadInventory separates denied sessions and auth failure', async () => {
  const denied = await loadInventory(inventoryApi({ deniedSessions: true }))
  assert.equal(denied.sections.sessions.status, 'denied')
  assert.equal(denied.sections.meta.status, 'ready')

  const api = inventoryApi()
  api.meta = async () => fail(401, 'NOT_AUTHENTICATED', 'nope')
  api.environments = async () => fail(401, 'NOT_AUTHENTICATED', 'nope')
  const auth = await loadInventory(api)
  assert.equal(auth.authRequired, true)
})

test('search, grouping and active rows never duplicate a session', () => {
  const state = makeInitialState()
  state.inventory = {
    entries: [
      { key: sessionKey(refA), ref: refA, engine_id: 'dsh', installation_id: 'inst-a', environment_id: 'env-a', capabilities: [] },
      { key: sessionKey(refB), ref: refB, engine_id: 'dsh', installation_id: 'inst-b', environment_id: 'env-a', capabilities: [] },
    ],
  }
  let grouped = groupSessions(state, state.inventory)
  assert.equal(grouped.active.length, 0)
  assert.equal(grouped.workspaces.reduce((sum, group) => sum + group.sessions.length, 0), 2)
  selectSession(state, refA)
  grouped = groupSessions(state, state.inventory)
  assert.equal(grouped.active.length, 1)
  assert.equal(grouped.active[0].key, sessionKey(refA))
  assert.equal(grouped.workspaces.reduce((sum, group) => sum + group.sessions.length, 0), 1)
  state.search = 'inst-b'
  grouped = groupSessions(state, state.inventory)
  assert.equal(grouped.workspaces.length, 1)
  assert.equal(grouped.workspaces[0].sessions[0].key, sessionKey(refB))
  state.search = 'nothing-matches'
  grouped = groupSessions(state, state.inventory)
  assert.equal(grouped.active.length, 0)
  assert.equal(grouped.workspaces.length, 0)
})

test('composer gating requires actual session.send capability and blocks known denial/unknown', () => {
  const state = makeInitialState()
  const entry = { key: sessionKey(refA), capabilities: [{ name: 'session.send', supported: true }] }
  selectSession(state, refA)
  state.draft = 'hello'
  state.inventory.entries = [entry]
  assert.equal(canSendTask(state, entry).allowed, true)
  assert.equal(canSendTask(state, { key: 'other', capabilities: [] }).allowed, false)

  const stateNoCap = makeInitialState()
  selectSession(stateNoCap, refA)
  stateNoCap.draft = 'hello'
  assert.equal(canSendTask(stateNoCap, { key: sessionKey(refA), capabilities: [{ name: 'session.send', supported: false, reason: 'disabled' }] }).allowed, false)

  state.knownDenied[sessionKey(refA)] = 'нет grant session.send'
  assert.equal(canSendTask(state, entry).allowed, false)
  delete state.knownDenied[sessionKey(refA)]
  state.blockedRequests[sessionKey(refA)] = { requestId: 'r1', text: 'hello', reason: 'unknown' }
  assert.equal(canSendTask(state, entry).allowed, false)
})
