import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { createApi, validateRequestPath } from '../api.mjs'

function response(status, body, extra = {}) {
  const text = typeof body === 'string' ? body : JSON.stringify(body)
  return {
    status,
    ok: status >= 200 && status < 300,
    type: 'basic',
    text: async () => text,
    ...extra,
  }
}

function mockFetch(handler) {
  const calls = []
  const fn = async (url, init) => {
    calls.push({ url, init })
    return handler(url, init, calls.length)
  }
  fn.calls = calls
  return fn
}

const REF = {
  installation: { environment_id: 'env-a', engine_id: 'dsh', installation_id: 'inst-a' },
  native_session_id: 'ses-1',
  project_id: 'proj-a',
}

test('route allowlist rejects forged routes, methods, query, traversal and encoding', () => {
  const invalid = [
    ['GET', '/v1/../../etc/passwd'],
    ['GET', '/v1/sessions/%2e%2e/secret'],
    ['GET', '/v1/sessions?environment_id=a&evil=1'],
    ['POST', '/v1/health'],
    ['DELETE', '/v1/health'],
    ['POST', '/v1/environments'],
    ['GET', '/v1/tasks/abc/../../x'],
    ['GET', '/v1//health'],
    ['GET', 'http://evil.example/v1/health'],
    ['GET', '/r9/index.html'],
    ['GET', '/v1/sessions'],
  ]
  assert.equal(validateRequestPath('GET', '/v1/health'), null)
  assert.equal(validateRequestPath('POST', '/v1/sessions/history'), null)
  assert.equal(validateRequestPath('POST', '/v1/sessions/attach'), null)
  assert.equal(validateRequestPath('GET', '/v1/sessions?environment_id=env-1'), null)
  for (const [method, path] of invalid) {
    assert.ok(validateRequestPath(method, path), `expected reject: ${method} ${path}`)
  }
})

test('createApi sends token only in Authorization and respects memory-only logout', async () => {
  const fetchImpl = mockFetch(() => response(200, { ok: true }))
  const api = createApi({ fetchImpl })
  assert.equal(api.hasToken(), false)
  assert.equal(api.setToken('bad token'), false)
  assert.equal(api.setToken(''), false)
  assert.equal(api.setToken('fixture-token-123'), true)
  const result = await api.meta()
  assert.equal(result.ok, true)
  const call = fetchImpl.calls.at(0)
  assert.equal(call.url, '/v1/r7')
  assert.equal(call.init.headers.Authorization, 'Bearer fixture-token-123')
  assert.equal(call.init.redirect, 'error')
  assert.equal(call.init.credentials, 'same-origin')
  assert.equal(call.init.cache, 'no-store')
  assert.equal(call.init.referrerPolicy, 'no-referrer')
  assert.ok(!call.url.includes('fixture-token'))
  api.clearToken()
  assert.equal(api.hasToken(), false)
  await api.meta()
  assert.equal(fetchImpl.calls[1].init.headers.Authorization, undefined)
})

test('401 clears token, invokes unauthorized handler, and does not retry', async () => {
  let unauthorized = 0
  const fetchImpl = mockFetch(() => response(401, { code: 'NOT_AUTHENTICATED', message: 'nope' }))
  const api = createApi({ fetchImpl, onUnauthorized: () => { unauthorized += 1 } })
  api.setToken('fixture-token-123')
  const result = await api.meta()
  assert.equal(result.ok, false)
  assert.equal(result.status, 401)
  assert.equal(result.error.code, 'NOT_AUTHENTICATED')
  assert.equal(api.hasToken(), false)
  assert.equal(unauthorized, 1)
  assert.equal(fetchImpl.calls.length, 1)
})

test('mutations are single-shot, redirects are not followed and network errors are structured', async () => {
  let calls = 0
  const redirectApi = createApi({
    fetchImpl: async () => {
      calls += 1
      return response(302, '')
    },
  })
  redirectApi.setToken('fixture-token-123')
  const redirected = await redirectApi.createTask({ sessionRef: REF, text: 'hello', requestId: 'req-1' })
  assert.equal(redirected.ok, false)
  assert.equal(redirected.kind, 'redirect')
  assert.equal(calls, 1)

  const networkApi = createApi({ fetchImpl: async () => { throw new TypeError('fetch failed') } })
  networkApi.setToken('fixture-token-123')
  const network = await networkApi.createTask({ sessionRef: REF, text: 'hello', requestId: 'req-2' })
  assert.equal(network.ok, false)
  assert.equal(network.kind, 'network')
  assert.equal(network.status, 0)
})

test('baseOrigin must be loopback and request bodies are exact', async () => {
  assert.throws(() => createApi({ baseOrigin: 'http://evil.example' }))
  assert.throws(() => createApi({ baseOrigin: 'ftp://127.0.0.1' }))
  const fetchImpl = mockFetch(() => response(202, { state: 'unknown' }))
  const api = createApi({ fetchImpl, baseOrigin: 'http://127.0.0.1:41801' })
  api.setToken('fixture-token-123')
  await api.createTask({ sessionRef: REF, text: 'hello', requestId: 'req-1' })
  const call = fetchImpl.calls[0]
  assert.equal(call.url, 'http://127.0.0.1:41801/v1/tasks')
  assert.equal(call.init.method, 'POST')
  assert.deepEqual(JSON.parse(call.init.body), { session_ref: REF, text: 'hello', request_id: 'req-1' })
  assert.equal(call.init.headers['Content-Type'], 'application/json')
})

test('history/attach methods use exact SessionRef and valid encoded-free routes', async () => {
  const fetchImpl = mockFetch((url) => {
    if (url === '/v1/sessions/history') return response(501, { code: 'UNSUPPORTED', message: 'history disabled' })
    if (url === '/v1/sessions/attach') return response(200, { attachment_id: 'http-att-1' })
    return response(200, {})
  })
  const api = createApi({ fetchImpl })
  api.setToken('fixture-token-123')
  const history = await api.sessionHistory(REF)
  assert.equal(history.ok, false)
  assert.equal(history.status, 501)
  assert.deepEqual(JSON.parse(fetchImpl.calls[0].init.body), { session_ref: REF })
  await api.attachSession(REF)
  assert.deepEqual(JSON.parse(fetchImpl.calls[1].init.body), { session_ref: REF })
  await api.pollAttachment('http-att-1', { maxEvents: 999 })
  assert.equal(fetchImpl.calls[2].url, '/v1/sessions/http-att-1/poll')
  assert.deepEqual(JSON.parse(fetchImpl.calls[2].init.body), { max_events: 100 })
  await api.detachAttachment('http-att-1')
  assert.equal(fetchImpl.calls[3].url, '/v1/sessions/http-att-1/detach')
})

test('refreshEvents is scoped, bounded and parses SSE cursor/events without retry', async () => {
  const frames = [
    'event: core\ndata: {"event_id":"e1","task_id":"t1","session_ref":{"installation":{"environment_id":"env-a","engine_id":"dsh","installation_id":"inst-a"},"native_session_id":"ses-1"}}\n\n',
    'event: core\ndata: {"event_id":"e2","task_id":"t2","session_ref":{"installation":{"environment_id":"env-a","engine_id":"dsh","installation_id":"inst-a"},"native_session_id":"ses-1"}}\n\n',
    'event: cursor\ndata: {"cursor":2,"gap":false}\n\n',
  ].join('')
  const fetchImpl = mockFetch(() => response(200, frames, { headers: { 'content-type': 'text/event-stream' } }))
  const api = createApi({ fetchImpl })
  api.setToken('fixture-token-123')
  const result = await api.refreshEvents({ environmentId: 'env-a', installationId: 'inst-a', sessionId: 'ses-1', limit: 1, timeoutMs: 200 })
  assert.equal(result.ok, true)
  assert.equal(result.data.events.length, 1)
  assert.equal(result.data.events[0].event_id, 'e1')
  assert.equal(result.data.dropped, true)
  assert.equal(fetchImpl.calls.length, 1)
  assert.ok(fetchImpl.calls[0].url.startsWith('/v1/events?environment_id=env-a&installation_id=inst-a&session_id=ses-1'))
  // Missing scope must not execute a fetch at all.
  const before = fetchImpl.calls.length
  const bad = await api.refreshEvents({ environmentId: 'env-a' })
  assert.equal(bad.ok, false)
  assert.equal(fetchImpl.calls.length, before)
})

test('static client source never writes token to storage, URL, cookie or console', () => {
  const source = readFileSync(new URL('../api.mjs', import.meta.url), 'utf8')
  for (const forbidden of ['localStorage', 'sessionStorage', 'document.cookie', 'console.', 'history.pushState', 'location.href', 'innerHTML']) {
    assert.equal(source.includes(forbidden), false, `api.mjs must not contain ${forbidden}`)
  }
})
