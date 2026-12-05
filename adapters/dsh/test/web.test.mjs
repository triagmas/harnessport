import test from 'node:test'
import assert from 'node:assert/strict'
import { DshWebTransport, validateWebBase } from '../transports/web.mjs'

test('web base accepts loopback only', () => {
  assert.equal(validateWebBase('http://127.0.0.1:3080').hostname, '127.0.0.1')
  assert.equal(validateWebBase('http://localhost:3080').hostname, 'localhost')
  for (const remote of ['http://192.168.1.2:3080', 'https://example.com', 'ftp://127.0.0.1']) {
    assert.throws(() => validateWebBase(remote), /loopback|http/)
  }
})

test('web transport lists and prompts through injected deps', async () => {
  const calls = []
  const deps = {
    loadToken: () => 'secret-token',
    login: async (base, token) => { calls.push(['login', base, token]); return 'cookie=1' },
    rpc: async (base, cookie, method, payload) => {
      calls.push(['rpc', method, payload])
      if (method === 'session/list') return { items: [{ sessionId: 'web-1' }] }
      return { accepted: true }
    },
  }
  const transport = new DshWebTransport({ base: 'http://127.0.0.1:3080', deps })
  const sessions = await transport.listSessions()
  assert.equal(sessions.length, 1)
  await transport.prompt({ native_session_id: 'web-1' }, 'hello')
  assert.equal(calls.filter(call => call[1] === 'session/prompt').length, 1)
  assert.equal(calls[0][2], 'secret-token')
})
