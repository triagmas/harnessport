import { homedir } from 'node:os'
import { resolve } from 'node:path'
import { CodexSource, CodexError } from './sdk.mjs'

const ENGINE_ID = 'codex'
const SAFE_CODES = new Set(['INCOMPATIBLE_VERSION', 'NOT_INSTALLED', 'UNSUPPORTED', 'PERMISSION_REQUIRED', 'SESSION_NOT_FOUND', 'CURSOR_GAP', 'ENGINE_ERROR'])

export class AdapterError extends Error {
  constructor(code, message) { super(message); this.name = 'AdapterError'; this.code = code; this.data = null }
}
function fail(code, message) { throw new AdapterError(code, message) }
function safeCode(code) { return SAFE_CODES.has(code) ? code : 'ENGINE_ERROR' }

function requireScope(scope) {
  if (typeof scope?.environment_id !== 'string' || scope.environment_id.length === 0) fail('PERMISSION_REQUIRED', 'scope.environment_id обязателен')
  return scope.environment_id
}

export function sessionRef({ environmentId, installationId, nativeSessionId, projectId = null }) {
  return {
    installation: { environment_id: environmentId, engine_id: ENGINE_ID, installation_id: installationId },
    native_session_id: nativeSessionId,
    project_id: projectId,
  }
}

function normalizeSession(file, environmentId, installationId) {
  return sessionRef({ environmentId, installationId, nativeSessionId: file.id, projectId: file.cwd || null })
}

export class CodexAdapter {
  #root
  #environmentId
  #installationId
  #source
  #sdkState
  #limits = {}

  constructor({ sessionsRoot = process.env.HARNESSPORT_CODEX_SESSIONS ?? resolve(homedir(), '.codex/sessions'), environmentId = process.env.HARNESSPORT_CODEX_ENVIRONMENT ?? null, installationId = process.env.HARNESSPORT_CODEX_INSTALLATION ?? null, source = null, limits = {} } = {}) {
    this.#root = resolve(sessionsRoot)
    this.#environmentId = environmentId
    this.#installationId = installationId
    this.#sdkState = source
    this.#limits = limits
  }

  #requireBinding(scope) {
    const environmentId = scope?.environment_id
    if (typeof this.#environmentId === 'string' && this.#environmentId.length > 0) {
      if (environmentId !== this.#environmentId) fail('PERMISSION_REQUIRED', 'scope.environment_id не соответствует Codex binding')
    } else if (typeof environmentId !== 'string' || environmentId.length === 0) {
      fail('NOT_INSTALLED', 'Codex environment binding не сконфигурирован (HARNESSPORT_CODEX_ENVIRONMENT)')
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
        fail('PERMISSION_REQUIRED', 'scope.installation_id не соответствует Codex installation')
      }
      return this.#installationId
    }
    if (typeof requested === 'string' && requested.length > 0) return requested
    return 'codex'
  }

  #ensureSource() {
    if (!this.#source) {
      this.#source = this.#sdkState ?? new CodexSource({ sessionsRoot: this.#root, limits: this.#limits })
    }
    return this.#source
  }

  #requireRef(params, scope, environmentId, installationId) {
    const ref = params?.sessionRef
    if (!ref || typeof ref !== 'object') fail('ENGINE_ERROR', 'sessionRef обязателен')
    if (ref.installation?.engine_id !== ENGINE_ID) fail('ENGINE_ERROR', 'sessionRef.engine_id должен быть codex')
    if (ref.installation?.environment_id !== environmentId) fail('PERMISSION_REQUIRED', 'sessionRef вне trusted environment')
    if (ref.installation?.installation_id !== installationId) fail('PERMISSION_REQUIRED', 'sessionRef вне installation scope')
    if (typeof ref.native_session_id !== 'string' || ref.native_session_id.length === 0) fail('ENGINE_ERROR', 'sessionRef.native_session_id обязателен')
    if (scope.session_ref !== undefined) {
      const scoped = scope.session_ref
      if (scoped?.native_session_id !== ref.native_session_id
        || scoped?.installation?.environment_id !== environmentId
        || scoped?.installation?.installation_id !== installationId
        || scoped?.installation?.engine_id !== ENGINE_ID) fail('PERMISSION_REQUIRED', 'scope.session_ref не совпадает с sessionRef')
    }
    return ref
  }

  async initialize() {
    return { id: 'harnessport-codex', engine: ENGINE_ID, sdkApi: '1', readOnly: true }
  }

  async detect(scope) {
    try { this.#requireBinding(scope) } catch (error) {
      if (error.code === 'PERMISSION_REQUIRED') throw error
      return []
    }
    const read = { name: 'session.read', supported: false, reason: 'Codex sessions недоступны', limits: null }
    const history = { name: 'history.read', supported: false, reason: 'Codex sessions недоступны', limits: null }
    const watch = { name: 'session.watch', supported: false, reason: 'Codex sessions недоступны', limits: null }
    try {
      const source = this.#ensureSource()
      const files = await source.list()
      const scan = source.scanInfo()
      read.supported = true; read.reason = null
      read.limits = { truncated: scan.truncated, reason: scan.reason }
      history.supported = true; history.reason = null
      history.limits = { schema: 'harnessport.history.v1', branches: false, mode: 'file-snapshot', truncated: scan.truncated, reason: scan.reason }
      watch.supported = true; watch.reason = null
      watch.limits = { mode: 'file-snapshot', max_events: 1000, sessions: files.length, truncated: scan.truncated, reason: scan.reason }
    } catch (error) { read.reason = error.message; history.reason = error.message; watch.reason = error.message }
    return [read, history, watch, { name: 'session.send', supported: false, reason: 'read-only: native turn не поддержан', limits: null }]
  }

  async listSessions(params, scope) {
    const environmentId = this.#requireBinding(scope)
    const installationId = this.#installation(scope)
    try {
      const source = this.#ensureSource()
      const files = await source.list()
      const scan = source.scanInfo()
      return {
        sessions: files.map(file => normalizeSession(file, environmentId, installationId)),
        skipped: source.skipped?.() ?? null,
        truncated: scan.truncated,
        reason: scan.reason,
        source: 'codex',
        mode: 'read-only',
      }
    } catch (error) { fail(safeCode(error.code), error.message) }
  }

  async getHistory(params, scope) {
    const environmentId = this.#requireBinding(scope)
    const installationId = this.#installation(scope)
    const ref = this.#requireRef(params, scope, environmentId, installationId)
    try {
      const data = await this.#ensureSource().history(ref.native_session_id)
      const info = data.info
      const result = {
        schema: 'harnessport.history.v1',
        ...sessionRef({ environmentId: ref.installation.environment_id, installationId, nativeSessionId: info.id, projectId: info.cwd || null }),
        session_ref: ref,
        source: 'codex',
        project_id: info.cwd || null,
        model: data.model, cli_version: data.cli_version, parent_thread_id: data.parent_thread_id,
        messages: data.messages
          .filter(message => Array.isArray(message.blocks) && message.blocks.length > 0)
          .map(message => ({ ...message, session_ref: ref, blocks: message.blocks })),
        tree: [],
        branches: [],
        mode: 'read-only-history',
      }
      if (Buffer.byteLength(JSON.stringify(result), 'utf8') > 8 * 1024 * 1024) fail('UNSUPPORTED', 'Codex history превышает лимит IPC-ответа')
      return result
    } catch (error) { fail(safeCode(error.code), error.message) }
  }

  async watchSession(params, scope) {
    const environmentId = this.#requireBinding(scope)
    const installationId = this.#installation(scope)
    const ref = this.#requireRef(params, scope, environmentId, installationId)
    const cursor = typeof params?.cursor === 'string' && params.cursor.length > 0 ? params.cursor : null
    const maxEvents = Number.isInteger(params?.maxEvents) && params.maxEvents > 0 ? Math.min(params.maxEvents, 1000) : 100
    try {
      const data = await this.#ensureSource().watch(ref.native_session_id, cursor, maxEvents)
      const result = {
        events: data.events.map(event => ({ ...event, type: 'message', session_ref: ref, mode: 'file-snapshot' })),
        cursor: data.cursor, mode: 'file-snapshot', session_ref: ref,
        bounded: { max_events: maxEvents },
      }
      if (Buffer.byteLength(JSON.stringify(result), 'utf8') > 8 * 1024 * 1024) fail('UNSUPPORTED', 'Codex watch превышает лимит IPC-ответа')
      return result
    } catch (error) { fail(safeCode(error.code), error.message) }
  }

  async sendMessage() { fail('UNSUPPORTED', 'Codex adapter read-only: native turn не поддержан') }
  async resumeSession() { fail('UNSUPPORTED', 'Codex adapter read-only: native resume не поддержан') }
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

export function createAdapter(options) { return new CodexAdapter(options) }
