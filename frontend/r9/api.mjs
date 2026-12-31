// R9 same-origin API client. The token lives only in this closure: never in
// URLs, storage, cookies, DOM attributes or console output. Mutations are
// single-shot; every result is structured and callers decide what to display.

const LOOPBACK_ORIGIN = /^https?:\/\/(?:127\.0\.0\.1|localhost|\[::1\])(?::\d{1,5})?$/
const SEGMENT = '[A-Za-z0-9._:-]+'
const MAX_RESPONSE_BYTES = 2_000_000

const ROUTES = [
  ['GET', /^\/v1\/(?:health|r7|environments|runtimes|capabilities|engines|projects|models|tools)$/],
  ['GET', /^\/v1\/sessions$/],
  ['POST', /^\/v1\/sessions\/history$/],
  ['POST', /^\/v1\/sessions\/attach$/],
  ['POST', new RegExp(`^/v1/sessions/${SEGMENT}/(?:poll|detach)$`)],
  ['GET', /^\/v1\/tasks$/],
  ['POST', /^\/v1\/tasks$/],
  ['GET', new RegExp(`^/v1/tasks/${SEGMENT}$`)],
  ['POST', new RegExp(`^/v1/tasks/${SEGMENT}/cancel$`)],
  ['GET', /^\/v1\/(?:approvals|questions)$/],
  ['POST', new RegExp(`^/v1/(?:approvals|questions)/${SEGMENT}/resolve$`)],
  ['GET', /^\/v1\/events$/],
  ['GET', new RegExp(`^/v1/requests/${SEGMENT}/${SEGMENT}/${SEGMENT}$`)],
]

const QUERY_ALLOWED = {
  '/v1/sessions': new Set(['environment_id']),
  '/v1/tasks': new Set(['limit']),
  '/v1/approvals': new Set(['session_id']),
  '/v1/questions': new Set(['session_id']),
  '/v1/events': new Set(['environment_id', 'installation_id', 'session_id', 'task_id', 'cursor', 'stream_id']),
}

function safeMessage(value) {
  if (typeof value !== 'string') return 'Запрос не выполнен'
  const cleaned = value.replace(/[\u0000-\u001f\u007f]+/g, ' ').trim()
  return cleaned.length > 400 ? `${cleaned.slice(0, 397)}...` : cleaned || 'Запрос не выполнен'
}

function validId(value) {
  return typeof value === 'string' && new RegExp(`^${SEGMENT}$`).test(value)
}

function validateQuery(pathname, query) {
  if (!query) return null
  const allowed = QUERY_ALLOWED[pathname]
  if (!allowed) return 'query не разрешён для этого маршрута'
  const pairs = query.split('&')
  if (pairs.length === 0 || pairs.length > 6) return 'слишком много query-параметров'
  const seen = new Set()
  for (const pair of pairs) {
    const index = pair.indexOf('=')
    if (index <= 0) return 'некорректный query'
    const key = pair.slice(0, index)
    const value = pair.slice(index + 1)
    if (!allowed.has(key) || seen.has(key)) return 'query-параметр не разрешён'
    seen.add(key)
    if (key === 'cursor') {
      if (!/^\d{1,15}$/.test(value)) return 'cursor должен быть числом'
    } else if (key === 'limit') {
      if (!/^\d{1,3}$/.test(value) || Number(value) < 1 || Number(value) > 100) return 'limit вне диапазона'
    } else if (!validId(value)) {
      return 'значение query содержит недопустимые символы'
    }
  }
  return null
}

export function validateRequestPath(method, path) {
  if (typeof method !== 'string' || !['GET', 'POST'].includes(method)) return 'метод не разрешён'
  if (typeof path !== 'string' || path.length > 512) return 'путь невалиден'
  if (!path.startsWith('/v1/')) return 'разрешены только /v1/...'
  if (/[\\#\s\u0000-\u001f\u007f%]/.test(path)) return 'путь содержит запрещённые символы'
  if (path.includes('//') || path.includes('..')) return 'путь содержит запрещённую последовательность'
  const question = path.indexOf('?')
  const pathname = question === -1 ? path : path.slice(0, question)
  const query = question === -1 ? '' : path.slice(question + 1)
  const queryError = validateQuery(pathname, query)
  if (queryError) return queryError
  if (method === 'GET' && pathname === '/v1/sessions' && !query) return 'для /v1/sessions нужен environment_id'
  if (method === 'GET' && question !== -1 && !QUERY_ALLOWED[pathname]) return 'query не разрешён'
  const matched = ROUTES.some(([allowedMethod, pattern]) => allowedMethod === method && pattern.test(pathname))
  return matched ? null : 'маршрут или метод не разрешён'
}

function failure(status, code, message, kind = 'http') {
  return { ok: false, status, kind, error: { code, message: safeMessage(message) } }
}

function parseJson(text) {
  if (typeof text !== 'string' || text.trim() === '') return { value: null, ok: true }
  if (text.length > MAX_RESPONSE_BYTES) return { value: null, ok: false }
  try {
    return { value: JSON.parse(text), ok: true }
  } catch {
    return { value: null, ok: false }
  }
}

function errorFromBody(body, status) {
  const source = body && typeof body === 'object' ? body : {}
  const nested = source.error && typeof source.error === 'object' ? source.error : {}
  const code = typeof source.code === 'string' ? source.code : typeof nested.code === 'string' ? nested.code : `HTTP_${status}`
  const message = source.message ?? nested.message ?? `HTTP ${status}`
  return { code: safeMessage(code).slice(0, 80), message: safeMessage(message) }
}

export function createApi({ fetchImpl = globalThis.fetch?.bind(globalThis), baseOrigin = '', onUnauthorized = () => {} } = {}) {
  if (typeof fetchImpl !== 'function') throw new Error('fetch недоступен')
  if (baseOrigin !== '' && !LOOPBACK_ORIGIN.test(baseOrigin)) {
    throw new Error('baseOrigin должен быть loopback same-origin')
  }
  let token = ''

  function setToken(value) {
    if (typeof value !== 'string') return false
    const trimmed = value.trim()
    if (!trimmed || trimmed.length > 4096 || /[\u0000-\u0020\u007f]/.test(trimmed)) return false
    token = trimmed
    return true
  }

  function clearToken() {
    token = ''
  }

  function hasToken() {
    return token.length > 0
  }

  function authorizationHeaders(extra = {}) {
    const headers = { ...extra }
    if (token) headers.Authorization = `Bearer ${token}`
    return headers
  }

  async function rawFetch(path, { method = 'GET', body, signal, headers = {}, auth = true } = {}) {
    const invalid = validateRequestPath(method, path)
    if (invalid) return { ok: false, error: failure(0, 'INVALID_REQUEST', invalid, 'invalid') }
    const url = baseOrigin ? `${baseOrigin}${path}` : path
    const requestHeaders = auth ? authorizationHeaders(headers) : { ...headers }
    // Never pass credentials cross-origin; the URL is always same-origin relative
    // or an explicit loopback baseOrigin.
    const init = {
      method,
      headers: requestHeaders,
      credentials: 'same-origin',
      cache: 'no-store',
      redirect: 'error',
      referrerPolicy: 'no-referrer',
      signal,
    }
    if (body !== undefined) {
      requestHeaders['Content-Type'] = 'application/json'
      init.body = JSON.stringify(body)
    }
    let response
    try {
      response = await fetchImpl(url, init)
    } catch (error) {
      if (signal?.aborted || error?.name === 'AbortError') {
        return { ok: false, error: failure(0, 'ABORTED', 'Запрос отменён', 'aborted') }
      }
      return { ok: false, error: failure(0, 'NETWORK', 'Соединение с локальным Core потеряно', 'network') }
    }
    if (!response || typeof response.status !== 'number') {
      return { ok: false, error: failure(0, 'NETWORK', 'Некорректный ответ', 'network') }
    }
    if (response.type === 'opaqueredirect' || (response.status >= 300 && response.status < 400)) {
      return { ok: false, error: failure(0, 'REDIRECT_BLOCKED', 'Перенаправление запрещено', 'redirect') }
    }
    if (response.status === 401) {
      token = ''
      try { onUnauthorized() } catch { /* UI handler must not break auth clearing */ }
    }
    return { ok: true, response }
  }

  async function request(path, { method = 'GET', body, signal, headers = {} } = {}) {
    const raw = await rawFetch(path, { method, body, signal, headers })
    if (!raw.ok) return raw.error
    const { response } = raw
    let text
    try {
      text = await response.text()
    } catch (error) {
      if (signal?.aborted || error?.name === 'AbortError') {
        return failure(0, 'ABORTED', 'Запрос отменён', 'aborted')
      }
      return failure(0, 'NETWORK', 'Ответ Core прерван', 'network')
    }
    const parsed = parseJson(text)
    if (!parsed.ok) {
      if (text.length > MAX_RESPONSE_BYTES) return failure(response.status, 'RESPONSE_TOO_LARGE', 'Ответ Core слишком большой')
      if (response.ok) return failure(response.status, 'INVALID_JSON', 'Core вернул некорректный JSON')
    }
    if (!response.ok) {
      const info = errorFromBody(parsed.value, response.status)
      return {
        ok: false,
        status: response.status,
        kind: response.status === 403 ? 'denied' : 'http',
        error: info,
        // Task endpoints may return a typed TaskRecord with HTTP 502. The
        // caller validates its identity and state before showing anything.
        data: parsed.value,
      }
    }
    return { ok: true, status: response.status, data: parsed.value }
  }

  const get = (path, options = {}) => request(path, { ...options, method: 'GET' })
  const post = (path, body, options = {}) => request(path, { ...options, method: 'POST', body })

  function apiSessions(environmentId, options = {}) {
    if (!validId(environmentId)) return Promise.resolve(failure(0, 'INVALID_REQUEST', 'невалидный environment_id', 'invalid'))
    return get(`/v1/sessions?environment_id=${environmentId}`, options)
  }

  function apiTasks(limit = 20, options = {}) {
    const bounded = Math.min(Math.max(Number(limit) || 20, 1), 100)
    return get(`/v1/tasks?limit=${bounded}`, options)
  }

  function apiApprovals(kind, sessionId, options = {}) {
    if (kind !== 'approvals' && kind !== 'questions') return Promise.resolve(failure(0, 'INVALID_REQUEST', 'невалидный тип', 'invalid'))
    const suffix = sessionId ? `?session_id=${sessionId}` : ''
    if (sessionId && !validId(sessionId)) return Promise.resolve(failure(0, 'INVALID_REQUEST', 'невалидный session_id', 'invalid'))
    return get(`/v1/${kind}${suffix}`, options)
  }

  async function refreshEvents({ environmentId, installationId, sessionId, cursor = 0, limit = 50, signal, timeoutMs = 2500 } = {}) {
    if (!validId(environmentId) || !validId(installationId)) {
      return failure(0, 'INVALID_REQUEST', 'нужны environment_id и installation_id', 'invalid')
    }
    if (sessionId !== undefined && !validId(sessionId)) return failure(0, 'INVALID_REQUEST', 'невалидный session_id', 'invalid')
    const bounded = Math.min(Math.max(Number(limit) || 50, 1), 100)
    const safeCursor = Number.isInteger(cursor) && cursor >= 0 ? cursor : 0
    const params = [`environment_id=${environmentId}`, `installation_id=${installationId}`]
    if (sessionId) params.push(`session_id=${sessionId}`)
    if (safeCursor) params.push(`cursor=${safeCursor}`)
    const path = `/v1/events?${params.join('&')}`

    const controller = new AbortController()
    let timedOut = false
    const timer = setTimeout(() => { timedOut = true; controller.abort() }, Math.max(100, Math.min(Number(timeoutMs) || 2500, 10000)))
    const abortFromCaller = () => controller.abort()
    if (signal) {
      if (signal.aborted) controller.abort()
      else signal.addEventListener('abort', abortFromCaller, { once: true })
    }
    const cleanup = () => {
      clearTimeout(timer)
      signal?.removeEventListener('abort', abortFromCaller)
    }

    try {
      const raw = await rawFetch(path, { method: 'GET', signal: controller.signal, headers: { Accept: 'text/event-stream' } })
      if (!raw.ok) return raw.error
      const { response } = raw
      if (!response.ok) {
        let text = ''
        try { text = await response.text() } catch { /* ignore */ }
        const parsed = parseJson(text)
        const info = errorFromBody(parsed.value, response.status)
        return { ok: false, status: response.status, kind: response.status === 403 ? 'denied' : 'http', error: info }
      }

      const events = []
      let cursorValue = null
      let gap = false
      let denied = false
      const consume = (buffer) => {
        const frames = buffer.split(/\r?\n\r?\n/)
        const tail = frames.pop() ?? ''
        for (const frame of frames) {
          if (events.length >= bounded) break
          let eventName = 'message'
          const dataLines = []
          for (const line of frame.split(/\r?\n/)) {
            if (line.startsWith('event:')) eventName = line.slice(6).trim()
            else if (line.startsWith('data:')) dataLines.push(line.slice(5).trimStart())
          }
          if (dataLines.length === 0) continue
          const payload = dataLines.join('\n')
          if (eventName === 'cursor') {
            try {
              const value = JSON.parse(payload)
              if (Number.isInteger(value.cursor)) cursorValue = value.cursor
              gap = Boolean(value.gap)
              denied = Boolean(value.cursor_after_denied)
            } catch { /* malformed frame is ignored, never trusted */ }
          } else if (eventName === 'gap') {
            try {
              const value = JSON.parse(payload)
              gap = true
              denied = Boolean(value.denied) || denied
            } catch { gap = true }
          } else if (eventName === 'core') {
            try {
              const value = JSON.parse(payload)
              if (value && typeof value === 'object') events.push(value)
            } catch { /* malformed event is skipped */ }
          }
        }
        return tail
      }

      let cursorSeen = false
      if (response.body && typeof response.body.getReader === 'function') {
        const reader = response.body.getReader()
        const decoder = new TextDecoder()
        let buffer = ''
        try {
          while (events.length < bounded && !cursorSeen) {
            const { done, value } = await reader.read()
            if (done) break
            buffer += decoder.decode(value, { stream: true })
            // Cursor frame is last; parse complete frames one by one so we can
            // stop immediately and cancel the stream instead of waiting for
            // the server keep-alive timeout.
            let boundary = buffer.search(/\r?\n\r?\n/)
            while (boundary !== -1 && events.length < bounded && !cursorSeen) {
              const frame = buffer.slice(0, boundary)
              buffer = buffer.slice(boundary).replace(/^\r?\n\r?\n/, '')
              const name = /^event:\s*(.+)$/m.exec(frame)?.[1]?.trim() ?? 'message'
              if (name === 'cursor') {
                cursorSeen = true
                consume(`${frame}\n\n`)
                break
              }
              consume(`${frame}\n\n`)
              boundary = buffer.search(/\r?\n\r?\n/)
            }
          }
        } finally {
          try { await reader.cancel() } catch { /* stream already closed */ }
        }
      } else {
        const text = await response.text()
        consume(text)
        cursorSeen = /(?:^|\n)event:\s*cursor\b/.test(text)
      }
      if (timedOut) return failure(0, 'TIMEOUT', 'Поток событий не завершился вовремя', 'timeout')
      return {
        ok: true,
        status: response.status,
        data: { events, cursor: cursorValue, gap, denied, bounded, cursorSeen, dropped: events.length >= bounded },
      }
    } catch (error) {
      if (timedOut) return failure(0, 'TIMEOUT', 'Поток событий не завершился вовремя', 'timeout')
      if (signal?.aborted || error?.name === 'AbortError') return failure(0, 'ABORTED', 'Запрос отменён', 'aborted')
      return failure(0, 'NETWORK', 'Соединение с локальным Core потеряно', 'network')
    } finally {
      cleanup()
    }
  }

  return {
    setToken,
    clearToken,
    hasToken,
    request,
    refreshEvents,
    health: (options = {}) => request('/v1/health', { ...options, method: 'GET' }),
    meta: (options = {}) => get('/v1/r7', options),
    environments: (options = {}) => get('/v1/environments', options),
    runtimes: (options = {}) => get('/v1/runtimes', options),
    capabilities: (options = {}) => get('/v1/capabilities', options),
    engines: (options = {}) => get('/v1/engines', options),
    projects: (options = {}) => get('/v1/projects', options),
    models: (options = {}) => get('/v1/models', options),
    tools: (options = {}) => get('/v1/tools', options),
    sessions: apiSessions,
    sessionHistory: (sessionRef, options = {}) => post('/v1/sessions/history', { session_ref: sessionRef }, options),
    attachSession: (sessionRef, options = {}) => post('/v1/sessions/attach', { session_ref: sessionRef }, options),
    pollAttachment: (attachmentId, { maxEvents = 20, ...options } = {}) => {
      if (!validId(attachmentId)) return Promise.resolve(failure(0, 'INVALID_REQUEST', 'невалидный attachment_id', 'invalid'))
      const bounded = Math.min(Math.max(Number(maxEvents) || 20, 1), 100)
      return post(`/v1/sessions/${attachmentId}/poll`, { max_events: bounded }, options)
    },
    detachAttachment: (attachmentId, options = {}) => {
      if (!validId(attachmentId)) return Promise.resolve(failure(0, 'INVALID_REQUEST', 'невалидный attachment_id', 'invalid'))
      return post(`/v1/sessions/${attachmentId}/detach`, undefined, options)
    },
    createTask: ({ sessionRef, text, requestId }, options = {}) =>
      post('/v1/tasks', { session_ref: sessionRef, text, request_id: requestId }, options),
    listTasks: apiTasks,
    getTask: (taskId, options = {}) => {
      if (!validId(taskId)) return Promise.resolve(failure(0, 'INVALID_REQUEST', 'невалидный task_id', 'invalid'))
      return get(`/v1/tasks/${taskId}`, options)
    },
    cancelTask: (taskId, options = {}) => {
      if (!validId(taskId)) return Promise.resolve(failure(0, 'INVALID_REQUEST', 'невалидный task_id', 'invalid'))
      return post(`/v1/tasks/${taskId}/cancel`, undefined, options)
    },
    approvals: (sessionId, options = {}) => apiApprovals('approvals', sessionId, options),
    questions: (sessionId, options = {}) => apiApprovals('questions', sessionId, options),
  }
}
