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
  assert.match(send.reason, /HARNESSPORT_DSH_BIN/)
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
  const { sdk, calls } = fakes()
  const adapter = createAdapter({ sdk })
  const sessionRef = ref()
  const first = await adapter.sendMessage({ text: 'hi', requestId: 'r1', sessionRef }, scope)
  const second = await adapter.sendMessage({ text: 'hi', requestId: 'r1', sessionRef }, scope)
  assert.equal(calls.prompts.length, 1)
  assert.equal(calls.prompts[0].requestId, 'r1')
  assert.deepEqual(first, second)
  await assert.rejects(() => adapter.sendMessage({ text: 'x', requestId: 'r2', sessionRef, model: 'other' }, scope), /model switch/)
})

test('concurrent same scoped requestId sends one prompt', async () => {
  const { sdk, calls } = fakes()
  let release
  const gate = new Promise(resolve => { release = resolve })
  sdk.prompt = async (target, text, requestId) => {
    calls.prompts.push({ target, text, requestId })
    await gate
    return { sessionId: target.native_session_id, accepted: true }
  }
  const adapter = createAdapter({ sdk })
  const sessionRef = ref()
  const a = adapter.sendMessage({ text: 'hi', requestId: 'same', sessionRef }, scope)
  const b = adapter.sendMessage({ text: 'hi', requestId: 'same', sessionRef }, scope)
  release()
  const [first, second] = await Promise.all([a, b])
  assert.equal(calls.prompts.length, 1)
  assert.deepEqual(first, second)
})

test('conflicting payload for same scoped requestId is rejected', async () => {
  const { sdk } = fakes()
  const adapter = createAdapter({ sdk })
  const sessionRef = ref()
  await adapter.sendMessage({ text: 'one', requestId: 'conflict', sessionRef }, scope)
  await assert.rejects(
    () => adapter.sendMessage({ text: 'two', requestId: 'conflict', sessionRef }, scope),
    /другим payload/,
  )
})

test('cross-scope requestId reuse does not leak cached result', async () => {
  const { sdk, calls } = fakes()
  const adapter = createAdapter({ sdk })
  await adapter.sendMessage({ text: 'hi', requestId: 'shared', sessionRef: ref('n1', 'env-a') }, { environment_id: 'env-a' })
  const other = await adapter.sendMessage(
    { text: 'hi', requestId: 'shared', sessionRef: ref('n2', 'env-b') },
    { environment_id: 'env-b' },
  )
  assert.equal(calls.prompts.length, 2)
  assert.equal(other.sessionId, 'n2')
})

test('ambiguous timeout blocks duplicate prompt', async () => {
  const { sdk, calls } = fakes()
  sdk.prompt = async (target, text, requestId) => {
    calls.prompts.push({ target, text, requestId })
    throw new Error('mux session/prompt: таймаут 30000 мс')
  }
  const adapter = createAdapter({ sdk })
  const sessionRef = ref()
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
  const { sdk, calls } = fakes()
  const adapter = createAdapter({ sdk })
  const first = await adapter.sendMessage({ text: 'x', requestId: 'c', sessionId: 'a/b' }, scope)
  const second = await adapter.sendMessage({ text: 'x', requestId: 'b/c', sessionId: 'a' }, scope)
  assert.equal(calls.prompts.length, 2)
  assert.notEqual(first.sessionId, second.sessionId)
})

test('scope installation/session_ref mismatch is rejected', async () => {
  const { sdk, calls } = fakes()
  const adapter = createAdapter({ sdk })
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

test('cached requestId with different transport is a conflict', async () => {
  const { sdk, web, calls } = fakes()
  const adapter = createAdapter({ sdk, web })
  const sessionRef = ref()
  await adapter.sendMessage({ text: 'hi', requestId: 'tr', sessionRef, transport: 'sdk' }, scope)
  await assert.rejects(
    () => adapter.sendMessage({ text: 'hi', requestId: 'tr', sessionRef, transport: 'web' }, scope),
    /payload\/transport/,
  )
  assert.equal(calls.prompts.length, 1)
})

test('disconnect after send keeps ambiguous and never repeats prompt', async () => {
  const { sdk, calls } = fakes()
  sdk.prompt = async (target, text, requestId) => {
    calls.prompts.push({ target, text, requestId })
    throw new Error('socket reset (EOF)')
  }
  const adapter = createAdapter({ sdk })
  const sessionRef = ref()
  await assert.rejects(() => adapter.sendMessage({ text: 'hi', requestId: 'eof', sessionRef }, scope), /reset/)
  await assert.rejects(
    () => adapter.sendMessage({ text: 'hi', requestId: 'eof', sessionRef }, scope),
    /неизвестен/,
  )
  assert.equal(calls.prompts.length, 1)
})

test('proven pre-send rejection is recoverable', async () => {
  const { sdk, calls } = fakes()
  let attempt = 0
  sdk.prompt = async (target, text, requestId) => {
    attempt += 1
    calls.prompts.push({ target, text, requestId })
    if (attempt === 1) {
      const error = new Error('dsh не найден')
      error.beforeSend = true
      throw error
    }
    return { sessionId: target.native_session_id, accepted: true }
  }
  const adapter = createAdapter({ sdk })
  const sessionRef = ref()
  await assert.rejects(() => adapter.sendMessage({ text: 'hi', requestId: 'pre', sessionRef }, scope), /не найден/)
  const result = await adapter.sendMessage({ text: 'hi', requestId: 'pre', sessionRef }, scope)
  assert.equal(result.accepted, true)
  assert.equal(calls.prompts.length, 2)
})

test('accepted is derived from upstream and mismatched session is not accepted', async () => {
  const { sdk, calls } = fakes()
  sdk.prompt = async (target, text, requestId) => {
    calls.prompts.push({ target, text, requestId })
    return { sessionId: target.native_session_id, accepted: true, raw: { accepted: false } }
  }
  const adapter = createAdapter({ sdk })
  const sessionRef = ref()
  const rejected = await adapter.sendMessage({ text: 'hi', requestId: 'false', sessionRef }, scope)
  assert.equal(rejected.accepted, false)
  assert.deepEqual(rejected.session_ref, sessionRef)

  sdk.prompt = async (target, text, requestId) => {
    calls.prompts.push({ target, text, requestId })
    return { sessionId: target.native_session_id, accepted: true, raw: { accepted: true } }
  }
  const accepted = await adapter.sendMessage({ text: 'hi', requestId: 'true', sessionRef }, scope)
  assert.equal(accepted.accepted, true)
  assert.deepEqual(accepted.session_ref, sessionRef)

  sdk.prompt = async (target, text, requestId) => {
    calls.prompts.push({ target, text, requestId })
    return { sessionId: 'other-session', accepted: true, raw: { accepted: true } }
  }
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
