// Pi Engine Adapter: независимый read-only адаптер штатного Pi SessionManager.
// Discovery/history/watch не запускают native Pi и не пишут в его каталоги.
import { existsSync } from 'node:fs'
import { homedir } from 'node:os'
import { join, resolve } from 'node:path'
import { loadPiSdk, PiSessionSource, PiSdkError } from './sdk.mjs'
import { ENGINE_ID, buildHistory, normalizeSessions, normalizeWatch, sessionRef, watchAnchor } from './normalize.mjs'

export const SDK_API = '1'
export const PLUGIN_ID = 'harnessport-pi'

export class AdapterError extends Error {
  constructor(code, message, data = null) {
    super(message)
    this.name = 'AdapterError'
    this.code = code
    this.data = data
  }
}

const SAFE_CODES = new Set([
  'INCOMPATIBLE_VERSION', 'NOT_INSTALLED', 'UNSUPPORTED',
  'PERMISSION_REQUIRED', 'SESSION_NOT_FOUND', 'CURSOR_GAP', 'ENGINE_ERROR',
])

function safeCode(code) { return SAFE_CODES.has(code) ? code : 'ENGINE_ERROR' }

function fail(code, message) { throw new AdapterError(code, message) }

function requireScope(scope) {
  const environmentId = scope?.environment_id
  if (typeof environmentId !== 'string' || environmentId.length === 0) {
    fail('ENGINE_ERROR', 'scope.environment_id обязателен')
  }
  return environmentId
}

function requireRef(params, scope, adapter) {
  const ref = params?.sessionRef
  if (!ref || typeof ref !== 'object') fail('ENGINE_ERROR', 'sessionRef обязателен')
  const environmentId = adapter.binding(scope)
  const installationId = adapter.installationFor(scope)
  if (ref.installation?.engine_id !== ENGINE_ID) fail('ENGINE_ERROR', 'sessionRef.engine_id должен быть pi')
  if (ref.installation?.environment_id !== environmentId) fail('PERMISSION_REQUIRED', 'sessionRef вне trusted environment')
  if (ref.installation?.installation_id !== installationId) fail('PERMISSION_REQUIRED', 'sessionRef вне installation scope')
  if (typeof ref.native_session_id !== 'string' || ref.native_session_id.length === 0) {
    fail('ENGINE_ERROR', 'sessionRef.native_session_id обязателен')
  }
  if (scope.session_ref !== undefined) {
    const scoped = scope.session_ref
    if (scoped?.native_session_id !== ref.native_session_id
      || scoped?.installation?.environment_id !== environmentId
      || scoped?.installation?.installation_id !== installationId
      || scoped?.installation?.engine_id !== ENGINE_ID) {
      fail('PERMISSION_REQUIRED', 'scope.session_ref не совпадает с sessionRef')
    }
  }
  return ref
}

export class PiAdapter {
  #sessionsRoot
  #environmentId
  #installationId
  #limits = {}
  #opendir = null
  #sdkState = null
  #source = null

  constructor({ sessionsRoot = process.env.HARNESSPORT_PI_SESSIONS ?? join(homedir(), '.pi/agent/sessions'), environmentId = process.env.HARNESSPORT_PI_ENVIRONMENT ?? null, installationId = process.env.HARNESSPORT_PI_INSTALLATION ?? null, sdk = null, limits = {}, opendir = null } = {}) {
    if (typeof sessionsRoot !== 'string' || sessionsRoot.length === 0) {
      fail('ENGINE_ERROR', 'sessionsRoot обязателен')
    }
    this.#sessionsRoot = resolve(sessionsRoot)
    this.#environmentId = environmentId
    this.#installationId = installationId
    this.#sdkState = sdk
    this.#limits = limits
    this.#opendir = opendir
  }

  #requireBinding(scope) {
    const environmentId = scope?.environment_id
    if (typeof this.#environmentId === 'string' && this.#environmentId.length > 0) {
      if (environmentId !== this.#environmentId) {
        fail('PERMISSION_REQUIRED', 'scope.environment_id не соответствует trusted Pi binding')
      }
    } else if (typeof environmentId !== 'string' || environmentId.length === 0) {
      fail('NOT_INSTALLED', 'Pi environment binding не сконфигурирован (HARNESSPORT_PI_ENVIRONMENT)')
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
        fail('PERMISSION_REQUIRED', 'scope.installation_id не соответствует Pi installation')
      }
      return this.#installationId
    }
    if (typeof requested === 'string' && requested.length > 0) return requested
    return 'pi'
  }

  binding(scope) { return this.#requireBinding(scope) }

  installationFor(scope) { return this.#installation(scope) }

  async #ensureSdk() {
    if (this.#sdkState) {
      return this.#sdkState.module ? this.#sdkState : {
        module: this.#sdkState,
        SessionManager: this.#sdkState.SessionManager,
        source: 'injected',
      }
    }
    try {
      this.#sdkState = await loadPiSdk()
      return this.#sdkState
    } catch (error) {
      if (error instanceof PiSdkError) fail(error.code, error.message)
      throw error
    }
  }

  async #ensureSource() {
    const state = await this.#ensureSdk()
    if (this.#source) return this.#source
    this.#source = new PiSessionSource({ sdk: state.module, sessionsRoot: this.#sessionsRoot, limits: this.#limits,
      ...(this.#opendir ? { opendir: this.#opendir } : {}) })
    return this.#source
  }

  async initialize() {
    return {
      sdkApi: SDK_API,
      pluginId: PLUGIN_ID,
      engine: ENGINE_ID,
      readOnly: true,
      sessionsRootConfigured: existsSync(this.#sessionsRoot),
    }
  }

  async detect(scope) {
    let environmentId
    try {
      environmentId = this.#requireBinding(scope)
    } catch (error) {
      if (error.code === 'PERMISSION_REQUIRED') throw error
      return []
    }
    const read = { name: 'session.read', supported: false, reason: 'Pi SDK/каталог недоступен', limits: null }
    const history = { name: 'history.read', supported: false, reason: 'Pi SDK/каталог недоступен', limits: null }
    const watch = { name: 'session.watch', supported: false, reason: 'Pi SDK/каталог недоступен', limits: null }
    try {
      const source = await this.#ensureSource()
      await source.list()
      read.supported = true
      read.reason = null
      history.supported = true
      history.reason = null
      history.limits = { schema: 'harnessport.history.v1', branches: true, mode: 'file-snapshot' }
      watch.supported = true
      watch.reason = null
      watch.limits = { mode: 'file-snapshot', note: 'bounded read-only JSONL poll, не live bridge', max_events: 1000 }
    } catch (error) {
      read.reason = error.message
      history.reason = error.message
      watch.reason = error.message
    }
    return [
      read,
      history,
      watch,
      { name: 'session.send', supported: false, reason: 'read-only: native prompt не поддержан', limits: null },
    ]
  }

  async listSessions(params, scope) {
    const environmentId = this.binding(scope)
    const installationId = this.installationFor(scope)
    const source = await this.#ensureSource()
    let raw
    try {
      raw = await source.list()
    } catch (error) {
      fail(safeCode(error.code), error.message)
    }
    return {
      sessions: normalizeSessions(raw, { environmentId, installationId }),
      skipped: source.skipped?.() ?? null,
      source: 'pi',
      mode: 'read-only',
    }
  }

  async getHistory(params, scope) {
    const ref = requireRef(params, scope, this)
    const installationId = ref.installation.installation_id
    const source = await this.#ensureSource()
    let data
    try {
      data = await source.history(ref.native_session_id, { leafId: params.leafId ?? null })
    } catch (error) {
      fail(safeCode(error.code), error.message)
    }
    return {
      ...buildHistory({
        entries: data.entries,
        tree: data.tree,
        leafId: data.leafId,
        contextMessages: data.contextMessages,
        installationId,
        environmentId: ref.installation.environment_id,
        nativeSessionId: ref.native_session_id,
        cwd: data.info?.cwd ?? null,
        anchor: watchAnchor(data.info),
      }),
      // Полная корреляция: возвращаем ровно запрошенный SessionRef, а не
      // пересобранный project_id, который может отличаться от discovery.
      session_ref: ref,
      source: 'pi',
      transport: 'file',
    }
  }

  async watchSession(params, scope) {
    const ref = requireRef(params, scope, this)
    const installationId = ref.installation.installation_id
    const source = await this.#ensureSource()
    const maxEvents = Number.isInteger(params.maxEvents) && params.maxEvents > 0
      ? Math.min(params.maxEvents, 1000)
      : 100
    const cursor = typeof params.cursor === 'string' && params.cursor.length > 0 ? params.cursor : null
    let data
    try {
      data = await source.entries(ref.native_session_id)
    } catch (error) {
      fail(safeCode(error.code), error.message)
    }
    const result = {
      ...normalizeWatch({
        entries: data.entries,
        cursor,
        maxEvents,
        sessionRef: sessionRef({
          environmentId: ref.installation.environment_id,
          installationId,
          nativeSessionId: ref.native_session_id,
          projectId: data.info?.cwd ?? null,
        }),
        cwd: data.info?.cwd ?? null,
        anchor: watchAnchor(data.info),
      }),
      transport: 'file',
      session_ref: ref,
    }
    if (result.gap) fail('CURSOR_GAP', 'cursor не найден в сессии: нужен reset/повторный список')
    return result
  }

  async sendMessage() {
    fail('UNSUPPORTED', 'Pi adapter read-only: native prompt не поддержан в R4')
  }

  async resumeSession() {
    fail('UNSUPPORTED', 'Pi adapter read-only: native resume не поддержан в R4')
  }

  async shutdown() {
    return { ok: true }
  }

  async handleRequest(method, params = {}, scope = {}) {
    switch (method) {
      case 'initialize': return this.initialize()
      case 'detect': return this.detect(scope)
      case 'listSessions': return this.listSessions(params, scope)
      case 'getHistory': return this.getHistory(params, scope)
      case 'watchSession': return this.watchSession(params, scope)
      case 'sendMessage': return this.sendMessage(params, scope)
      case 'resumeSession': return this.resumeSession(params, scope)
      case 'shutdown': return this.shutdown()
      default: fail('UNSUPPORTED', `неизвестный метод ${method}`)
    }
  }
}

export function createAdapter(options = {}) {
  return new PiAdapter(options)
}
