import test from 'node:test'
import { mkdtempSync, writeFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'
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

test('web watch follows session/follow and closes on turn/end', async () => {
  const calls = []
  const deps = {
    loadToken: () => 'token',
    login: async () => 'cookie=1',
    openMux: async () => ({
      stream(endpoint, payload, handlers) {
        calls.push([endpoint, payload])
        setTimeout(() => {
          handlers.onItem({ event: { type: 'turn/start' } })
          handlers.onItem({ event: { type: 'message', text: 'hey' } })
          handlers.onItem({ event: { type: 'turn/end' } })
        }, 0)
        return { close() { calls.push(['closed']) } }
      },
    }),
  }
  const transport = new DshWebTransport({ base: 'http://127.0.0.1:3080', deps })
  const frames = await transport.watch({ native_session_id: 'web-1' }, { timeoutMs: 1000 })
  assert.equal(frames.length, 3)
  assert.equal(calls[0][0], 'session/follow')
  assert.equal(calls[0][1].args.request.address.sessionId, 'web-1')
  assert.ok(calls.some(call => call[0] === 'closed'))
})

test('watch error rejects typed disconnect and closes owned mux', async () => {
  const closed = []
  const deps = {
    loadToken: () => 'token',
    login: async () => 'cookie=1',
    openMux: async () => ({
      stream(endpoint, payload, handlers) {
        setTimeout(() => handlers.onError(new Error('socket reset')), 0)
        return { close() { closed.push(endpoint) } }
      },
      close() { closed.push('mux') },
    }),
  }
  const transport = new DshWebTransport({ base: 'http://127.0.0.1:3080', deps })
  await assert.rejects(
    () => transport.watch({ native_session_id: 'web-1' }, { timeoutMs: 1000 }),
    error => error.code === 'DISCONNECTED' && /обрыв/.test(error.message),
  )
  assert.ok(closed.includes('session/follow'))
  assert.ok(closed.includes('mux'))
})

test('watch deadline aborts pending openMux connect', async () => {
  let aborted = false
  const deps = {
    loadToken: () => 'token',
    login: async () => 'cookie=1',
    openMux: (base, cookie, { signal } = {}) => new Promise((resolve, reject) => {
      signal?.addEventListener('abort', () => {
        aborted = true
        reject(new Error('mux: открытие отменено'))
      }, { once: true })
    }),
  }
  const transport = new DshWebTransport({ base: 'http://127.0.0.1:3080', deps })
  await assert.rejects(
    () => transport.watch({ native_session_id: 'web-1' }, { timeoutMs: 50 }),
    error => error.code === 'DISCONNECTED' && /таймаут/.test(error.message),
  )
  assert.equal(aborted, true, 'connect должен быть отменён')
})

test('repeated watch closes every mux without leaks', async () => {
  const closed = []
  const deps = {
    loadToken: () => 'token',
    login: async () => 'cookie=1',
    openMux: async () => {
      const mux = {
        stream(endpoint, payload, handlers) {
          setTimeout(() => handlers.onEnd(), 0)
          return { close() { closed.push('subscription') } }
        },
        close() { closed.push('mux') },
      }
      return mux
    },
  }
  const transport = new DshWebTransport({ base: 'http://127.0.0.1:3080', deps })
  await transport.watch({ native_session_id: 'web-1' }, { timeoutMs: 500 })
  await transport.watch({ native_session_id: 'web-1' }, { timeoutMs: 500 })
  assert.equal(closed.filter(value => value === 'mux').length, 2)
  assert.equal(closed.filter(value => value === 'subscription').length, 2)
})

test('legacy openMux routes error to streaming onError instead of TypeError', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'hp-fake-ws-'))
  const module = join(dir, 'fake-ws.mjs')
  writeFileSync(module, `export class WebSocket {
    constructor() {
      this.handlers = {}
      setTimeout(() => this.handlers.open?.(), 0)
      setTimeout(() => this.handlers.error?.(new Error('boom')), 5)
    }
    on(event, handler) { this.handlers[event] = handler }
    send() {}
    close() { this.handlers.close?.() }
  }
`)
  const previous = process.env.DSH_WS_PATH
  process.env.DSH_WS_PATH = module
  try {
    const { openMux } = await import('../../../daemon/src/web.mjs')
    const mux = await openMux('http://127.0.0.1:3080', 'cookie=1')
    const errors = []
    mux.stream('session/follow', { args: {} }, {
      onItem() {},
      onError: error => errors.push(error.message),
      onEnd() {},
    })
    await new Promise(resolve => setTimeout(resolve, 30))
    assert.deepEqual(errors, ['boom'])
  } finally {
    if (previous === undefined) delete process.env.DSH_WS_PATH
    else process.env.DSH_WS_PATH = previous
    rmSync(dir, { recursive: true, force: true })
  }
})

test('legacy openMux aborts connecting socket on signal', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'hp-fake-ws-abort-'))
  const module = join(dir, 'fake-ws.mjs')
  writeFileSync(module, `export const instances = []
export class WebSocket {
  constructor() {
    this.handlers = {}
    this.closed = false
    this.terminated = false
    instances.push(this)
  }
  on(event, handler) { this.handlers[event] = handler }
  send() {}
  close() { this.closed = true }
  terminate() { this.terminated = true }
}
`)
  const previous = process.env.DSH_WS_PATH
  process.env.DSH_WS_PATH = module
  try {
    const { openMux } = await import('../../../daemon/src/web.mjs')
    const fake = await import(pathToFileURL(module).href)
    const controller = new AbortController()
    const pending = openMux('http://127.0.0.1:3080', 'cookie=1', { signal: controller.signal })
    setTimeout(() => controller.abort(), 10)
    await assert.rejects(pending, /отменено/)
    const socket = fake.instances[0]
    assert.ok(socket.closed || socket.terminated, 'connecting socket закрыт/terminated')
    // Поздний open после abort не должен ломать teardown.
    socket.handlers.open?.()
  } finally {
    if (previous === undefined) delete process.env.DSH_WS_PATH
    else process.env.DSH_WS_PATH = previous
    rmSync(dir, { recursive: true, force: true })
  }
})
