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

test('query IDs are percent-encoded opaque values; path route IDs stay strict and project_id stays out of URLs', async () => {
  const unicode = '/home/test/Проект one'
  const windows = 'C:\\Users\\Тест\\Project One'
  const calls = []
  const api = createApi({
    fetchImpl: async (url, init) => {
      calls.push({ url, init })
      return response(200, { items: [], events: [], cursor: null })
    },
  })
  assert.equal(api.setToken('synthetic-token-for-test'), true)
  await api.sessions(unicode)
  assert.equal(calls.at(-1).url, `/v1/sessions?environment_id=${encodeURIComponent(unicode)}`)
  assert.ok(!calls.at(-1).url.includes('project_id'))
  await api.approvals(windows)
  assert.ok(calls.at(-1).url.includes(`session_id=${encodeURIComponent(windows)}`))
  await api.refreshEvents({ environmentId: unicode, installationId: windows, sessionId: 'sess / Unicode', limit: 1 })
  const eventsUrl = calls.at(-1).url
  assert.ok(eventsUrl.includes(`environment_id=${encodeURIComponent(unicode)}`))
  assert.ok(eventsUrl.includes(`installation_id=${encodeURIComponent(windows)}`))
  assert.ok(eventsUrl.includes(`session_id=${encodeURIComponent('sess / Unicode')}`))
  assert.ok(!eventsUrl.includes('project_id'))
  for (const call of calls) {
    assert.ok(!call.url.includes('/home/test/'), 'raw path must not be interpolated into a URL')
    assert.ok(!call.url.includes('C:\\'), 'raw Windows path must not be interpolated into a URL')
  }
  const history = await api.sessionHistory({
    installation: { environment_id: unicode, engine_id: 'pi', installation_id: windows },
    native_session_id: 'native / 1',
    project_id: unicode,
  })
  assert.equal(history.ok, true)
  assert.equal(calls.at(-1).url, '/v1/sessions/history')
  assert.ok(!calls.at(-1).url.includes('project_id'))

  // Encoded opaque query values are accepted; raw injection/traversal and
  // percent-encoding in the pathname are rejected.
  assert.equal(validateRequestPath('GET', `/v1/sessions?environment_id=${encodeURIComponent(unicode)}`), null)
  assert.equal(validateRequestPath('GET', `/v1/sessions?environment_id=${encodeURIComponent(windows)}`), null)
  assert.equal(validateRequestPath('GET', `/v1/events?environment_id=${encodeURIComponent(unicode)}&installation_id=inst-a`), null)
  assert.notEqual(validateRequestPath('GET', `/v1/sessions?environment_id=${unicode}`), null)
  assert.notEqual(validateRequestPath('GET', '/v1/sessions?environment_id=/home/test'), null)
  assert.notEqual(validateRequestPath('GET', '/v1/sessions?environment_id=a&project_id=b'), null)
  assert.notEqual(validateRequestPath('GET', '/v1/sessions?environment_id=a%2'), null)
  assert.notEqual(validateRequestPath('GET', '/v1/sessions?environment_id=%20%20'), null)
  // Encoded separators stay inside one opaque query value; raw injection above
  // already added a second query key and was rejected.
  assert.equal(validateRequestPath('GET', '/v1/sessions?environment_id=a%26evil%3D1'), null)
  assert.notEqual(validateRequestPath('GET', '/v1/tasks/%2e%2e/secret'), null)
  assert.notEqual(validateRequestPath('GET', '/v1/tasks/abc%2F..%2Fx'), null)
  assert.notEqual(validateRequestPath('GET', '/v1/tasks/../x'), null)
  assert.equal(validateRequestPath('GET', '/v1/events?environment_id=en%20v&installation_id=in%2Fst&session_id=s%3A1'), null)
  assert.equal(validateRequestPath('GET', '/v1/tasks?limit=5'), null)
})

test('old 401/200 bodies after clearToken or a new token are stale and never clear the new token', async () => {
  let handled = 0
  let resolveOld401
  const old401 = new Promise(resolve => { resolveOld401 = resolve })
  const calls = []
  const api = createApi({
    fetchImpl: (url, init) => {
      calls.push({ url, init })
      return old401
    },
    onUnauthorized: () => { handled += 1 },
  })
  assert.equal(api.authGeneration, 0)
  assert.equal(api.setToken('synthetic-old-token-1'), true)
  const generationOld = api.authGeneration
  const pending = api.request('/v1/health')
  await Promise.resolve()
  assert.equal(calls.length, 1)
  assert.equal(api.setToken('synthetic-new-token-2'), true)
  assert.ok(api.authGeneration > generationOld)
  assert.equal(api.hasToken(), true)
  assert.equal(calls[0].init.signal.aborted, true)
  resolveOld401(response(401, { code: 'NOT_AUTHENTICATED', message: 'old token rejected' }))
  const result = await pending
  assert.equal(result.ok, false)
  assert.equal(result.kind, 'stale')
  assert.equal(api.hasToken(), true)
  assert.equal(handled, 0)

  // Old successful body after token switch is discarded before parsing.
  let resolveText
  const lateTextApi = createApi({
    fetchImpl: async () => ({
      ...response(200, {}),
      text: () => new Promise(resolve => { resolveText = resolve }),
    }),
    onUnauthorized: () => { handled += 1 },
  })
  assert.equal(lateTextApi.setToken('synthetic-old-token-3'), true)
  const inFlight = lateTextApi.request('/v1/health')
  await new Promise(resolve => setTimeout(resolve, 0))
  assert.equal(lateTextApi.setToken('synthetic-new-token-4'), true)
  resolveText(JSON.stringify({ ok: true, secret: 'old-private-payload' }))
  const staleBody = await inFlight
  assert.equal(staleBody.ok, false)
  assert.equal(staleBody.kind, 'stale')
  assert.equal(staleBody.data, undefined)
  assert.equal(lateTextApi.hasToken(), true)
  assert.equal(handled, 0)

  // Current 401 invalidates exactly once and aborts other active requests.
  let abortOther = false
  let firstResolve
  let secondSignal = null
  const authApi = createApi({
    fetchImpl: (url, init) => {
      if (url === '/v1/environments') {
        secondSignal = init.signal
        return new Promise((resolve, reject) => {
          init.signal.addEventListener('abort', () => {
            abortOther = true
            reject(Object.assign(new Error('aborted'), { name: 'AbortError' }))
          })
        })
      }
      return new Promise(resolve => { firstResolve = resolve })
    },
    onUnauthorized: () => { handled += 1 },
  })
  assert.equal(authApi.setToken('synthetic-current-token'), true)
  const first = authApi.request('/v1/health')
  const second = authApi.request('/v1/environments')
  await new Promise(resolve => setTimeout(resolve, 0))
  firstResolve(response(401, { code: 'NOT_AUTHENTICATED', message: 'token expired' }))
  const firstResult = await first
  const secondResult = await second
  assert.equal(firstResult.ok, false)
  assert.equal(firstResult.status, 401)
  assert.equal(secondResult.ok, false)
  assert.equal(abortOther, true)
  assert.equal(handled, 1)
  assert.equal(authApi.hasToken(), false)
  const generationAfter = authApi.authGeneration
  authApi.clearToken()
  assert.ok(authApi.authGeneration > generationAfter)
})

test('clearToken aborts an active fetch and a stale redirect is never followed', async () => {
  let aborted = false
  let resolveRedirect
  const api = createApi({
    fetchImpl: (url, init) => {
      if (url === '/v1/health') {
        return new Promise((resolve, reject) => {
          init.signal.addEventListener('abort', () => {
            aborted = true
            reject(Object.assign(new Error('aborted'), { name: 'AbortError' }))
          })
        })
      }
      return new Promise(resolve => { resolveRedirect = resolve })
    },
  })
  api.setToken('synthetic-token-abort')
  const pending = api.request('/v1/health')
  await new Promise(resolve => setTimeout(resolve, 0))
  api.clearToken()
  const result = await pending
  assert.equal(aborted, true)
  assert.equal(result.ok, false)
  assert.equal(result.kind, 'stale')

  const redirectApi = createApi({ fetchImpl: async () => response(302, '') })
  redirectApi.setToken('synthetic-token-redirect')
  const redirect = await redirectApi.health()
  assert.equal(redirect.ok, false)
  assert.equal(redirect.kind, 'redirect')

  // A redirect that resolves after the token changed belongs to the old auth
  // generation and must be discarded as stale, never surfaced or followed.
  let resolveOldRedirect
  const staleRedirectApi = createApi({
    fetchImpl: () => new Promise(resolve => { resolveOldRedirect = resolve }),
  })
  staleRedirectApi.setToken('synthetic-token-old-redirect')
  const pendingRedirect = staleRedirectApi.health()
  await new Promise(resolve => setTimeout(resolve, 0))
  staleRedirectApi.setToken('synthetic-token-new-redirect')
  resolveOldRedirect(response(302, 'https://example.invalid/'))
  const staleRedirect = await pendingRedirect
  assert.equal(staleRedirect.ok, false)
  assert.equal(staleRedirect.kind, 'stale')
})

test('logout detach keeps its old bearer across clearToken, is not aborted, and a late result is stale without touching a new token', async () => {
  let resolveDetach
  let detachInit = null
  const detachUrl = []
  const api = createApi({
    fetchImpl: (url, init) => {
      detachUrl.push(url)
      detachInit = init
      return new Promise(resolve => { resolveDetach = resolve })
    },
  })
  assert.equal(api.setToken('synthetic-old-logout-token'), true)
  const pending = api.detachAttachment('http-att-old', { logoutDetach: true })
  await Promise.resolve()
  assert.equal(detachUrl.length, 1)
  assert.equal(detachUrl[0], '/v1/sessions/http-att-old/detach')
  assert.equal(detachInit.method, 'POST')
  assert.equal(detachInit.headers.Authorization, 'Bearer synthetic-old-logout-token')
  api.clearToken()
  assert.equal(api.hasToken(), false)
  assert.equal(detachInit.signal.aborted, false, 'logout detach must survive auth clearing')
  assert.equal(api.setToken('synthetic-new-login-token'), true)
  resolveDetach(response(200, { detached: true }))
  const result = await pending
  assert.equal(result.ok, false)
  assert.equal(result.kind, 'stale')
  assert.equal(api.hasToken(), true)

  // Ordinary requests are still aborted by clearToken/auth change.
  let ordinaryInit = null
  let ordinaryAborted = false
  const ordinaryApi = createApi({
    fetchImpl: (url, init) => {
      ordinaryInit = init
      return new Promise((_, reject) => {
        init.signal.addEventListener('abort', () => {
          ordinaryAborted = true
          reject(Object.assign(new Error('aborted'), { name: 'AbortError' }))
        }, { once: true })
      })
    },
  })
  ordinaryApi.setToken('synthetic-old-ordinary-token')
  const ordinaryPending = ordinaryApi.health()
  await new Promise(resolve => setTimeout(resolve, 0))
  ordinaryApi.clearToken()
  assert.equal(ordinaryInit.signal.aborted, true)
  assert.equal(ordinaryAborted, true)
  const ordinaryResult = await ordinaryPending
  assert.equal(ordinaryResult.ok, false)
  assert.equal(ordinaryResult.kind, 'stale')
})

test('static client source never writes token to storage, URL, cookie or console', () => {
  const source = readFileSync(new URL('../api.mjs', import.meta.url), 'utf8')
  for (const forbidden of ['localStorage', 'sessionStorage', 'document.cookie', 'console.', 'history.pushState', 'location.href', 'innerHTML']) {
    assert.equal(source.includes(forbidden), false, `api.mjs must not contain ${forbidden}`)
  }
})
