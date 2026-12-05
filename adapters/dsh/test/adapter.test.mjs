import test from 'node:test'
import assert from 'node:assert/strict'
import { createAdapter, handleRequest } from '../adapter.mjs'

function fakes({ sdkList = false } = {}) {
  const calls = { prompts: [], lists: [] }
  const sdk = {
    async listSessions() {
      if (!sdkList) throw Object.assign(new Error('SDK stdio не предоставляет session/list'), { code: 'UNSUPPORTED' })
      calls.lists.push('sdk')
      return []
    },
    async getHistory() { return [{ role: 'assistant', text: 'sdk history' }] },
    async prompt(ref, text) { calls.prompts.push({ ref, text }); return { sessionId: ref?.native_session_id ?? 'sdk-1' } },
    async stop() {},
  }
  const web = {
    async listSessions() {
      calls.lists.push('web')
      return [{ sessionId: 'web-1', title: 'web session' }]
    },
    async getHistory() { throw Object.assign(new Error('web history'), { code: 'UNSUPPORTED' }) },
    async prompt(ref) { calls.prompts.push({ ref, text: 'web' }); return { sessionId: ref?.native_session_id } },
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

test('sendMessage deduplicates by requestId and never mixes model', async () => {
  const { sdk, calls } = fakes()
  const adapter = createAdapter({ sdk })
  const first = await adapter.sendMessage({ text: 'hi', requestId: 'r1' }, scope)
  const second = await adapter.sendMessage({ text: 'hi', requestId: 'r1' }, scope)
  assert.equal(calls.prompts.length, 1)
  assert.deepEqual(first, second)
  await assert.rejects(() => adapter.sendMessage({ text: 'x', requestId: 'r2', model: 'other' }, scope), /model switch/)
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
