import { randomUUID } from 'node:crypto'
import { existsSync, statSync } from 'node:fs'
import { homedir } from 'node:os'
import { delimiter, join, resolve } from 'node:path'

const ENGINE_ID = 'opencode'
const SAFE = new Set(['INCOMPATIBLE_VERSION', 'NOT_INSTALLED', 'UNSUPPORTED', 'PERMISSION_REQUIRED', 'SESSION_NOT_FOUND', 'ENGINE_ERROR'])
const LOOPBACK = new Set(['127.0.0.1', '[::1]'])
const SESSION_ID = /^[A-Za-z0-9_-]{1,128}$/
const MAX_AGGREGATE_BYTES = 32 * 1024 * 1024
const API_CONTRACT = 'opencode-http-2026-12'

export class AdapterError extends Error {
  constructor(code, message) { super(message); this.name = 'AdapterError'; this.code = code; this.data = null }
}
function fail(code, message) { throw new AdapterError(code, message) }
function safeCode(code) { return SAFE.has(code) ? code : 'ENGINE_ERROR' }

export function sessionRef({ environmentId, installationId, nativeSessionId, projectId = null }) {
  return {
    installation: { environment_id: environmentId, engine_id: ENGINE_ID, installation_id: installationId },
    native_session_id: nativeSessionId,
    project_id: projectId,
  }
}

function isExecutableFile(path) {
  try {
    const stat = statSync(path)
    if (!stat.isFile()) return false
    return process.platform === 'win32'
      ? /\.(exe|cmd|bat)$/i.test(path)
      : (stat.mode & 0o111) !== 0
  } catch { return false }
}

function validateEndpoint(raw) {
  let url
  try { url = new URL(raw) } catch { fail('ENGINE_ERROR', 'OpenCode endpoint некорректен') }
  if (!['http:', 'https:'].includes(url.protocol)) fail('ENGINE_ERROR', 'OpenCode endpoint должен быть http(s)')
  if (!LOOPBACK.has(url.hostname)) fail('PERMISSION_REQUIRED', 'OpenCode endpoint должен быть loopback')
  if (url.username || url.password || url.search || url.hash) fail('ENGINE_ERROR', 'OpenCode endpoint не должен содержать credentials/query/fragment')
  return url
}

export class OpenCodeAdapter {
  #environmentId
  #installationId
  #endpoint
  #auth
  #cliPaths
  #timeoutMs
  #operationBudgetMs
  #maxBytes
  #fetchImpl
  #attachments = new Map()
  #attachQueueLimit
  #attachQueueBytes
  #attachLimit
  #attachSeenLimit
  #attachFrameBytes
  #attachConnectTimeoutMs
  #attachIdleTimeoutMs
  #attachMaxLifetimeMs
  #attachMaxAttempts

  constructor({
    environmentId = process.env.HARNESSPORT_OPENCODE_ENVIRONMENT ?? null,
    installationId = process.env.HARNESSPORT_OPENCODE_INSTALLATION ?? null,
    endpoint = process.env.HARNESSPORT_OPENCODE_ENDPOINT ?? null,
    auth = process.env.HARNESSPORT_OPENCODE_AUTH ?? null,
    dataRoot = process.env.HARNESSPORT_OPENCODE_DATA ?? resolve(homedir(), '.local/share/opencode'),
    cliPaths = null,
    timeoutMs = 5000,
    operationBudgetMs = 8000,
    maxBytes = 8 * 1024 * 1024,
    attachQueueLimit = 1000,
    attachQueueBytes = 1024 * 1024,
    attachLimit = 8,
    attachSeenLimit = 4096,
    attachFrameBytes = 128 * 1024,
    attachConnectTimeoutMs = 3000,
    attachIdleTimeoutMs = 30000,
    attachMaxLifetimeMs = 10 * 60 * 1000,
    attachMaxAttempts = 3,
    fetchImpl = globalThis.fetch,
  } = {}) {
    this.#environmentId = environmentId
    this.#installationId = installationId
    this.#endpoint = endpoint ? validateEndpoint(endpoint) : null
    this.#auth = typeof auth === 'string' && auth.length > 0 ? auth : null
    if (cliPaths !== null) this.#cliPaths = cliPaths
    else if (process.env.HARNESSPORT_OPENCODE_CLI_PATHS !== undefined) {
      this.#cliPaths = process.env.HARNESSPORT_OPENCODE_CLI_PATHS.split(delimiter).filter(Boolean)
    } else {
      this.#cliPaths = [
        ...(process.env.PATH ?? '').split(delimiter).filter(Boolean).flatMap(dir => process.platform === 'win32'
          ? [join(dir, 'opencode.exe'), join(dir, 'opencode.cmd')]
          : [join(dir, 'opencode')]),
        ...(process.platform === 'win32'
          ? [resolve(homedir(), 'AppData/Roaming/npm/opencode.cmd')]
          : [resolve(homedir(), '.opencode/bin/opencode')]),
      ]
    }
    this.#timeoutMs = timeoutMs
    this.#operationBudgetMs = operationBudgetMs
    this.#maxBytes = maxBytes
    this.#attachQueueLimit = attachQueueLimit
    this.#attachQueueBytes = attachQueueBytes
    this.#attachLimit = attachLimit
    this.#attachSeenLimit = attachSeenLimit
    this.#attachFrameBytes = attachFrameBytes
    this.#attachConnectTimeoutMs = attachConnectTimeoutMs
    this.#attachIdleTimeoutMs = attachIdleTimeoutMs
    this.#attachMaxLifetimeMs = attachMaxLifetimeMs
    this.#attachMaxAttempts = attachMaxAttempts
    this.#fetchImpl = fetchImpl
    this.#dataRoot = resolve(dataRoot)
  }

  #dataRoot
  #binding(scope) {
    const environmentId = scope?.environment_id
    if (typeof this.#environmentId === 'string' && this.#environmentId.length > 0) {
      if (environmentId !== this.#environmentId) fail('PERMISSION_REQUIRED', 'scope.environment_id не соответствует OpenCode binding')
    } else if (typeof environmentId !== 'string' || environmentId.length === 0) {
      fail('NOT_INSTALLED', 'OpenCode environment binding не сконфигурирован (HARNESSPORT_OPENCODE_ENVIRONMENT)')
    }
    this.#installation(scope)
    return environmentId
  }

  // Явная установка конструктора (standalone/env) фиксирована; иначе
  // установка приходит из доверенного operator binding через RequestScope.
  #installation(scope) {
    const requested = scope?.installation_id
    if (typeof this.#installationId === 'string' && this.#installationId.length > 0) {
      if (requested !== undefined && requested !== this.#installationId) {
        fail('PERMISSION_REQUIRED', 'scope.installation_id не соответствует OpenCode installation')
      }
      return this.#installationId
    }
    if (typeof requested === 'string' && requested.length > 0) return requested
    return 'opencode'
  }

  #availability() {
    const cli = this.#cliPaths.find(isExecutableFile) ?? null
    return { cli, data: existsSync(this.#dataRoot), endpoint: this.#endpoint?.toString() ?? null }
  }

  #operationBudget() { return { used: 0, deadline: Date.now() + this.#operationBudgetMs } }

  async #get(pathname, budget = this.#operationBudget()) {
    if (!this.#endpoint) fail('NOT_INSTALLED', 'OpenCode endpoint не сконфигурирован')
    const remaining = budget.deadline - Date.now()
    if (remaining <= 0) fail('ENGINE_ERROR', 'OpenCode deadline операции исчерпан')
    const controller = new AbortController()
    const timer = setTimeout(() => controller.abort(), Math.min(this.#timeoutMs, remaining))
    const headers = { accept: 'application/json' }
    if (this.#auth) headers.authorization = `Bearer ${this.#auth}`
    try {
      let response
      try {
        response = await this.#fetchImpl(new URL(pathname, this.#endpoint), {
          method: 'GET', headers, redirect: 'error', signal: controller.signal,
        })
      } catch (error) {
        fail(error?.name === 'AbortError' ? 'ENGINE_ERROR' : 'NOT_INSTALLED', 'OpenCode endpoint недоступен')
      }
      if (response.status === 401) { await response.body?.cancel?.().catch(() => {}); fail('PERMISSION_REQUIRED', 'OpenCode endpoint требует авторизацию') }
      if (response.status === 404) { await response.body?.cancel?.().catch(() => {}); fail('SESSION_NOT_FOUND', 'OpenCode объект не найден') }
      if (!response.ok) { await response.body?.cancel?.().catch(() => {}); fail('ENGINE_ERROR', `OpenCode HTTP ${response.status}`) }
      const length = Number(response.headers?.get?.('content-length') ?? 0)
      if (length > this.#maxBytes) { await response.body?.cancel?.().catch(() => {}); fail('UNSUPPORTED', 'OpenCode response превышает лимит') }
      if (!response.body?.getReader) fail('ENGINE_ERROR', 'OpenCode endpoint не вернул body')
      const reader = response.body.getReader()
      const chunks = []
      let total = 0
      try {
        for (;;) {
          const { done, value } = await reader.read()
          if (done) break
          total += value.byteLength
          budget.used += value.byteLength
          if (total > this.#maxBytes || budget.used > MAX_AGGREGATE_BYTES) {
            await reader.cancel().catch(() => {})
            fail('UNSUPPORTED', 'OpenCode response превышает лимит/бюджет')
          }
          chunks.push(Buffer.from(value))
        }
      } catch (error) {
        await reader.cancel().catch(() => {})
        if (error instanceof AdapterError) throw error
        fail(error?.name === 'AbortError' ? 'ENGINE_ERROR' : 'NOT_INSTALLED', 'OpenCode body недоступен/таймаут')
      }
      const text = Buffer.concat(chunks).toString('utf8')
      try { return JSON.parse(text) } catch { fail('ENGINE_ERROR', 'OpenCode response не JSON') }
    } finally { clearTimeout(timer) }
  }

  #validateProjects(projects) {
    if (!Array.isArray(projects)) fail('INCOMPATIBLE_VERSION', 'OpenCode /api/project: ожидается Project[]')
    const result = []
    for (const project of projects) {
      if (!project || typeof project !== 'object' || typeof project.id !== 'string' || project.id.length === 0) {
        fail('INCOMPATIBLE_VERSION', 'OpenCode Project.id некорректен')
      }
      if (project.canonical !== undefined && typeof project.canonical !== 'string') fail('INCOMPATIBLE_VERSION', 'OpenCode Project.canonical некорректен')
      result.push({ id: project.id, path: project.canonical ?? null, name: typeof project.name === 'string' ? project.name : null })
    }
    return result
  }

  #validatePage(body, what) {
    if (!body || typeof body !== 'object' || !Array.isArray(body.data) || !body.cursor || typeof body.cursor !== 'object') {
      fail('INCOMPATIBLE_VERSION', `OpenCode ${what}: ожидается {data[],cursor{}}`)
    }
    const next = body.cursor.next ?? null
    if (next !== null && typeof next !== 'string') fail('INCOMPATIBLE_VERSION', `OpenCode ${what}: cursor.next некорректен`)
    return { data: body.data, next }
  }

  async initialize() {
    return { id: 'harnessport-opencode', engine: ENGINE_ID, sdkApi: '1', readOnly: true }
  }

  async #probeSse(budget) {
    const remaining = budget.deadline - Date.now()
    if (remaining <= 0) fail('ENGINE_ERROR', 'OpenCode deadline операции исчерпан')
    const controller = new AbortController()
    const timer = setTimeout(() => controller.abort(), Math.min(1000, remaining))
    const headers = { accept: 'text/event-stream' }
    if (this.#auth) headers.authorization = `Bearer ${this.#auth}`
    try {
      const response = await this.#fetchImpl(new URL('/api/event?types=session.text.delta', this.#endpoint), {
        method: 'GET', headers, redirect: 'error', signal: controller.signal,
      })
      const type = response.headers?.get?.('content-type') ?? ''
      if (response.status !== 200 || !type.includes('text/event-stream')) {
        await response.body?.cancel?.().catch(() => {})
        fail('INCOMPATIBLE_VERSION', 'OpenCode /api/event не подтверждён')
      }
      await response.body?.cancel?.().catch(() => {})
      return true
    } catch (error) {
      if (error instanceof AdapterError) throw error
      fail('ENGINE_ERROR', 'OpenCode SSE probe не удался')
    } finally { clearTimeout(timer) }
  }

  async detect(scope) {
    try { this.#binding(scope) } catch (error) {
      if (error.code === 'PERMISSION_REQUIRED') throw error
      return []
    }
    const available = this.#availability()
    let supported = false
    let attachSupported = false
    let reason = !available.endpoint
      ? (available.cli ? 'OpenCode найден, но endpoint не сконфигурирован' : 'OpenCode не установлен в проверенных путях, endpoint не задан')
      : null
    if (available.endpoint) {
      const budget = this.#operationBudget()
      try {
        this.#validateProjects(await this.#get('/api/project', budget))
        const first = this.#validatePage(await this.#get('/api/session?limit=1', budget), '/api/session')
        for (const item of first.data) {
          if (!item || typeof item.id !== 'string' || !SESSION_ID.test(item.id)) fail('INCOMPATIBLE_VERSION', 'OpenCode session id некорректен в detect')
        }
        supported = true
        try { await this.#probeSse(budget); attachSupported = true } catch { attachSupported = false }
      } catch (error) {
        reason = error.message
        if (error.code === 'PERMISSION_REQUIRED') throw error
      }
    }
    return [
      { name: 'session.read', supported, reason: supported ? null : reason, limits: supported ? { transport: 'http-loopback', max_bytes: this.#maxBytes } : null },
      {
        name: 'history.read',
        supported,
        reason: supported ? null : reason,
        limits: supported ? { schema: 'harnessport.history.v1', transport: 'http-loopback', max_messages: 5000 } : null,
      },
      { name: 'session.watch', supported: false, reason: 'watchSession не поддержан; observe attach доступен через session.attach', limits: null },
      { name: 'session.attach', supported: attachSupported, reason: attachSupported ? null : (reason ?? 'OpenCode live SSE не подтверждён'), limits: attachSupported ? { modes: ['observe'], contract: API_CONTRACT } : null },
      { name: 'session.send', supported: false, reason: 'read-only: native prompt не поддержан', limits: null },
    ]
  }

  async listSessions(params, scope) {
    const environmentId = this.#binding(scope)
    const installationId = this.#installation(scope)
    if (!this.#endpoint) {
      const available = this.#availability()
      if (available.cli || available.data) fail('UNSUPPORTED', 'OpenCode найден, но endpoint не сконфигурирован')
      fail('NOT_INSTALLED', 'OpenCode не установлен в проверенных путях, endpoint не задан')
    }
    const budget = this.#operationBudget()
    const projects = this.#validateProjects(await this.#get('/api/project', budget))
    const sessions = []
    const seen = new Set()
    let cursor = null
    for (let page = 0; page < 10; page += 1) {
      const query = cursor ? `?cursor=${encodeURIComponent(cursor)}` : '?limit=100'
      const { data, next } = this.#validatePage(await this.#get(`/api/session${query}`, budget), '/api/session')
      for (const item of data) {
        if (!item || typeof item.id !== 'string' || !SESSION_ID.test(item.id)) fail('INCOMPATIBLE_VERSION', 'OpenCode session id некорректен')
        if (seen.has(item.id)) fail('UNSUPPORTED', 'OpenCode duplicate session id в pagination')
        seen.add(item.id)
        if (item.projectID !== undefined && item.projectID !== null && typeof item.projectID !== 'string') fail('INCOMPATIBLE_VERSION', 'OpenCode projectID некорректен')
        sessions.push(sessionRef({
          environmentId, installationId, nativeSessionId: item.id,
          projectId: typeof item.projectID === 'string' ? item.projectID : null,
        }))
      }
      if (next && next === cursor) fail('UNSUPPORTED', 'OpenCode pagination cursor повторяется')
      cursor = next
      if (!cursor) break
    }
    if (cursor) fail('UNSUPPORTED', 'OpenCode pagination не завершена в пределах лимита')
    return {
      sessions, mode: 'read-only-http', api_contract: API_CONTRACT,
      projects, source: 'opencode', endpoint: this.#endpoint.toString(),
    }
  }

  async getHistory(params, scope) {
    const environmentId = this.#binding(scope)
    const installationId = this.#installation(scope)
    if (!this.#endpoint) {
      const available = this.#availability()
      if (available.cli || available.data) fail('UNSUPPORTED', 'OpenCode найден, но endpoint не сконфигурирован')
      fail('NOT_INSTALLED', 'OpenCode не установлен в проверенных путях, endpoint не задан')
    }
    const ref = params?.sessionRef
    if (!ref || ref.installation?.engine_id !== ENGINE_ID
      || ref.installation?.environment_id !== environmentId
      || ref.installation?.installation_id !== installationId
      || typeof ref.native_session_id !== 'string' || ref.native_session_id.length === 0) {
      fail('PERMISSION_REQUIRED', 'OpenCode sessionRef вне trusted scope')
    }
    if (!SESSION_ID.test(ref.native_session_id)) fail('INCOMPATIBLE_VERSION', 'OpenCode native_session_id некорректен')
    if (scope.session_ref !== undefined) {
      const scoped = scope.session_ref
      if (scoped?.native_session_id !== ref.native_session_id
        || scoped?.installation?.environment_id !== environmentId
        || scoped?.installation?.installation_id !== installationId
        || scoped?.installation?.engine_id !== ENGINE_ID) fail('PERMISSION_REQUIRED', 'scope.session_ref не совпадает с sessionRef')
    }
    const budget = this.#operationBudget()
    const info = await this.#get(`/api/session/${encodeURIComponent(ref.native_session_id)}`, budget)
    if (!info || typeof info !== 'object' || info.id !== ref.native_session_id) {
      fail('INCOMPATIBLE_VERSION', 'OpenCode session metadata не совпадает с запрошенной')
    }
    const messages = []
    const seenMessages = new Set()
    let cursor = null
    for (let page = 0; page < 20; page += 1) {
      const query = cursor ? `?cursor=${encodeURIComponent(cursor)}` : '?limit=200&order=asc'
      const { data, next } = this.#validatePage(await this.#get(`/api/session/${encodeURIComponent(ref.native_session_id)}/message${query}`, budget), 'message')
      for (const item of data) {
        if (item?.sessionID !== undefined && item.sessionID !== ref.native_session_id) fail('PERMISSION_REQUIRED', 'OpenCode message относится к другой сессии')
        const normalized = normalizeMessage(item)
        if (normalized) {
          if (seenMessages.has(normalized.id)) fail('UNSUPPORTED', 'OpenCode duplicate message id')
          seenMessages.add(normalized.id)
          messages.push({ ...normalized, session_ref: ref })
        }
        if (messages.length > 5000) fail('UNSUPPORTED', 'OpenCode history превышает лимит сообщений')
      }
      if (next && next === cursor) fail('UNSUPPORTED', 'OpenCode pagination cursor повторяется')
      cursor = next
      if (!cursor) break
    }
    if (cursor) fail('UNSUPPORTED', 'OpenCode pagination не завершена в пределах лимита')
    return {
      schema: 'harnessport.history.v1',
      session_ref: ref, project_id: info.projectID ?? null, parent_session_id: info.parentID ?? null,
      model: info.model ?? null, messages, mode: 'read-only-http', api_contract: API_CONTRACT,
      source: 'opencode',
    }
  }

  #attachmentRef(params, scope) {
    const environmentId = this.#binding(scope)
    const installationId = this.#installation(scope)
    const ref = params?.sessionRef
    if (!ref || ref.installation?.engine_id !== ENGINE_ID
      || ref.installation?.environment_id !== environmentId
      || ref.installation?.installation_id !== installationId
      || typeof ref.native_session_id !== 'string' || !SESSION_ID.test(ref.native_session_id)) {
      fail('PERMISSION_REQUIRED', 'OpenCode attach sessionRef вне trusted scope')
    }
    if (!scope?.session_ref || !this.#sameRef(scope.session_ref, ref)) {
      fail('PERMISSION_REQUIRED', 'attach scope.session_ref обязателен и должен совпадать с sessionRef')
    }
    return ref
  }

  #sameRef(a, b) {
    return a?.native_session_id === b?.native_session_id
      && a?.installation?.environment_id === b?.installation?.environment_id
      && a?.installation?.installation_id === b?.installation?.installation_id
      && a?.installation?.engine_id === b?.installation?.engine_id
  }

  #normalizeEvent(raw, ref) {
    const sessionId = ref.native_session_id
    if (!raw || typeof raw !== 'object' || typeof raw.id !== 'string' || !raw.id.startsWith('evt_')
      || raw.id.length > 200 || typeof raw.type !== 'string' || raw.type.length > 100
      || typeof raw.created !== 'number'
      || !raw.data || raw.data.sessionID !== sessionId) return null
    const base = { id: raw.id, type: raw.type, created: raw.created, session_id: sessionId, session_ref: ref, source: 'opencode-sse' }
    if (raw.type === 'session.text.delta') {
      if (typeof raw.data.delta !== 'string' || !Number.isSafeInteger(raw.data.ordinal)) return null
      return { ...base, kind: 'text.delta', data: { delta: raw.data.delta, ordinal: raw.data.ordinal, message_id: raw.data.assistantMessageID ?? null } }
    }
    if (raw.type === 'session.tool.called') {
      return { ...base, kind: 'tool.called', data: { call_id: String(raw.data.id ?? ''), executed: raw.data.executed === true } }
    }
    if (raw.type === 'permission.asked') {
      return { ...base, kind: 'approval.asked', data: { permission_id: String(raw.data.id ?? ''), action: String(raw.data.action ?? ''), resources: Array.isArray(raw.data.resources) ? raw.data.resources.filter(x => typeof x === 'string') : [], message: typeof raw.data.message === 'string' ? raw.data.message : null } }
    }
    if (raw.type === 'session.execution.started' || raw.type === 'session.execution.succeeded' || raw.type === 'session.execution.failed' || raw.type === 'session.execution.interrupted') {
      return { ...base, kind: raw.type.replace('session.execution.', 'execution.'), data: {} }
    }
    return null
  }

  #pushEvent(attachment, event) {
    if (attachment.seen.has(event.id)) return false
    const size = Buffer.byteLength(JSON.stringify(event), 'utf8')
    if (size > this.#attachQueueBytes) {
      attachment.gap = true
      return false
    }
    while (attachment.events.length > 0
      && (attachment.events.length >= this.#attachQueueLimit
        || attachment.queuedBytes + size > this.#attachQueueBytes)) {
      const removed = attachment.events.shift()
      attachment.queuedBytes -= Buffer.byteLength(JSON.stringify(removed), 'utf8')
      attachment.gap = true
    }
    attachment.seen.add(event.id)
    attachment.seenOrder.push(event.id)
    while (attachment.seenOrder.length > this.#attachSeenLimit) {
      attachment.seen.delete(attachment.seenOrder.shift())
      attachment.gap = true
    }
    attachment.events.push(event)
    attachment.queuedBytes += size
    attachment.cursor = event.id
    return true
  }

  #boundAttachment(params, scope) {
    const attachment = this.#attachments.get(params?.attachmentId)
    if (!attachment) fail('SESSION_NOT_FOUND', 'OpenCode attachment не найден')
    const environmentId = this.#binding(scope)
    const installationId = this.#installation(scope)
    if (environmentId !== attachment.sessionRef.installation.environment_id
      || installationId !== attachment.sessionRef.installation.installation_id
      || !scope?.session_ref || !this.#sameRef(scope.session_ref, attachment.sessionRef)) {
      fail('PERMISSION_REQUIRED', 'attachment scope не совпадает с привязанным SessionRef')
    }
    return attachment
  }

  #sseFrame(frame) {
    let id = null
    const dataLines = []
    for (const line of frame.split(/\r?\n/)) {
      if (line.startsWith('id:')) id = line.slice(3).trim()
      else if (line.startsWith('data:')) dataLines.push(line.slice(5).replace(/^ /, ''))
    }
    if (!dataLines.length) return null
    if (id !== null && (id.length === 0 || id.length > 200 || !/^[A-Za-z0-9_.:-]+$/.test(id))) {
      return { malformed: true }
    }
    let raw
    try { raw = JSON.parse(dataLines.join('\n')) } catch { return { malformed: true } }
    return { id, raw }
  }

  async #pump(attachment) {
    const types = ['session.text.delta', 'session.tool.called', 'permission.asked', 'session.execution.started', 'session.execution.succeeded', 'session.execution.failed', 'session.execution.interrupted']
    try {
      while (!attachment.closed && Date.now() < attachment.deadline && attachment.attempts <= this.#attachMaxAttempts) {
        const controller = new AbortController()
        attachment.controller = controller
        const headers = { accept: 'text/event-stream' }
        if (this.#auth) headers.authorization = `Bearer ${this.#auth}`
        if (attachment.lastEventId) headers['last-event-id'] = attachment.lastEventId
        let response
        const connectTimer = setTimeout(() => controller.abort(), this.#attachConnectTimeoutMs)
        try {
          response = await this.#fetchImpl(new URL(`/api/event?types=${encodeURIComponent(types.join(','))}`, this.#endpoint), {
            method: 'GET', headers, redirect: 'error', signal: controller.signal,
          })
        } catch {
          attachment.attempts += 1
          if (!attachment.closed) attachment.gap = true
          if (attachment.attempts <= this.#attachMaxAttempts) await new Promise(resolve => setTimeout(resolve, Math.min(200, 20 * attachment.attempts)))
          continue
        } finally { clearTimeout(connectTimer) }
        if (response.status === 401) {
          await response.body?.cancel?.().catch(() => {})
          controller.abort()
          attachment.error = 'PERMISSION_REQUIRED'
          attachment.closed = true
          break
        }
        const contentType = response.headers?.get?.('content-type') ?? ''
        if (!response.ok || !response.body?.getReader || !contentType.includes('text/event-stream')) {
          attachment.attempts += 1
          attachment.gap = true
          await response.body?.cancel?.().catch(() => {})
          if (attachment.attempts <= this.#attachMaxAttempts) await new Promise(resolve => setTimeout(resolve, Math.min(200, 20 * attachment.attempts)))
          continue
        }
        attachment.connected = true
        const reader = response.body.getReader()
        const decoder = new TextDecoder()
        let buffer = ''
        let discarding = false
        let progressed = false
        let idleTimer = null
        // Idle — это отсутствие подтверждённых событий, а не возраст соединения:
        // активный поток не должен переподключаться каждые attachIdleTimeoutMs.
        const armIdleTimer = () => {
          clearTimeout(idleTimer)
          idleTimer = setTimeout(() => controller.abort(), this.#attachIdleTimeoutMs)
        }
        armIdleTimer()
        try {
          for (;;) {
            const { done, value } = await reader.read()
            if (done) break
            buffer += decoder.decode(value, { stream: true }).replace(/\r/g, '')
            for (;;) {
              const idx = buffer.indexOf('\n\n')
              if (idx < 0) break
              const frame = buffer.slice(0, idx)
              buffer = buffer.slice(idx + 2)
              if (discarding) { discarding = false; continue }
              if (Buffer.byteLength(frame, 'utf8') > this.#attachFrameBytes) {
                attachment.gap = true
                continue
              }
              const parsed = this.#sseFrame(frame)
              if (!parsed) continue
              if (parsed.malformed) { attachment.gap = true; continue }
              const normalized = this.#normalizeEvent(parsed.raw, attachment.sessionRef)
              if (!normalized) continue
              if (parsed.id) attachment.lastEventId = parsed.id
              if (this.#pushEvent(attachment, normalized)) {
                progressed = true
                attachment.attempts = 0
                armIdleTimer()
              }
            }
            if (buffer.length > this.#attachFrameBytes) {
              attachment.gap = true
              discarding = true
              buffer = buffer.endsWith('\n') ? '\n' : ''
            }
          }
          if (!attachment.closed) { attachment.gap = true; attachment.attempts += 1 }
        } catch {
          if (!attachment.closed) { attachment.gap = true; attachment.attempts += 1 }
        } finally {
          clearTimeout(idleTimer)
          try { await reader.cancel() } catch {}
        }
        if (!progressed) attachment.attempts += 1
        if (attachment.attempts <= this.#attachMaxAttempts && !attachment.closed) await new Promise(resolve => setTimeout(resolve, Math.min(500, 50 * attachment.attempts)))
      }
      if (!attachment.closed && Date.now() >= attachment.deadline) attachment.error = 'ATTACHMENT_EXPIRED'
      else if (!attachment.closed && attachment.attempts > this.#attachMaxAttempts) attachment.error = 'ATTACHMENT_LOST'
    } catch {
      attachment.error = 'ENGINE_ERROR'
    } finally {
      attachment.connected = false
      if (!attachment.closed) attachment.closed = true
      attachment.closedAt = Date.now()
    }
  }

  async attachSession(params, scope) {
    const ref = this.#attachmentRef(params, scope)
    if (params?.mode !== undefined && params.mode !== 'observe') fail('UNSUPPORTED', 'OpenCode controller не поддержан: native fencing не доказан')
    if (!this.#endpoint) fail('NOT_INSTALLED', 'OpenCode endpoint не сконфигурирован')
    if (this.#attachments.size >= this.#attachLimit) fail('UNSUPPORTED', 'OpenCode attachment limit исчерпан')
    if (params?.leaseMs !== undefined && (!Number.isFinite(Number(params.leaseMs)) || Number(params.leaseMs) <= 0)) {
      fail('UNSUPPORTED', 'attach leaseMs должен быть положительным')
    }
    const requestedLease = params?.leaseMs !== undefined
      ? Math.min(Number(params.leaseMs), this.#attachMaxLifetimeMs) : this.#attachMaxLifetimeMs
    const attachment = {
      id: `att_${randomUUID()}`, sessionRef: ref, sessionId: ref.native_session_id,
      events: [], seen: new Set(), seenOrder: [], queuedBytes: 0,
      cursor: null, deliveredCursor: null,
      lastEventId: null, gap: false, closed: false, error: null,
      connected: false, controller: null, attempts: 0,
      deadline: Date.now() + requestedLease,
    }
    attachment.expiryTimer = setTimeout(() => {
      attachment.error = 'ATTACHMENT_EXPIRED'
      attachment.closed = true
      attachment.events = []
      attachment.queuedBytes = 0
      attachment.controller?.abort()
    }, requestedLease)
    attachment.expiryTimer.unref?.()
    this.#attachments.set(attachment.id, attachment)
    const pump = this.#pump(attachment).catch(() => { attachment.error = 'ENGINE_ERROR'; attachment.closed = true })
    attachment.pump = pump
    return {
      attachment_id: attachment.id, mode: 'observe', session_ref: ref,
      cursor: null, transport: 'sse', contract: API_CONTRACT, status: 'connecting',
    }
  }

  async nextAttachEvents(params, scope) {
    const attachment = this.#boundAttachment(params, scope)
    const id = attachment.id
    const max = Number.isInteger(params?.maxEvents) && params.maxEvents > 0 ? Math.min(params.maxEvents, 100) : 100
    const events = []
    let bytes = 0
    while (attachment.events.length > 0 && events.length < max) {
      const next = attachment.events[0]
      const size = Buffer.byteLength(JSON.stringify(next), 'utf8')
      if (size > 512 * 1024) {
        attachment.events.shift()
        attachment.queuedBytes -= size
        attachment.gap = true
        continue
      }
      if (bytes + size > 512 * 1024) { attachment.gap = true; break }
      attachment.events.shift()
      attachment.queuedBytes -= size
      events.push(next)
      bytes += size
      attachment.deliveredCursor = next.id
    }
    const result = {
      events, cursor: attachment.deliveredCursor, transport_cursor: attachment.cursor,
      gap: attachment.gap, closed: attachment.closed && attachment.events.length === 0,
      status: attachment.connected ? 'connected' : 'disconnected', error: attachment.error,
    }
    attachment.gap = false
    if (result.closed) {
      await attachment.pump?.catch(() => {})
      this.#attachments.delete(id)
    }
    return result
  }

  async detachAttachment(params, scope) {
    const attachment = this.#boundAttachment(params, scope)
    attachment.closed = true
    clearTimeout(attachment.expiryTimer)
    attachment.controller?.abort()
    await attachment.pump?.catch(() => {})
    this.#attachments.delete(attachment.id)
    return { ok: true }
  }

  async watchSession() { fail('UNSUPPORTED', 'OpenCode watch не подтверждён для этой версии API') }
  async sendMessage() { fail('UNSUPPORTED', 'OpenCode adapter read-only: native prompt не поддержан') }
  async resumeSession() { fail('UNSUPPORTED', 'OpenCode adapter read-only: native resume не поддержан') }
  async shutdown() {
    for (const attachment of this.#attachments.values()) {
      attachment.closed = true
      clearTimeout(attachment.expiryTimer)
      attachment.controller?.abort()
      await attachment.pump?.catch(() => {})
    }
    this.#attachments.clear()
    return { ok: true }
  }

  async handleRequest(method, params, scope) {
    switch (method) {
      case 'initialize': return this.initialize()
      case 'detect': return this.detect(scope)
      case 'listSessions': return this.listSessions(params, scope)
      case 'getHistory': return this.getHistory(params, scope)
      case 'watchSession': return this.watchSession(params, scope)
      case 'attachSession': return this.attachSession(params, scope)
      case 'nextAttachEvents': return this.nextAttachEvents(params, scope)
      case 'detachAttachment': return this.detachAttachment(params, scope)
      case 'sendMessage': return this.sendMessage(params, scope)
      case 'resumeSession': return this.resumeSession(params, scope)
      case 'shutdown': return this.shutdown()
      default: fail('UNSUPPORTED', `метод ${method} не поддержан`)
    }
  }
}

function normalizeMessage(item) {
  if (!item || typeof item.id !== 'string' || typeof item.type !== 'string') fail('ENGINE_ERROR', 'OpenCode message некорректен')
  if (item.type === 'user') {
    if (typeof item.text !== 'string' || item.text.length === 0) fail('ENGINE_ERROR', 'OpenCode user.text некорректен')
    return { id: item.id, role: 'user', blocks: [{ type: 'text', text: item.text }], timestamp: item.time?.created ?? null }
  }
  if (item.type === 'assistant') {
    if (!Array.isArray(item.content)) fail('ENGINE_ERROR', 'OpenCode assistant.content некорректен')
    const blocks = []
    for (const part of item.content) {
      if (part?.type === 'text') {
        if (typeof part.text !== 'string') fail('ENGINE_ERROR', 'OpenCode assistant text некорректен')
        blocks.push({ type: 'text', text: part.text })
      } else if (part?.type === 'tool') {
        blocks.push({ type: 'tool', name: String(part.name ?? ''), id: String(part.id ?? ''), state: String(part.state?.status ?? part.state?.type ?? 'unknown') })
      }
    }
    if (blocks.length === 0) fail('ENGINE_ERROR', 'OpenCode assistant message без блоков')
    return { id: item.id, role: 'assistant', blocks, timestamp: item.time?.created ?? null }
  }
  return null
}

export function createAdapter(options) { return new OpenCodeAdapter(options) }
