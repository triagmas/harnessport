import test from 'node:test'
import assert from 'node:assert/strict'
import { existsSync, mkdtempSync, writeFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createAdapter } from '../adapter.mjs'
import { DshSdkTransport } from '../transports/sdk.mjs'
import { DshWebTransport } from '../transports/web.mjs'

const scope = { environment_id: 'env-dsh', installation_id: 'dsh-install' }

function ref(native = 'web-1') {
  return {
    installation: { environment_id: 'env-dsh', engine_id: 'dsh', installation_id: 'dsh-install' },
    native_session_id: native,
  }
}

function webTransport(reply, calls = []) {
  return new DshWebTransport({
    base: 'http://127.0.0.1:3080',
    deps: {
      loadToken: () => 'fixture-token',
      login: async () => 'cookie=fixture',
      rpc: async (base, cookie, method, payload) => {
        calls.push({ method, payload })
        if (method === 'session/list') return { items: [{ sessionId: 'web-1' }] }
        if (method === 'session/prompt') return typeof reply === 'function' ? reply(payload) : reply
        return {}
      },
    },
  })
}

test('web transport-backed prompt surfaces explicit upstream fields without overriding', async () => {
  const calls = []
  const transport = webTransport({
    accepted: true,
    sessionId: 'different',
    requestId: 'foreign',
  }, calls)
  const adapter = createAdapter({ web: transport })
  const result = await adapter.sendMessage({
    text: 'hi',
    requestId: 'req-web',
    sessionRef: ref('web-1'),
  }, scope)
  assert.equal(result.accepted, false)
  assert.equal(result.sessionId, 'different')
  assert.equal(result.requestId, 'foreign')
  assert.equal(result.correlation.session, 'mismatch')
  assert.equal(result.correlation.request, 'mismatch')
  assert.equal(result.session_ref, undefined, 'foreign identity must not claim requested session_ref')
  assert.equal(result.status, undefined, 'no completion is invented')
  assert.equal(calls.filter(call => call.method === 'session/prompt').length, 1)

  // Duplicate requestId returns the cached unknown result and does not resend.
  const duplicate = await adapter.sendMessage({
    text: 'hi',
    requestId: 'req-web',
    sessionRef: ref('web-1'),
  }, scope)
  assert.deepEqual(duplicate, result)
  assert.equal(calls.filter(call => call.method === 'session/prompt').length, 1)
})

test('web transport-backed prompt rejects each single contradictory field', async () => {
  const cases = [
    {
      reply: { accepted: true, sessionId: 'different', requestId: 'req' },
      expected: { sessionId: 'different', requestId: 'req', session: 'mismatch', request: 'explicit' },
    },
    {
      reply: { accepted: true, sessionId: 'web-1', requestId: 'foreign' },
      expected: { sessionId: 'web-1', requestId: 'foreign', session: 'explicit', request: 'mismatch' },
    },
    {
      reply: { accepted: true, sessionId: null, requestId: 'req' },
      expected: { sessionId: null, requestId: 'req', session: 'mismatch', request: 'explicit' },
    },
  ]
  for (const item of cases) {
    const calls = []
    const adapter = createAdapter({ web: webTransport(item.reply, calls) })
    const result = await adapter.sendMessage({
      text: 'hi',
      requestId: 'req',
      sessionRef: ref('web-1'),
    }, scope)
    assert.equal(result.accepted, false)
    assert.equal(result.sessionId, item.expected.sessionId)
    assert.equal(result.requestId, item.expected.requestId)
    assert.equal(result.correlation.session, item.expected.session)
    assert.equal(result.correlation.request, item.expected.request)
    assert.equal(calls.filter(call => call.method === 'session/prompt').length, 1)
  }
})

test('web transport-backed prompt accepts explicit match and omitted RPC-envelope ack only', async () => {
  const explicitCalls = []
  const explicitAdapter = createAdapter({ web: webTransport({
    accepted: true,
    sessionId: 'web-1',
    requestId: 'req-explicit',
  }, explicitCalls) })
  const explicit = await explicitAdapter.sendMessage({
    text: 'hi',
    requestId: 'req-explicit',
    sessionRef: ref('web-1'),
  }, scope)
  assert.equal(explicit.accepted, true)
  assert.equal(explicit.sessionId, 'web-1')
  assert.equal(explicit.requestId, 'req-explicit')
  assert.deepEqual(explicit.correlation, { session: 'explicit', request: 'explicit' })
  assert.deepEqual(explicit.session_ref, ref('web-1'))
  assert.equal(explicit.status, undefined, 'accepted-only ack has no terminal status')

  const omittedCases = [
    { reply: { accepted: true }, text: 'accepted-only' },
    { reply: { messageId: 'msg-1' }, text: 'documented-message-id' },
  ]
  for (const item of omittedCases) {
    const calls = []
    const adapter = createAdapter({ web: webTransport(item.reply, calls) })
    const result = await adapter.sendMessage({
      text: item.text,
      requestId: 'req-omitted',
      sessionRef: ref('web-1'),
    }, scope)
    assert.equal(result.accepted, true)
    assert.equal(result.sessionId, 'web-1')
    assert.equal(result.requestId, 'req-omitted')
    assert.deepEqual(result.correlation, { session: 'rpc_envelope', request: 'rpc_envelope' })
    assert.equal(result.status, undefined, 'accepted-only ack stays unknown for R7')
    assert.equal(calls.filter(call => call.method === 'session/prompt').length, 1)
  }

  const falseCalls = []
  const falseAdapter = createAdapter({ web: webTransport({ accepted: false }, falseCalls) })
  const rejected = await falseAdapter.sendMessage({
    text: 'hi',
    requestId: 'req-false',
    sessionRef: ref('web-1'),
  }, scope)
  assert.equal(rejected.accepted, false)
  assert.equal(rejected.status, undefined)
})

test('adapter rejects SDK stdio send without starting dsh', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'hp-dsh-no-sdk-spawn-'))
  const script = join(dir, 'fake-dsh.mjs')
  const marker = join(dir, 'spawned')
  writeFileSync(script, `#!/usr/bin/env node\nimport { writeFileSync } from 'node:fs'\nwriteFileSync(${JSON.stringify(marker)}, 'spawned')\n`)
  const transport = new DshSdkTransport({ bin: process.execPath, binArgs: [script], cwd: dir })
  const adapter = createAdapter({ sdk: transport })
  try {
    const sendCap = adapter.detect().find(item => item.name === 'session.send')
    assert.equal(sendCap.supported, false)
    await assert.rejects(
      () => adapter.sendMessage({
        text: 'hi', requestId: 'req-sdk', sessionRef: ref('native-1'),
      }, scope),
      error => error.code === 'UNSUPPORTED' && /web transport/.test(error.message),
    )
    assert.equal(existsSync(marker), false, 'SDK stdio process must not spawn for send')
  } finally {
    await transport.stop()
    rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 })
  }
})

test('mixed sdk+web reports history unsupported and default history is UNSUPPORTED', async () => {
  const sdk = new DshSdkTransport({ bin: process.execPath, binArgs: [] })
  const web = webTransport({ accepted: true })
  const mixed = createAdapter({ sdk, web })
  const historyCap = mixed.detect().find(item => item.name === 'history.read')
  assert.equal(historyCap.supported, false)
  assert.match(historyCap.reason, /web history|web-сесс/)
  assert.equal(historyCap.limits, null)

  const listed = await mixed.listSessions({}, scope)
  assert.equal(listed.sessions.length, 1)
  assert.equal(listed.sessions[0].native_session_id, 'web-1')
  await assert.rejects(
    () => mixed.getHistory({ sessionRef: ref('web-1') }, scope),
    error => error.code === 'UNSUPPORTED',
  )

  // Standalone SDK-only own-process history remains supported; explicit SDK
  // transport on a mixed adapter is not promoted to the engine capability.
  const sdkOnly = createAdapter({ sdk })
  const sdkCap = sdkOnly.detect().find(item => item.name === 'history.read')
  assert.equal(sdkCap.supported, true)
  assert.equal(sdkCap.limits.scope, 'own_process_memory_only')
  const own = await sdkOnly.getHistory({ sessionRef: ref('sdk-1') }, scope)
  assert.equal(own.schema, 'harnessport.history.v1')
  assert.equal(own.messages.length, 0)
  const explicit = await mixed.getHistory({ sessionRef: ref('sdk-1'), transport: 'sdk' }, scope)
  assert.equal(explicit.transport, 'sdk')
  assert.equal(explicit.messages.length, 0)
  await mixed.shutdown()
  await sdkOnly.shutdown()
})
