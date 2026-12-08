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

  constructor({
    environmentId = process.env.HARNESSPORT_OPENCODE_ENVIRONMENT ?? null,
    installationId = process.env.HARNESSPORT_OPENCODE_INSTALLATION ?? 'opencode',
    endpoint = process.env.HARNESSPORT_OPENCODE_ENDPOINT ?? null,
    auth = process.env.HARNESSPORT_OPENCODE_AUTH ?? null,
    dataRoot = process.env.HARNESSPORT_OPENCODE_DATA ?? resolve(homedir(), '.local/share/opencode'),
    cliPaths = null,
    timeoutMs = 5000,
    operationBudgetMs = 8000,
    maxBytes = 8 * 1024 * 1024,
    attachQueueLimit = 1000,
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
    this.#fetchImpl = fetchImpl
    this.#dataRoot = resolve(dataRoot)
  }

  #dataRoot
  #binding(scope) {
    if (!this.#environmentId) fail('NOT_INSTALLED', 'OpenCode environment binding не сконфигурирован (HARNESSPORT_OPENCODE_ENVIRONMENT)')
    if (scope?.environment_id !== this.#environmentId) fail('PERMISSION_REQUIRED', 'scope.environment_id не соответствует OpenCode binding')
    if (scope?.installation_id !== undefined && scope.installation_id !== this.#installationId) fail('PERMISSION_REQUIRED', 'scope.installation_id не соответствует OpenCode installation')
    return scope.environment_id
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
      { name: 'session.watch', supported: attachSupported, reason: attachSupported ? null : (reason ?? 'OpenCode live SSE не подтверждён'), limits: attachSupported ? { mode: 'sse', contract: API_CONTRACT } : null },
      { name: 'session.attach', supported: attachSupported, reason: attachSupported ? null : (reason ?? 'OpenCode live SSE не подтверждён'), limits: attachSupported ? { modes: ['observe'], contract: API_CONTRACT } : null },
      { name: 'session.send', supported: false, reason: 'read-only: native prompt не поддержан', limits: null },
    ]
  }

  async listSessions(params, scope) {
    const environmentId = this.#binding(scope)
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
          environmentId, installationId: this.#installationId, nativeSessionId: item.id,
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
    if (!this.#endpoint) {
      const available = this.#availability()
      if (available.cli || available.data) fail('UNSUPPORTED', 'OpenCode найден, но endpoint не сконфигурирован')
      fail('NOT_INSTALLED', 'OpenCode не установлен в проверенных путях, endpoint не задан')
    }
    const ref = params?.sessionRef
    if (!ref || ref.installation?.engine_id !== ENGINE_ID
      || ref.installation?.environment_id !== environmentId
      || ref.installation?.installation_id !== this.#installationId
      || typeof ref.native_session_id !== 'string' || ref.native_session_id.length === 0) {
      fail('PERMISSION_REQUIRED', 'OpenCode sessionRef вне trusted scope')
    }
    if (!SESSION_ID.test(ref.native_session_id)) fail('INCOMPATIBLE_VERSION', 'OpenCode native_session_id некорректен')
    if (scope.session_ref !== undefined) {
      const scoped = scope.session_ref
      if (scoped?.native_session_id !== ref.native_session_id
        || scoped?.installation?.environment_id !== environmentId
        || scoped?.installation?.installation_id !== this.#installationId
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
      session_ref: ref, project_id: info.projectID ?? null, parent_session_id: info.parentID ?? null,
      model: info.model ?? null, messages, mode: 'read-only-http', api_contract: API_CONTRACT,
    }
  }

  #attachmentRef(params, scope) {
    const ref = params?.sessionRef
    if (!ref || ref.installation?.engine_id !== ENGINE_ID
      || ref.installation?.environment_id !== this.#environmentId
      || ref.installation?.installation_id !== this.#installationId
      || typeof ref.native_session_id !== 'string' || !SESSION_ID.test(ref.native_session_id)) {
      fail('PERMISSION_REQUIRED', 'OpenCode attach sessionRef вне trusted scope')
    }
    if (scope.session_ref !== undefined) {
      const scoped = scope.session_ref
      if (scoped?.native_session_id !== ref.native_session_id
        || scoped?.installation?.environment_id !== this.#environmentId
        || scoped?.installation?.installation_id !== this.#installationId
        || scoped?.installation?.engine_id !== ENGINE_ID) fail('PERMISSION_REQUIRED', 'scope.session_ref не совпадает с attach sessionRef')
    }
    return ref
  }

  #normalizeEvent(raw, sessionId) {
    if (!raw || typeof raw !== 'object' || typeof raw.id !== 'string' || !raw.id.startsWith('evt_')
      || typeof raw.type !== 'string' || typeof raw.created !== 'number'
      || !raw.data || raw.data.sessionID !== sessionId) return null
    const base = { id: raw.id, type: raw.type, created: raw.created, session_id: sessionId, source: 'opencode-sse' }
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
    if (attachment.seen.has(event.id)) return
    attachment.seen.add(event.id)
    if (attachment.events.length >= this.#attachQueueLimit) {
      attachment.gap = true
      attachment.events.shift()
    }
    attachment.events.push(event)
    attachment.cursor = event.id
  }

  async #pump(attachment) {
    const types = ['session.text.delta', 'session.tool.called', 'permission.asked', 'session.execution.started', 'session.execution.succeeded', 'session.execution.failed', 'session.execution.interrupted']
    let attempts = 0
    while (!attachment.closed && attempts <= 3) {
      const controller = new AbortController()
      attachment.controller = controller
      const headers = { accept: 'text/event-stream' }
      if (this.#auth) headers.authorization = `Bearer ${this.#auth}`
      if (attachment.lastEventId) headers['last-event-id'] = attachment.lastEventId
      let response
      try {
        response = await this.#fetchImpl(new URL(`/api/event?types=${encodeURIComponent(types.join(','))}`, this.#endpoint), {
          method: 'GET', headers, redirect: 'error', signal: controller.signal,
        })
      } catch { attempts += 1; if (!attachment.closed) attachment.gap = true; continue }
      if (!response.ok || !response.body?.getReader) {
        attempts += 1; attachment.gap = true
        if (response.status === 401) { attachment.error = 'PERMISSION_REQUIRED'; attachment.closed = true }
        continue
      }
      attempts = 0
      const reader = response.body.getReader()
      let buffer = ''
      let decoder = new TextDecoder()
      try {
        for (;;) {
          const { done, value } = await reader.read()
          if (done) break
          buffer += decoder.decode(value, { stream: true })
          let idx
          while ((idx = buffer.indexOf('\n\n')) >= 0) {
            const frame = buffer.slice(0, idx); buffer = buffer.slice(idx + 2)
            let eventId = null; let dataLine = null
            for (const line of frame.split('\n')) {
              if (line.startsWith('id:')) eventId = line.slice(3).trim()
              if (line.startsWith('data:')) dataLine = (dataLine ?? '') + line.slice(5).trim()
            }
            if (!dataLine) continue
            let raw
            try { raw = JSON.parse(dataLine) } catch { attachment.gap = true; continue }
            const normalized = this.#normalizeEvent(raw, attachment.sessionId)
            if (!normalized) continue
            if (eventId) attachment.lastEventId = eventId
            this.#pushEvent(attachment, normalized)
          }
        }
        if (!attachment.closed) { attachment.gap = true; attempts += 1 }
      } catch {
        if (!attachment.closed) { attachment.gap = true; attempts += 1 }
      } finally {
        try { await reader.cancel() } catch {}
      }
    }
    if (!attachment.closed) { attachment.closed = true; attachment.gap = true }
  }

  async attachSession(params, scope) {
    const ref = this.#attachmentRef(params, scope)
    if (params?.mode !== undefined && params.mode !== 'observe') fail('UNSUPPORTED', 'OpenCode controller не поддержан: native fencing не доказан')
    if (!this.#endpoint) fail('NOT_INSTALLED', 'OpenCode endpoint не сконфигурирован')
    const attachment = {
      id: `att_${randomUUID()}`, sessionRef: ref, sessionId: ref.native_session_id,
      events: [], seen: new Set(), cursor: null, lastEventId: null, gap: false,
      closed: false, controller: null,
    }
    this.#attachments.set(attachment.id, attachment)
    void this.#pump(attachment)
    return { attachment_id: attachment.id, mode: 'observe', session_ref: ref, cursor: null, transport: 'sse', contract: API_CONTRACT }
  }

  async nextAttachEvents(params) {
    const id = params?.attachmentId
    const attachment = this.#attachments.get(id)
    if (!attachment) fail('SESSION_NOT_FOUND', 'OpenCode attachment не найден')
    const max = Number.isInteger(params?.maxEvents) && params.maxEvents > 0 ? Math.min(params.maxEvents, 100) : 100
    const events = attachment.events.splice(0, max)
    const result = { events, cursor: attachment.cursor, gap: attachment.gap, closed: attachment.closed }
    attachment.gap = false
    if (attachment.closed) this.#attachments.delete(id)
    return result
  }

  async detachAttachment(params) {
    const attachment = this.#attachments.get(params?.attachmentId)
    if (!attachment) fail('SESSION_NOT_FOUND', 'OpenCode attachment не найден')
    attachment.closed = true
    attachment.controller?.abort()
    this.#attachments.delete(attachment.id)
    return { ok: true }
  }

  async watchSession() { fail('UNSUPPORTED', 'OpenCode watch не подтверждён для этой версии API') }
  async sendMessage() { fail('UNSUPPORTED', 'OpenCode adapter read-only: native prompt не поддержан') }
  async resumeSession() { fail('UNSUPPORTED', 'OpenCode adapter read-only: native resume не поддержан') }
  async shutdown() { return { ok: true } }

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
    if (typeof item.text !== 'string') fail('ENGINE_ERROR', 'OpenCode user.text некорректен')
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
    return { id: item.id, role: 'assistant', blocks, timestamp: item.time?.created ?? null }
  }
  return null
}

export function createAdapter(options) { return new OpenCodeAdapter(options) }
