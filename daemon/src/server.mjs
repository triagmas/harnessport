// Демон-шлюз HarnessPort: loopback, токен 0600, cookie, точный Origin,
// ленивый спавн dsh после auth, маппинг событий §6.2 и approvals.
import { createServer } from 'node:http'
import { spawn } from 'node:child_process'
import { createHash, randomBytes } from 'node:crypto'
import { mkdirSync, writeFileSync, chmodSync, readFileSync, existsSync, readdirSync } from 'node:fs'
import { join, dirname } from 'node:path'
import { homedir } from 'node:os'
import { fileURLToPath } from 'node:url'
import { DshProcess, assertDshVersion } from './dsh.mjs'
import { createUpstream, loadUpstreamKey } from './upstream.mjs'
import { loadWebToken, webLogin, openMux, webRpc } from './web.mjs'
import { randomUUID } from 'node:crypto'
import { env, PROFILE, stateDir } from './env.mjs'
import { createWatchSession } from './watcher.mjs'
import {
  bearerCredential,
  DEFAULT_WRITE_BODY_LIMIT,
  DEFAULT_WRITE_BODY_TIMEOUT_MS,
  isApprovedOrigin,
  isJsonContentType,
  readBoundedJson,
  sameToken,
} from './security.mjs'

const PORT = Number(env('PORT', 41800))
const HOST = '127.0.0.1'
const STATE = stateDir(homedir())
const VERSION = (() => {
  try { return readFileSync(join(dirname(fileURLToPath(import.meta.url)), '..', '..', 'VERSION'), 'utf8').trim() } catch { return 'unknown' }
})()
const WEB_BASE = process.env.DSH_WEB_BASE ?? 'http://127.0.0.1:3080'
let webCookie = null
async function webAuth() {
  if (!webCookie) webCookie = await webLogin(WEB_BASE, loadWebToken())
  return webCookie
}
const FRONTEND = join(dirname(fileURLToPath(import.meta.url)), '..', '..', 'frontend')
const ORIGINS = (env('ORIGINS', `http://127.0.0.1:${PORT},http://localhost:${PORT}`))
  .split(',').map(s => s.trim()).filter(Boolean)
const COOKIE = 'harnessport_token'
// Старое имя cookie принимаем, чтобы открытые вкладки не разлогинились.
const LEGACY_COOKIE = 'dsh_wsl_token'
const WS_GUID = '258EAFA5-E914-47DA-95CA-C5AB0DC85B11'
const positiveInt = (value, fallback) => {
  const parsed = Number(value)
  return Number.isFinite(parsed) && parsed > 0 ? Math.floor(parsed) : fallback
}
const WRITE_BODY_LIMIT = positiveInt(env('WRITE_BODY_LIMIT', DEFAULT_WRITE_BODY_LIMIT), DEFAULT_WRITE_BODY_LIMIT)
const WRITE_BODY_TIMEOUT_MS = positiveInt(env('WRITE_BODY_TIMEOUT_MS', DEFAULT_WRITE_BODY_TIMEOUT_MS), DEFAULT_WRITE_BODY_TIMEOUT_MS)
const MODELS = env('MODELS', 'deepseek/deepseek-v4.1-flash')
  .split(',').map(value => value.trim()).filter(Boolean)
const ASSETS = new Map([
  ['/', 'index.html'], ['/index.html', 'index.html'], ['/app.js', 'app.js'], ['/styles.css', 'styles.css'],
])
const TYPES = {
  'index.html': 'text/html; charset=utf-8',
  'app.js': 'text/javascript; charset=utf-8',
  'styles.css': 'text/css; charset=utf-8',
  'plugin.js': 'text/javascript; charset=utf-8',
  'manifest.json': 'application/json; charset=utf-8',
  'style.css': 'text/css; charset=utf-8',
}
const PLUGINS_DIR = join(FRONTEND, 'plugins')

/** Проверка cookie или токена в query для API и ассетов. */
function authorized(req, res, url) {
  if (same(url.searchParams.get('token'), token)) {
    res.setHeader('set-cookie', `${COOKIE}=${token}; HttpOnly; SameSite=Strict; Path=/`)
    return true
  }
  return same(cookieToken(req), token)
}

function sendText(res, status, text, headers = {}) {
  res.writeHead(status, { 'content-type': 'text/plain; charset=utf-8', ...headers }).end(`${text}\n`)
}

function sendJson(res, status, value) {
  res.writeHead(status, { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store' })
    .end(JSON.stringify(value))
}

/**
 * Auth для write-маршрутов. Cookie-режим требует точный разрешённый Origin;
 * query-token для мутаций не принимается. Явный не-cookie CLI-режим —
 * Authorization: Bearer с тем же loopback-секретом; при наличии Origin он
 * тоже обязан быть разрешённым.
 */
function authorizedWrite(req, res) {
  const hasAuthorization = req.headers.authorization !== undefined
  if (hasAuthorization) {
    const bearer = bearerCredential(req)
    if (bearer === null || !same(bearer, token)) {
      sendText(res, 401, 'unauthorized')
      return false
    }
    if (req.headers.origin !== undefined && !isApprovedOrigin(req, ORIGINS)) {
      sendText(res, 403, 'forbidden')
      return false
    }
  } else {
    if (!hasValidCookie(req)) {
      sendText(res, 401, 'unauthorized')
      return false
    }
    if (!isApprovedOrigin(req, ORIGINS)) {
      sendText(res, 403, 'forbidden')
      return false
    }
  }
  if (req.headers['sec-fetch-site'] === 'cross-site') {
    sendText(res, 403, 'forbidden')
    return false
  }
  return true
}

function frontendPlugins() {
  if (!existsSync(PLUGINS_DIR)) return []
  return readdirSync(PLUGINS_DIR, { withFileTypes: true })
    .filter(entry => entry.isDirectory())
    .map(entry => {
      const file = join(PLUGINS_DIR, entry.name, 'manifest.json')
      if (!existsSync(file)) return undefined
      try { return JSON.parse(readFileSync(file, 'utf8')) } catch { return undefined }
    })
    .filter(Boolean)
}

function backendCatalog() {
  const file = env('BACKEND_INDEX', join(STATE, 'backend-index.json'))
  if (!existsSync(file)) return { format: 1, plugins: [] }
  try { return JSON.parse(readFileSync(file, 'utf8')) } catch { return { format: 1, plugins: [] } }
}

const log = (...args) => console.log('[gw]', ...args)

/** Установка backend-плагина в профиль демона через CLI dsh. */
function installBackendPlugin(spec) {
  return new Promise(resolve => {
    const child = spawn(env('PLUGIN_BIN', 'dsh'), [
      'plugin', '--profile', PROFILE, 'add', spec,
    ], { env: process.env })
    let output = ''
    child.stdout.on('data', chunk => { output += chunk })
    child.stderr.on('data', chunk => { output += chunk })
    child.on('error', error => resolve({ ok: false, code: -1, output: error.message }))
    child.on('close', code => resolve({ ok: code === 0, code, output: output.slice(-4000) }))
  })
}

try {
  log(`[version] dsh ${assertDshVersion()} совпадает с вендоренным транспортом`)
  log('[gw] harnessport', VERSION)
} catch (error) {
  console.error(`[gw] FATAL: ${error.message}`)
  process.exit(1)
}

mkdirSync(STATE, { recursive: true, mode: 0o700 })
try { chmodSync(STATE, 0o700) } catch {}
const token = randomBytes(32).toString('hex')
const tokenPath = join(STATE, 'token')
writeFileSync(tokenPath, token, { mode: 0o600 })
chmodSync(tokenPath, 0o600)

// Секрет на запуск: демон передаёт его ребёнку и принимает только точное значение.
const gatewayKey = randomBytes(32).toString('hex')
const gatewayAuth = `Bearer ${gatewayKey}`

const same = sameToken

let currentModel = env('MODEL', MODELS[0])
let dsh
let starting
const clients = new Set()
let stopTimer
function scheduleStop() {
  clearTimeout(stopTimer)
  stopTimer = setTimeout(() => {
    if (clients.size > 0 || pendingApprovals.size > 0) return
    dsh.stop()
    starting = undefined
  }, 1000)
}
let activeSessionId

function attach(instance) {
  instance.onNotification(handleNotification)
  instance.onRequest(handleRequest)
  return instance
}

function createDsh(model) {
  return attach(new DshProcess({
    profile: PROFILE,
    gatewayKey,
    provider: env('PROVIDER'),
    model,
    log: (...args) => log(...args),
  }))
}

dsh = createDsh(currentModel)

/** Ошибка «сессии нет на диске» — единственный безопасный повод пропустить resume. */
function isMissingSession(message) {
  return /session\s+"[^"]*"\s+not found/i.test(String(message ?? ''))
}

/**
 * Перезапуск ребёнка под другую модель: initialize привязан к модели на процесс.
 * История сохраняется: после initialize сессия возобновляется через session/resume.
 */
function switchModel(model, sessionId) {
  dsh.stop()
  starting = undefined
  currentModel = model
  dsh = createDsh(model)
  starting = (async () => {
    dsh.start()
    await dsh.initialize()
    if (sessionId) {
      try {
        await dsh.request('session/resume', { sessionId })
        log('[model] сессия возобновлена', sessionId)
      } catch (error) {
        // Пропускаем только подтверждённое отсутствие сессии на диске:
        // остальные сбои означают потерю истории и должны быть видны.
        if (!isMissingSession(error.message)) throw error
        log('[model] resume пропущен (сессии ещё нет):', error.message)
      }
    }
    return dsh
  })()
  return starting
}

let upstreamKey = ''
try {
  upstreamKey = loadUpstreamKey(STATE)
} catch (error) {
  console.error(`[gw] FATAL: ${error.message}`)
  process.exit(1)
}
const upstream = createUpstream({
  base: env('UPSTREAM_BASE', ''),
  apiKey: upstreamKey,
})
log(`[upstream] base=${env('UPSTREAM_BASE', '—')} key=${upstreamKey ? 'local' : 'нет'}`)

function ensureDsh() {
  starting ??= (async () => {
    dsh.start()
    await dsh.initialize()
    return dsh
  })()
  return starting
}

/** Явный код для «модель не объявлена в профиле»: pi-ai кладёт это в текст ошибки. */
function modelErrorCode(message) {
  return /UNKNOWN_MODEL|no configured model/i.test(message) ? 'UNKNOWN_MODEL' : undefined
}

function reject(socket, code, text) {
  socket.write(`HTTP/1.1 ${code} ${text}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n`)
  socket.destroy()
}

function cookieTokens(req) {
  const tokens = []
  for (const part of (req.headers.cookie ?? '').split(';')) {
    const [name, ...rest] = part.trim().split('=')
    // Новое имя в приоритете: старое может остаться от прошлой установки.
    if (name === COOKIE) tokens.unshift(rest.join('='))
    else if (name === LEGACY_COOKIE) tokens.push(rest.join('='))
  }
  return tokens
}

function cookieToken(req) {
  return cookieTokens(req)[0] ?? ''
}

// Верный токен под любым из имён cookie: после переименования в браузере
// могут лежать обе, и старая не должна перебивать новую.
function hasValidCookie(req) {
  return cookieTokens(req).some(value => same(value, token))
}

function send(socket, message) {
  if (socket.destroyed) return
  const payload = Buffer.from(JSON.stringify(message))
  // 126/127 — расширенные длины: иначе большие кадры (request/header) рвут поток.
  let head
  if (payload.length < 126) {
    head = Buffer.from([0x81, payload.length])
  } else if (payload.length < 65536) {
    head = Buffer.alloc(4); head[0] = 0x81; head[1] = 126; head.writeUInt16BE(payload.length, 2)
  } else {
    head = Buffer.alloc(10); head[0] = 0x81; head[1] = 127; head.writeBigUInt64BE(BigInt(payload.length), 2)
  }
  try { socket.write(Buffer.concat([head, payload])) } catch { /* клиент уже отвалился */ }
}

function frames(onText, onClose) {
  let buffer = Buffer.alloc(0)
  return chunk => {
    buffer = Buffer.concat([buffer, chunk])
    while (buffer.length >= 2) {
      const opcode = buffer[0] & 0x0f
      const masked = (buffer[1] & 0x80) !== 0
      let length = buffer[1] & 0x7f
      let offset = 2
      if (length === 126) { if (buffer.length < 4) return; length = buffer.readUInt16BE(2); offset = 4 }
      else if (length === 127) { if (buffer.length < 10) return; length = Number(buffer.readBigUInt64BE(2)); offset = 10 }
      if (length > 1_048_576) { onClose(); return }
      const maskOffset = masked ? 4 : 0
      if (buffer.length < offset + maskOffset + length) return
      let payload = buffer.subarray(offset + maskOffset, offset + maskOffset + length)
      if (masked) {
        const mask = buffer.subarray(offset, offset + 4)
        payload = Buffer.from(payload.map((byte, i) => byte ^ mask[i % 4]))
      }
      buffer = buffer.subarray(offset + maskOffset + length)
      if (opcode === 0x8) { onClose(); return }
      if (opcode === 0x9) continue
      if (opcode === 0x1) onText(payload.toString('utf8'))
    }
  }
}

/** Один session.event → одно или несколько сообщений фронтенду (§6.2). */
function mapEvent(event) {
  switch (event.type) {
    case 'assistant/message': {
      const out = []
      for (const block of event.data.message.content ?? []) {
        if (block.type === 'text' && block.text) out.push({ type: 'text', text: block.text })
        else if (block.type === 'reasoning' && block.text) out.push({ type: 'thinking', text: block.text })
      }
      return out
    }
    case 'tool/call':
      return [{ type: 'tool_call', id: event.data.callId, name: event.data.name, arguments: event.data.arguments }]
    case 'tool/result': {
      const message = event.data.message
      const text = (message.content ?? [])
        .filter(block => block.type === 'text').map(block => block.text).join('\n')
      return [{
        type: 'tool_result', id: message.toolCallId, text,
        isError: message.isError === true, reason: event.data.error?.reason,
      }]
    }
    case 'turn/end':
      return [{ type: 'final', reason: event.data.reason?.kind ?? 'unknown' }]
    default:
      return []
  }
}

function handleNotification(method, params) {
  if (clients.size === 0) return
  if (method === 'session.event') {
    const mapped = mapEvent(params.event)
    for (const entry of clients) {
      if (params.sessionId !== entry.sessionId) continue
      for (const message of mapped) send(entry.socket, message)
    }
    if (mapped.length === 0 && env('DEBUG') === '1') {
      // Диагностика только структурная и без значений: event может нести
      // приватный текст/аргументы инструментов.
      const type = typeof params?.event?.type === 'string' && /^[a-zA-Z0-9._/-]{1,64}$/.test(params.event.type)
        ? params.event.type
        : 'unknown'
      const keys = params?.event && typeof params.event === 'object'
        ? Object.keys(params.event).filter(key => /^[a-zA-Z0-9._-]{1,64}$/.test(key)).slice(0, 16)
        : []
      log('[event]', { type, keys, redacted: true })
    }
    return
  }
  if (method === 'session.status') {
    for (const entry of clients) {
      if (params.sessionId !== entry.sessionId) continue
      send(entry.socket, { type: 'status', status: params.status })
    }
  }
}

let approvalSeq = 0
let pendingApprovals = new Map()
function askApproval(params) {
  if (clients.size === 0) return Promise.resolve({ outcome: 'cancelled' })
  const id = params.callId ?? `approval_${++approvalSeq}`
  return new Promise(resolve => {
    pendingApprovals.set(id, { resolve, params })
    for (const entry of clients) {
      if (entry.sessionId !== params.sessionId) continue
      send(entry.socket, {
        type: 'approval_request', id, sessionId: params.sessionId,
        toolName: params.toolName, reason: params.reason,
      })
    }
  })
}

function handleRequest(method, params) {
  if (method === 'approval/request') return askApproval(params)
  if (method === 'user-question/ask') return { cancelled: true }
  throw new Error(`unsupported server request ${method}`)
}

const server = createServer((req, res) => {
  const url = new URL(req.url, `http://${HOST}:${PORT}`)
  if (req.method === 'GET' && ASSETS.has(url.pathname)) {
    if (same(url.searchParams.get('token'), token)) {
      res.writeHead(302, {
        'set-cookie': `${COOKIE}=${token}; HttpOnly; SameSite=Strict; Path=/`,
        location: url.searchParams.get('auto') === '1' ? '/?auto=1' : '/',
      }).end()
      return
    }
    if (!hasValidCookie(req)) {
      res.writeHead(401, { 'content-type': 'text/plain' }).end('unauthorized\n')
      return
    }
    const name = ASSETS.get(url.pathname)
    const file = join(FRONTEND, name)
    if (!existsSync(file)) {
      res.writeHead(404, { 'content-type': 'text/plain' }).end('not found\n')
      return
    }
    res.writeHead(200, { 'content-type': TYPES[name] ?? 'text/plain', 'cache-control': 'no-store' })
    res.end(readFileSync(file))
    return
  }
  if (req.method === 'GET' && url.pathname === '/plugins/index.json') {
    if (!authorized(req, res, url)) { res.writeHead(401, { 'content-type': 'text/plain' }).end('unauthorized\n'); return }
    res.writeHead(200, { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store' })
    res.end(JSON.stringify({ format: 1, plugins: frontendPlugins() }))
    return
  }
  if (req.method === 'GET' && url.pathname.startsWith('/plugins/')) {
    if (!authorized(req, res, url)) { res.writeHead(401, { 'content-type': 'text/plain' }).end('unauthorized\n'); return }
    const [, , id, file] = url.pathname.split('/')
    if (!/^[a-z0-9_-]+$/i.test(id ?? '') || !/^[a-z0-9._-]+$/i.test(file ?? '')) {
      res.writeHead(404, { 'content-type': 'text/plain' }).end('not found\n')
      return
    }
    const target = join(PLUGINS_DIR, id, file)
    if (!target.startsWith(PLUGINS_DIR + '\\') && !target.startsWith(PLUGINS_DIR + '/')) {
      res.writeHead(404).end()
      return
    }
    if (!existsSync(target)) { res.writeHead(404, { 'content-type': 'text/plain' }).end('not found\n'); return }
    res.writeHead(200, { 'content-type': TYPES[file] ?? 'application/octet-stream', 'cache-control': 'no-store' })
    res.end(readFileSync(target))
    return
  }
  if (req.method === 'GET' && url.pathname === '/api/backend-catalog') {
    if (!authorized(req, res, url)) { res.writeHead(401, { 'content-type': 'text/plain' }).end('unauthorized\n'); return }
    res.writeHead(200, { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store' })
    res.end(JSON.stringify(backendCatalog()))
    return
  }
  if (req.method === 'GET' && url.pathname === '/api/sessions') {
    if (!authorized(req, res, url)) { res.writeHead(401, { 'content-type': 'text/plain' }).end('unauthorized\n'); return }
    webAuth()
      .then(cookie => webRpc(WEB_BASE, cookie, 'session/list', { args: { _request: {} } }))
      .then(value => {
        const items = (value?.items ?? []).map(item => ({
          sessionId: item.sessionId, title: item.title ?? '',
          running: item.running === true, updatedAt: item.updatedAt ?? null, cwd: item.cwd ?? '',
        }))
        log('[web] sessions', items.length)
        res.writeHead(200, { 'content-type': 'application/json; charset=utf-8', 'cache-control': 'no-store' })
        res.end(JSON.stringify({ items }))
      })
      .catch(error => {
        webCookie = null
        res.writeHead(502, { 'content-type': 'application/json' }).end(JSON.stringify({ error: error.message }))
      })
    return
  }
  if (req.method === 'POST' && url.pathname === '/api/backend-install') {
    if (!authorizedWrite(req, res)) return
    if (!isJsonContentType(req)) { sendText(res, 415, 'нужен application/json'); return }
    readBoundedJson(req, { limit: WRITE_BODY_LIMIT, timeoutMs: WRITE_BODY_TIMEOUT_MS }).then(async parsed => {
      if (!parsed.ok) { sendJson(res, parsed.status, { error: parsed.error }); return }
      const input = parsed.value
      const name = input?.name
      if (typeof name !== 'string' || !/^[@a-z0-9._/-]+$/i.test(name)) {
        sendJson(res, 400, { error: 'name обязателен' })
        return
      }
      const plugin = (backendCatalog().plugins ?? []).find(item => item.name === name)
      if (!plugin) {
        sendJson(res, 404, { error: 'плагина нет в индексе' })
        return
      }
      const source = plugin.versions?.[0]?.source
      const spec = source && source !== 'local' ? source : name
      log('[plugin] install', spec)
      let result
      try {
        result = await installBackendPlugin(spec)
      } catch (error) {
        result = { ok: false, code: -1, output: error.message }
      }
      log('[plugin] install', result.ok ? 'ok' : `failed code=${result.code}`)
      sendJson(res, result.ok ? 200 : 502, result)
    }).catch(error => {
      if (!res.headersSent) sendJson(res, 500, { error: error.message })
    })
    return
  }
  if (req.method === 'POST' && url.pathname === '/api/prompt') {
    if (!authorizedWrite(req, res)) return
    if (!isJsonContentType(req)) { sendText(res, 415, 'нужен application/json'); return }
    readBoundedJson(req, { limit: WRITE_BODY_LIMIT, timeoutMs: WRITE_BODY_TIMEOUT_MS }).then(parsed => {
      if (!parsed.ok) { sendJson(res, parsed.status, { error: parsed.error }); return }
      const input = parsed.value
      if (typeof input?.sessionId !== 'string' || !input.sessionId
        || typeof input.text !== 'string' || !input.text.trim()) {
        sendJson(res, 400, { error: 'sessionId и text обязательны' })
        return
      }
      return webAuth()
        .then(cookie => webRpc(WEB_BASE, cookie, 'session/prompt', {
          args: { request: {
            requestId: randomUUID(), sessionId: input.sessionId, mode: 'queue',
            content: [{ type: 'text', text: input.text }],
            clientTimeZone: Intl.DateTimeFormat().resolvedOptions().timeZone,
          } },
        }))
        .then(value => {
          sendJson(res, 200, { accepted: value?.accepted === true })
        })
        .catch(error => {
          webCookie = null
          sendJson(res, 502, { error: error.message })
        })
    }).catch(error => {
      if (!res.headersSent) sendJson(res, 500, { error: error.message })
    })
    return
  }
  if (req.method === 'POST' && url.pathname === '/v1/chat/completions') {
    if (!same(req.headers.authorization, gatewayAuth)) {
      res.writeHead(401, { 'content-type': 'text/plain' }).end('unauthorized\n')
      return
    }
    upstream(req, res)
    return
  }
  res.writeHead(404, { 'content-type': 'text/plain' }).end('not found\n')
})

server.on('upgrade', (req, socket) => {
  const origin = req.headers.origin
  if (!origin || !ORIGINS.includes(origin)) return reject(socket, 403, 'Forbidden')
  if (req.headers['sec-fetch-site'] === 'cross-site') return reject(socket, 403, 'Forbidden')
  if (!same(cookieToken(req), token)) return reject(socket, 401, 'Unauthorized')
  if (req.headers.upgrade?.toLowerCase() !== 'websocket' || !req.headers['sec-websocket-key']) {
    return reject(socket, 400, 'Bad Request')
  }

  const accept = createHash('sha1')
    .update(req.headers['sec-websocket-key'] + WS_GUID).digest('base64')
  socket.write([
    'HTTP/1.1 101 Switching Protocols', 'Upgrade: websocket',
    'Connection: Upgrade', `Sec-WebSocket-Accept: ${accept}`, '', '',
  ].join('\r\n'))
  log(`[auth] origin=${origin} cookie=ok`)

  const self = { socket, sessionId: activeSessionId ??= newSessionId() }
  clearTimeout(stopTimer)
  clients.add(self)
  send(socket, { type: 'session', sessionId: self.sessionId })
  // Ожидающие решения повторяем новому клиенту: они общие для всех окон.
  for (const [id, item] of pendingApprovals) {
    if (item.params.sessionId !== self.sessionId) continue
    send(socket, {
      type: 'approval_request', id, sessionId: item.params.sessionId,
      toolName: item.params.toolName, reason: item.params.reason,
    })
  }

  let closed = false
  const watch = createWatchSession({
    webAuth,
    openMux,
    webBase: WEB_BASE,
    send: message => send(socket, message),
  })
  const close = () => {
    if (closed) return
    closed = true
    watch.close()
    clients.delete(self)
    // Пауза: переподключение может прийти раньше, чем закроется старый сокет.
    // Пока ждём подтверждение, dsh не останавливаем — иначе ход умирает.
    if (clients.size === 0 && pendingApprovals.size === 0) scheduleStop()
    socket.destroy()
  }
  socket.on('error', close)
  socket.on('close', close)

  ensureDsh().then(() => {
    sendReady(socket)
  }).catch(error => {
    log('startup failed:', error.message)
    const code = modelErrorCode(error.message) ?? 'INITIALIZE_FAILED'
    send(socket, { type: 'error', code, message: error.message })
    close()
  })

  socket.on('data', frames(
    text => {
      let msg
      try { msg = JSON.parse(text) } catch { return }
      if (msg.type === 'prompt' && typeof msg.text === 'string') {
        // После смены модели ребёнок ещё инициализируется — ждём его.
        ensureDsh().then(() => dsh.prompt(self.sessionId, msg.text)).then(
          () => log('[prompt] accepted'),
          error => {
            log('[prompt] rejected:', error.message)
            const code = modelErrorCode(error.message) ?? 'PROMPT_FAILED'
            send(socket, { type: 'error', code, message: error.message })
          },
        )
      } else if (msg.type === 'answer') {
        const pending = pendingApprovals.get(msg.approvalId)
        if (!pending || pending.params.sessionId !== self.sessionId) {
          send(socket, { type: 'error', code: 'UNKNOWN_APPROVAL', message: msg.approvalId })
          return
        }
        pendingApprovals.delete(msg.approvalId)
        for (const entry of clients) {
          if (entry.sessionId !== pending.params.sessionId) continue
          send(entry.socket, { type: 'approval_resolved', approvalId: msg.approvalId })
        }
        if (clients.size === 0 && pendingApprovals.size === 0) scheduleStop()
        const outcome = ['allowed-once', 'rejected', 'cancelled'].includes(msg.outcome) ? msg.outcome : 'cancelled'
        pending.resolve({ outcome })
      } else if (msg.type === 'model' && typeof msg.model === 'string') {
        if (!MODELS.includes(msg.model)) {
          send(socket, { type: 'error', code: 'INVALID_MODEL', message: msg.model })
          return
        }
        if (msg.model === currentModel) { sendReady(socket); return }
        log('[model] switch ->', msg.model)
        for (const [id, pending] of pendingApprovals) {
          if (pending.params.sessionId !== self.sessionId) continue
          pending.resolve({ outcome: 'cancelled' })
          pendingApprovals.delete(id)
        }
        switchModel(msg.model, self.sessionId).then(
          () => sendReady(socket),
          error => {
            const code = modelErrorCode(error.message) ?? 'INITIALIZE_FAILED'
            send(socket, { type: 'error', code, message: error.message })
          },
        )
      } else if (msg.type === 'web_watch' && typeof msg.sessionId === 'string') {
        watch.start(msg.sessionId)
      } else if (msg.type === 'web_prompt' && typeof msg.sessionId === 'string' && typeof msg.text === 'string') {
        ;(async () => {
          try {
            const cookie = await webAuth()
            await webRpc(WEB_BASE, cookie, 'session/prompt', {
              args: { request: {
                requestId: randomUUID(), sessionId: msg.sessionId, mode: 'queue',
                content: [{ type: 'text', text: msg.text }],
                clientTimeZone: Intl.DateTimeFormat().resolvedOptions().timeZone,
              } },
            })
            send(socket, { type: 'web_accepted' })
          } catch (error) { send(socket, { type: 'error', code: 'WEB_PROMPT', message: error.message }) }
        })()
      } else if (msg.type === 'cancel') {
        dsh.stop()
        starting = undefined
        for (const [id, pending] of pendingApprovals) {
          if (pending.params.sessionId !== self.sessionId) continue
          pending.resolve({ outcome: 'cancelled' })
          pendingApprovals.delete(id)
        }
        send(socket, { type: 'status', status: 'idle' })
      }
    },
    close,
  ))
})

function sendReady(socket) {
  send(socket, { type: 'ready', pid: dsh.pid, model: currentModel, models: MODELS })
  const limits = {
    fiveHour: env('LIMIT_5H', null),
    week: env('LIMIT_WEEK', null),
    month: env('LIMIT_MONTH', null),
    account: env('ACCOUNT', null),
  }
  const available = Boolean(limits.fiveHour || limits.week || limits.month)
  send(socket, {
    type: 'limits', ...limits, available,
    note: available ? undefined : env('LIMITS_NOTE', 'DSH не отдаёт окна лимитов; см. platform.deepseek.com/usage'),
  })
}

function newSessionId() {
  return randomBytes(16).toString('hex')
}

server.listen(PORT, HOST, () => {
  // Токен в лог не пишем: он лежит в STATE/token (0600) и уходит в ui-url.
  log(`listening http://${HOST}:${PORT}/ (токен в ${tokenPath})`)
  log(`state=${STATE} origins=${ORIGINS.join(' ')}`)
})

const stop = () => { dsh.stop(); server.close(); process.exit(0) }
process.on('SIGTERM', stop)
process.on('SIGINT', stop)
