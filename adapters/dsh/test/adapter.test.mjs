import test from 'node:test'
import assert from 'node:assert/strict'
import { createAdapter, handleRequest } from '../adapter.mjs'

function ref(native = 'sdk-1', environment = 'env-dsh') {
  return {
    installation: { environment_id: environment, engine_id: 'dsh', installation_id: 'dsh-install' },
    native_session_id: native,
  }
}

function fakes({ sdkList = false } = {}) {
  const calls = { prompts: [], lists: [] }
  const sdk = {
    async listSessions() {
      if (!sdkList) throw Object.assign(new Error('SDK stdio не предоставляет session/list'), { code: 'UNSUPPORTED' })
      calls.lists.push('sdk')
      return []
    },
    async getHistory() { return [{ role: 'assistant', text: 'sdk history' }] },
    async prompt(target, text, requestId) {
      calls.prompts.push({ ref: target, text, requestId })
      return { sessionId: target?.native_session_id ?? 'sdk-1', accepted: true }
    },
    async stop() {},
  }
  const web = {
    async listSessions() {
      calls.lists.push('web')
      return [{ sessionId: 'web-1', title: 'web session' }]
    },
    async getHistory() { throw Object.assign(new Error('web history'), { code: 'UNSUPPORTED' }) },
    async prompt(target, text, requestId) {
      calls.prompts.push({ ref: target, text, requestId })
      return { sessionId: target?.native_session_id, accepted: true }
    },
    async watch() { return [] },
    async close() {},
  }
  return { sdk, web, calls }
}

const scope = { environment_id: 'env-dsh', installation_id: 'dsh-install' }

function webOnly(promptImpl = null) {
  const calls = { prompts: [] }
  const web = {
    async listSessions() { return [{ sessionId: 'web-1' }] },
    async getHistory() { throw Object.assign(new Error('web history'), { code: 'UNSUPPORTED' }) },
    async prompt(target, text, requestId) {
      calls.prompts.push({ ref: target ?? null, text, requestId })
      if (promptImpl) return promptImpl(target, text, requestId, calls)
      return { sessionId: target?.native_session_id ?? 'web-1', accepted: true }
    },
    async watch() { return [] },
    async close() {},
  }
  return { web, calls }
}

test('initialize reports sdkApi/plugin/transports', async () => {
  const { sdk, web } = fakes()
  const adapter = createAdapter({ sdk, web })
  const response = await handleRequest(adapter, { jsonrpc: '2.0', id: 1, method: 'initialize', params: {} })
  assert.equal(response.result.sdkApi, '1')
  assert.equal(response.result.pluginId, 'harnessport-dsh')
  assert.deepEqual(response.result.transports, { sdk: true, web: true })
})

test('detect reports session.read false without web', () => {
  const { sdk } = fakes()
  const adapter = createAdapter({ sdk })
  const caps = adapter.detect()
  const read = caps.find(item => item.name === 'session.read')
  assert.equal(read.supported, false)
  assert.match(read.reason, /session\/list/)
})

test('detect reports send unsupported when dsh binary missing', () => {
  const { sdk } = fakes()
  sdk.available = () => false
  const adapter = createAdapter({ sdk })
  const send = adapter.detect().find(item => item.name === 'session.send')
  assert.equal(send.supported, false)
  assert.match(send.reason, /HARNESSPORT_DSH_BIN|web transport/)
})

test('listSessions uses web and normalizes SessionRef', async () => {
  const { sdk, web } = fakes()
  const adapter = createAdapter({ sdk, web })
  const result = await adapter.listSessions({ transport: 'web' }, scope)
  assert.equal(result.sessions.length, 1)
  assert.deepEqual(result.sessions[0].installation, {
    environment_id: 'env-dsh', engine_id: 'dsh', installation_id: 'dsh-install',
  })
  assert.equal(result.sessions[0].native_session_id, 'web-1')
})

test('listSessions without scope is rejected', async () => {
  const { sdk, web } = fakes()
  const adapter = createAdapter({ sdk, web })
  await assert.rejects(() => adapter.listSessions({}, {}), /scope.environment_id/)
})

test('foreign environment sessionRef is rejected', async () => {
  const { sdk, web } = fakes()
  const adapter = createAdapter({ sdk, web })
  await assert.rejects(() => adapter.getHistory({
    sessionRef: {
      installation: { environment_id: 'env-other', engine_id: 'dsh', installation_id: 'dsh-install' },
      native_session_id: 'x',
    },
  }, scope), /вне scope/)
})

test('sendMessage deduplicates by scoped requestId and never mixes model', async () => {
  const { web, calls } = webOnly()
  const adapter = createAdapter({ web })
  const sessionRef = ref('web-1')
  const first = await adapter.sendMessage({ text: 'hi', requestId: 'r1', sessionRef }, scope)
  const second = await adapter.sendMessage({ text: 'hi', requestId: 'r1', sessionRef }, scope)
  assert.equal(calls.prompts.length, 1)
  assert.equal(calls.prompts[0].requestId, 'r1')
  assert.deepEqual(first, second)
  await assert.rejects(() => adapter.sendMessage({ text: 'x', requestId: 'r2', sessionRef, model: 'other' }, scope), /model switch/)
})

test('concurrent same scoped requestId sends one prompt', async () => {
  let release
  const gate = new Promise(resolve => { release = resolve })
  const { web, calls } = webOnly(async (target, text, requestId, recorded) => {
    await gate
    return { sessionId: target.native_session_id, accepted: true }
  })
  const adapter = createAdapter({ web })
  const sessionRef = ref('web-1')
  const a = adapter.sendMessage({ text: 'hi', requestId: 'same', sessionRef }, scope)
  const b = adapter.sendMessage({ text: 'hi', requestId: 'same', sessionRef }, scope)
  release()
  const [first, second] = await Promise.all([a, b])
  assert.equal(calls.prompts.length, 1)
  assert.deepEqual(first, second)
})

test('conflicting payload for same scoped requestId is rejected', async () => {
  const { web } = webOnly()
  const adapter = createAdapter({ web })
  const sessionRef = ref('web-1')
  await adapter.sendMessage({ text: 'one', requestId: 'conflict', sessionRef }, scope)
  await assert.rejects(
    () => adapter.sendMessage({ text: 'two', requestId: 'conflict', sessionRef }, scope),
    /другим payload/,
  )
})

test('cross-scope requestId reuse does not leak cached result', async () => {
  const { web, calls } = webOnly()
  const adapter = createAdapter({ web })
  await adapter.sendMessage({ text: 'hi', requestId: 'shared', sessionRef: ref('n1', 'env-a') }, { environment_id: 'env-a' })
  const other = await adapter.sendMessage(
    { text: 'hi', requestId: 'shared', sessionRef: ref('n2', 'env-b') },
    { environment_id: 'env-b' },
  )
  assert.equal(calls.prompts.length, 2)
  assert.equal(other.sessionId, 'n2')
})

test('ambiguous timeout blocks duplicate prompt', async () => {
  const { web, calls } = webOnly(async () => {
    throw new Error('mux session/prompt: таймаут 30000 мс')
  })
  const adapter = createAdapter({ web })
  const sessionRef = ref('web-1')
  await assert.rejects(() => adapter.sendMessage({ text: 'hi', requestId: 'amb', sessionRef }, scope), /таймаут/)
  await assert.rejects(
    () => adapter.sendMessage({ text: 'hi', requestId: 'amb', sessionRef }, scope),
    /неизвестен/,
  )
  assert.equal(calls.prompts.length, 1)
})

test('watchSession normalizes bounded web follow events', async () => {
  const web = {
    async listSessions() { return [] },
    async prompt() { return {} },
    async watch() {
      return [
        { event: { type: 'turn/start' } },
        { event: { type: 'message', role: 'assistant', text: 'hello' } },
        { event: { type: 'turn/end' } },
      ]
    },
    async close() {},
  }
  const adapter = createAdapter({ web })
  const result = await adapter.watchSession({ sessionRef: ref('web-1') }, scope)
  assert.equal(result.transport, 'web')
  assert.deepEqual(result.events.map(event => event.type), ['turn', 'message', 'turn'])
  assert.deepEqual(result.events.map(event => event.state).filter(Boolean), ['started', 'ended'])
  assert.equal(result.bounded.max_events, 100)
})

test('SDK listSessions yields typed UNSUPPORTED', async () => {
  const { sdk, web } = fakes()
  const adapter = createAdapter({ sdk, web })
  await assert.rejects(() => adapter.listSessions({ transport: 'sdk' }, scope), /session\/list/)
})

test('malformed jsonrpc gets INCOMPATIBLE_VERSION', async () => {
  const { sdk } = fakes()
  const response = await handleRequest(createAdapter({ sdk }), { jsonrpc: '1.0', id: 2, method: 'detect' })
  assert.equal(response.error.code, 'INCOMPATIBLE_VERSION')
})

test('length-prefixed scoped key has no delimiter collision', async () => {
  const { web, calls } = webOnly()
  const adapter = createAdapter({ web })
  const first = await adapter.sendMessage({ text: 'x', requestId: 'c', sessionId: 'a/b' }, scope)
  const second = await adapter.sendMessage({ text: 'x', requestId: 'b/c', sessionId: 'a' }, scope)
  assert.equal(calls.prompts.length, 2)
  assert.notEqual(first.sessionId, second.sessionId)
})

test('scope installation/session_ref mismatch is rejected', async () => {
  const { web, calls } = webOnly()
  const adapter = createAdapter({ web, installationId: 'dsh-install' })
  await assert.rejects(
    () => adapter.sendMessage({ text: 'x', requestId: 'r', sessionId: 's' }, { ...scope, installation_id: 'other' }),
    /installation_id/,
  )
  await assert.rejects(
    () => adapter.sendMessage(
      { text: 'x', requestId: 'r2', sessionRef: ref('sdk-1') },
      { ...scope, session_ref: ref('other') },
    ),
    /scope.session_ref/,
  )
  assert.equal(calls.prompts.length, 0)
})

test('SDK transport send is typed UNSUPPORTED and never prompts', async () => {
  const { sdk, calls } = fakes()
  const adapter = createAdapter({ sdk })
  await assert.rejects(
    () => adapter.sendMessage({ text: 'hi', requestId: 'sdk-1', sessionRef: ref() }, scope),
    error => error.code === 'UNSUPPORTED' && /web transport/.test(error.message),
  )
  assert.equal(calls.prompts.length, 0)
})

test('mixed transports require discovery metadata or explicit transport; never guess SDK', async () => {
  const { sdk, web, calls } = fakes()
  const fresh = createAdapter({ sdk, web })
  await assert.rejects(
    () => fresh.sendMessage({ text: 'hi', requestId: 'guess', sessionRef: ref('web-1') }, scope),
    error => error.code === 'UNSUPPORTED' && /discovery/.test(error.message),
  )
  assert.equal(calls.prompts.length, 0)
  // discovery через web фиксирует транспорт; fresh-процесс с явным transport
  // из discovery metadata отправляет в тот же web и не трогает SDK.
  const listed = await fresh.listSessions({}, scope)
  assert.deepEqual(listed.sessions[0].transports, ['web'])
  await assert.rejects(
    () => fresh.sendMessage({ text: 'hi', requestId: 'wrong', sessionRef: ref('web-1'), transport: 'sdk' }, scope),
    error => error.code === 'UNSUPPORTED',
  )
  const sent = await fresh.sendMessage({
    text: 'hi', requestId: 'right', sessionRef: ref('web-1'),
  }, scope)
  assert.equal(sent.accepted, true)
  assert.equal(sent.transport, 'web')
  assert.equal(calls.prompts.length, 1)

  // Core создаёт новый процесс адаптера на задачу: discovery metadata из
  // прошлого процесса передаётся явным transport, и fresh-процесс не уходит в SDK.
  const restarted = createAdapter({ sdk, web })
  const explicit = await restarted.sendMessage({
    text: 'hi', requestId: 'right-new-process', sessionRef: ref('web-1'), transport: 'web',
  }, scope)
  assert.equal(explicit.accepted, true)
  assert.equal(explicit.transport, 'web')
  assert.equal(calls.prompts.length, 2)
  await restarted.shutdown()
})

test('disconnect after send keeps ambiguous and never repeats prompt', async () => {
  const { web, calls } = webOnly(async () => {
    throw new Error('socket reset (EOF)')
  })
  const adapter = createAdapter({ web })
  const sessionRef = ref('web-1')
  await assert.rejects(() => adapter.sendMessage({ text: 'hi', requestId: 'eof', sessionRef }, scope), /reset/)
  await assert.rejects(
    () => adapter.sendMessage({ text: 'hi', requestId: 'eof', sessionRef }, scope),
    /неизвестен/,
  )
  assert.equal(calls.prompts.length, 1)
})

test('proven pre-send rejection is recoverable', async () => {
  let attempt = 0
  const { web, calls } = webOnly(async target => {
    attempt += 1
    if (attempt === 1) {
      const error = new Error('dsh не найден')
      error.beforeSend = true
      throw error
    }
    return { sessionId: target.native_session_id, accepted: true }
  })
  const adapter = createAdapter({ web })
  const sessionRef = ref('web-1')
  await assert.rejects(() => adapter.sendMessage({ text: 'hi', requestId: 'pre', sessionRef }, scope), /не найден/)
  const result = await adapter.sendMessage({ text: 'hi', requestId: 'pre', sessionRef }, scope)
  assert.equal(result.accepted, true)
  assert.equal(calls.prompts.length, 2)
})

test('accepted is derived from upstream and mismatched session is not accepted', async () => {
  let mode = 'false'
  const { web, calls } = webOnly(async target => {
    if (mode === 'false') return { sessionId: target.native_session_id, accepted: true, raw: { accepted: false } }
    if (mode === 'true') return { sessionId: target.native_session_id, accepted: true, raw: { accepted: true } }
    return { sessionId: 'other-session', accepted: true, raw: { accepted: true } }
  })
  const adapter = createAdapter({ web })
  const sessionRef = ref('web-1')
  const rejected = await adapter.sendMessage({ text: 'hi', requestId: 'false', sessionRef }, scope)
  assert.equal(rejected.accepted, false)
  assert.deepEqual(rejected.session_ref, sessionRef)

  mode = 'true'
  const accepted = await adapter.sendMessage({ text: 'hi', requestId: 'true', sessionRef }, scope)
  assert.equal(accepted.accepted, true)
  assert.deepEqual(accepted.session_ref, sessionRef)

  mode = 'foreign'
  const foreign = await adapter.sendMessage({ text: 'hi', requestId: 'foreign-session', sessionRef }, scope)
  assert.equal(foreign.accepted, false)
  assert.equal(calls.prompts.length, 3)
})

test('history.read capability is separate from list and web history is typed UNSUPPORTED', async () => {
  const { sdk, web } = fakes()
  const sdkOnly = createAdapter({ sdk })
  const sdkHistory = sdkOnly.detect().find(cap => cap.name === 'history.read')
  assert.equal(sdkHistory.supported, true)
  assert.equal(sdkHistory.limits.scope, 'own_process_memory_only')
  const webOnly = createAdapter({ web })
  const webHistory = webOnly.detect().find(cap => cap.name === 'history.read')
  assert.equal(webHistory.supported, false)
  assert.match(webHistory.reason, /web history/)
  await assert.rejects(
    () => webOnly.getHistory({ sessionRef: ref('web-1'), transport: 'web' }, scope),
    error => error.code === 'UNSUPPORTED',
  )
})

test('SDK history is normalized to versioned blocks with full session_ref', async () => {
  const { sdk } = fakes()
  sdk.getHistory = async () => [{ role: 'assistant', text: 'sdk history' }]
  const adapter = createAdapter({ sdk })
  const sessionRef = ref()
  const result = await adapter.getHistory({ sessionRef }, scope)
  assert.equal(result.schema, 'harnessport.history.v1')
  assert.deepEqual(result.session_ref, sessionRef)
  assert.equal(result.messages.length, 1)
  assert.equal(result.messages[0].role, 'assistant')
  assert.deepEqual(result.messages[0].blocks, [{ type: 'text', text: 'sdk history' }])
  assert.ok(result.messages[0].id)

  sdk.getHistory = async () => [{ role: 'assistant', blocks: [] }]
  await assert.rejects(
    () => adapter.getHistory({ sessionRef }, scope),
    error => error.code === 'INCOMPATIBLE_VERSION',
  )
  sdk.getHistory = async () => 'not-an-array'
  await assert.rejects(
    () => adapter.getHistory({ sessionRef }, scope),
    error => error.code === 'INCOMPATIBLE_VERSION',
  )
})

test('unavailable SDK is excluded from configured transports and single web works without explicit', async () => {
  const { sdk, web, calls } = fakes()
  sdk.available = () => false
  sdk.unavailableReason = () => 'dsh не найден или не executable: missing-dsh'
  const adapter = createAdapter({ sdk, web })
  const init = adapter.initialize({ model: 'm1' })
  assert.deepEqual(init.transports, { sdk: false, web: true })
  assert.equal(calls.model, undefined)
  const listed = await adapter.listSessions({}, scope)
  assert.deepEqual(listed.sessions[0].transports, ['web'])
  const sent = await adapter.sendMessage({ text: 'hi', requestId: 'only-web', sessionRef: ref('web-1') }, scope)
  assert.equal(sent.accepted, true)
  assert.equal(sent.transport, 'web')
  assert.equal(calls.prompts.length, 1)
  assert.equal(calls.lists.length, 1)
})

test('explicit unavailable or unknown transport fails closed before any prompt', async () => {
  const { sdk, web, calls } = fakes()
  sdk.available = () => false
  sdk.unavailableReason = () => 'dsh не найден'
  const adapter = createAdapter({ sdk, web })
  await assert.rejects(
    () => adapter.sendMessage({ text: 'hi', requestId: 'sdk-off', sessionRef: ref('web-1'), transport: 'sdk' }, scope),
    error => error.code === 'UNSUPPORTED' && /не сконфигурирован или недоступен/.test(error.message),
  )
  await assert.rejects(
    () => adapter.sendMessage({ text: 'hi', requestId: 'unknown', sessionRef: ref('web-1'), transport: 'bogus' }, scope),
    error => error.code === 'UNSUPPORTED',
  )
  await assert.rejects(
    () => adapter.sendMessage({ text: 'hi', requestId: 'empty', sessionRef: ref('web-1'), transport: '' }, scope),
    error => error.code === 'UNSUPPORTED',
  )
  await assert.rejects(
    () => adapter.sendMessage({ text: 'hi', requestId: 'num', sessionRef: ref('web-1'), transport: 7 }, scope),
    error => error.code === 'UNSUPPORTED',
  )
  assert.equal(calls.prompts.length, 0)
  await assert.rejects(
    () => adapter.listSessions({ transport: 'sdk' }, scope),
    error => error.code === 'UNSUPPORTED',
  )
  await assert.rejects(
    () => adapter.listSessions({ transport: 'bogus' }, scope),
    error => error.code === 'UNSUPPORTED',
  )
})

test('unavailable SDK only fails listSessions and send closes as UNSUPPORTED', async () => {
  const { sdk, calls } = fakes()
  sdk.available = () => false
  sdk.unavailableReason = () => 'dsh не найден'
  const adapter = createAdapter({ sdk })
  await assert.rejects(
    () => adapter.listSessions({}, scope),
    error => error.code === 'UNSUPPORTED',
  )
  await assert.rejects(
    () => adapter.sendMessage({ text: 'hi', requestId: 'no-transport', sessionRef: ref() }, scope),
    error => error.code === 'UNSUPPORTED',
  )
  assert.equal(calls.prompts.length, 0)
})

test('recorded discovery transport rules: single recorded, ambiguous recorded and explicit mismatch', async () => {
  const { sdk, web, calls } = fakes()
  const adapter = createAdapter({ sdk, web })
  await adapter.listSessions({}, scope)
  const recorded = await adapter.sendMessage({ text: 'hi', requestId: 'rec-1', sessionRef: ref('web-1') }, scope)
  assert.equal(recorded.transport, 'web')
  await assert.rejects(
    () => adapter.sendMessage({ text: 'hi', requestId: 'rec-mismatch', sessionRef: ref('web-1'), transport: 'sdk' }, scope),
    error => error.code === 'UNSUPPORTED',
  )
  assert.equal(calls.prompts.length, 1)
  // Discovery по обоим транспортам для одной сессии: без явного transport fail-closed.
  const { sdk: sdkBoth, web: webBoth, calls: bothCalls } = fakes({ sdkList: true })
  sdkBoth.listSessions = async () => {
    bothCalls.lists.push('sdk')
    return [{ sessionId: 'web-1' }]
  }
  const both = createAdapter({ sdk: sdkBoth, web: webBoth })
  await both.listSessions({ transport: 'web' }, scope)
  await both.listSessions({ transport: 'sdk' }, scope)
  await assert.rejects(
    () => both.sendMessage({ text: 'hi', requestId: 'ambig', sessionRef: ref('web-1') }, scope),
    error => error.code === 'UNSUPPORTED' && /нескольких транспортах/.test(error.message),
  )
  assert.equal(bothCalls.prompts.length, 0)
})
