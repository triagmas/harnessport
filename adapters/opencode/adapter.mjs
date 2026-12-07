import { existsSync, statSync } from 'node:fs'
import { homedir } from 'node:os'
import { delimiter, join, resolve } from 'node:path'

const ENGINE_ID = 'opencode'
const SAFE = new Set(['INCOMPATIBLE_VERSION', 'NOT_INSTALLED', 'UNSUPPORTED', 'PERMISSION_REQUIRED', 'SESSION_NOT_FOUND', 'ENGINE_ERROR'])
const LOOPBACK = new Set(['127.0.0.1', '::1', 'localhost'])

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
    return process.platform === 'win32' ? true : (stat.mode & 0o111) !== 0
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
  #maxBytes
  #fetchImpl

  constructor({
    environmentId = process.env.HARNESSPORT_OPENCODE_ENVIRONMENT ?? null,
    installationId = process.env.HARNESSPORT_OPENCODE_INSTALLATION ?? 'opencode',
    endpoint = process.env.HARNESSPORT_OPENCODE_ENDPOINT ?? null,
    auth = process.env.HARNESSPORT_OPENCODE_AUTH ?? null,
    dataRoot = process.env.HARNESSPORT_OPENCODE_DATA ?? resolve(homedir(), '.local/share/opencode'),
    cliPaths = null,
    timeoutMs = 5000,
    maxBytes = 8 * 1024 * 1024,
    fetchImpl = globalThis.fetch,
  } = {}) {
    this.#environmentId = environmentId
    this.#installationId = installationId
    this.#endpoint = endpoint ? validateEndpoint(endpoint) : null
    this.#auth = typeof auth === 'string' && auth.length > 0 ? auth : null
    this.#cliPaths = cliPaths ?? (process.env.HARNESSPORT_OPENCODE_CLI_PATHS
      ? process.env.HARNESSPORT_OPENCODE_CLI_PATHS.split(delimiter).filter(Boolean)
      : [
          ...(process.env.PATH ?? '').split(delimiter).filter(Boolean).map(dir => join(dir, process.platform === 'win32' ? 'opencode.exe' : 'opencode')),
          ...(process.platform === 'win32' ? [resolve(homedir(), 'AppData/Roaming/npm/opencode.cmd')] : [resolve(homedir(), '.opencode/bin/opencode')]),
        ])
    this.#timeoutMs = timeoutMs
    this.#maxBytes = maxBytes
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

  async #get(pathname) {
    if (!this.#endpoint) fail('NOT_INSTALLED', 'OpenCode endpoint не сконфигурирован')
    const controller = new AbortController()
    const timer = setTimeout(() => controller.abort(), this.#timeoutMs)
    const headers = { accept: 'application/json' }
    if (this.#auth) headers.authorization = `Bearer ${this.#auth}`
    let response
    try {
      response = await this.#fetchImpl(new URL(pathname, this.#endpoint), {
        method: 'GET', headers, redirect: 'error', signal: controller.signal,
      })
    } catch (error) {
      fail(error?.name === 'AbortError' ? 'ENGINE_ERROR' : 'NOT_INSTALLED', 'OpenCode endpoint недоступен')
    } finally { clearTimeout(timer) }
    if (response.status === 401) fail('PERMISSION_REQUIRED', 'OpenCode endpoint требует авторизацию')
    if (response.status === 404) fail('SESSION_NOT_FOUND', 'OpenCode объект не найден')
    if (!response.ok) fail('ENGINE_ERROR', `OpenCode HTTP ${response.status}`)
    const length = Number(response.headers?.get?.('content-length') ?? 0)
    if (length > this.#maxBytes) fail('UNSUPPORTED', 'OpenCode response превышает лимит')
    const text = await response.text()
    if (Buffer.byteLength(text, 'utf8') > this.#maxBytes) fail('UNSUPPORTED', 'OpenCode response превышает лимит')
    try { return JSON.parse(text) } catch { fail('ENGINE_ERROR', 'OpenCode response не JSON') }
  }

  async initialize() {
    return { id: 'harnessport-opencode', engine: ENGINE_ID, sdkApi: '1', readOnly: true }
  }

  async detect(scope) {
    try { this.#binding(scope) } catch (error) {
      if (error.code === 'PERMISSION_REQUIRED') throw error
      return []
    }
    const available = this.#availability()
    let supported = false
    let reason = !available.endpoint
      ? (available.cli ? 'OpenCode найден, но endpoint не сконфигурирован' : 'OpenCode не установлен в проверенных путях, endpoint не задан')
      : null
    if (available.endpoint) {
      try { await this.#get('/api/project'); supported = true } catch (error) {
        reason = error.message
        if (error.code === 'PERMISSION_REQUIRED') throw error
      }
    }
    return [
      { name: 'session.read', supported, reason: supported ? null : reason, limits: supported ? { transport: 'http-loopback', max_bytes: this.#maxBytes } : null },
      { name: 'session.watch', supported: false, reason: 'OpenCode watch contract не подтверждён', limits: null },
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
    const projects = await this.#get('/api/project')
    if (!Array.isArray(projects)) fail('ENGINE_ERROR', 'OpenCode /api/project вернул не массив')
    const sessions = []
    let cursor = null
    for (let page = 0; page < 10; page += 1) {
      const query = cursor ? `?cursor=${encodeURIComponent(cursor)}` : '?limit=100'
      const body = await this.#get(`/api/session${query}`)
      if (!body || !Array.isArray(body.data)) fail('ENGINE_ERROR', 'OpenCode /api/session формат не подтверждён')
      for (const item of body.data) {
        if (!item || typeof item.id !== 'string' || item.id.length === 0) fail('ENGINE_ERROR', 'OpenCode session id некорректен')
        if (sessions.some(session => session.native_session_id === item.id)) fail('ENGINE_ERROR', 'OpenCode duplicate session id')
        sessions.push(sessionRef({
          environmentId, installationId: this.#installationId, nativeSessionId: item.id,
          projectId: typeof item.projectID === 'string' ? item.projectID : (typeof item.directory === 'string' ? item.directory : null),
        }))
      }
      cursor = body.cursor?.next ?? null
      if (!cursor) break
    }
    return {
      sessions, mode: 'read-only-http',
      projects: projects.map(project => ({ id: project?.id ?? null, path: project?.canonical ?? null, name: project?.name ?? null })),
      source: 'opencode', endpoint: this.#endpoint.toString(),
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
    const info = await this.#get(`/api/session/${encodeURIComponent(ref.native_session_id)}`)
    const messages = []
    let cursor = null
    for (let page = 0; page < 20; page += 1) {
      const query = cursor ? `?cursor=${encodeURIComponent(cursor)}` : '?limit=200&order=asc'
      const body = await this.#get(`/api/session/${encodeURIComponent(ref.native_session_id)}/message${query}`)
      if (!body || !Array.isArray(body.data)) fail('ENGINE_ERROR', 'OpenCode message формат не подтверждён')
      for (const item of body.data) {
        const normalized = normalizeMessage(item)
        if (normalized) messages.push({ ...normalized, session_ref: ref })
        if (messages.length > 5000) fail('UNSUPPORTED', 'OpenCode history превышает лимит сообщений')
      }
      cursor = body.cursor?.next ?? null
      if (!cursor) break
    }
    return {
      session_ref: ref, project_id: info?.projectID ?? null, parent_session_id: info?.parentID ?? null,
      model: info?.model ?? null, messages, mode: 'read-only-http',
    }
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
