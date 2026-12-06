// Pi Engine Adapter: независимый read-only адаптер штатного Pi SessionManager.
// Discovery/history/watch не запускают native Pi и не пишут в его каталоги.
import { existsSync } from 'node:fs'
import { homedir } from 'node:os'
import { join, resolve } from 'node:path'
import { loadPiSdk, PiSessionSource, PiSdkError } from './sdk.mjs'
import { ENGINE_ID, buildHistory, normalizeSessions, normalizeWatch, sessionRef } from './normalize.mjs'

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

function fail(code, message) { throw new AdapterError(code, message) }

function requireScope(scope) {
  const environmentId = scope?.environment_id
  if (typeof environmentId !== 'string' || environmentId.length === 0) {
    fail('ENGINE_ERROR', 'scope.environment_id обязателен')
  }
  return environmentId
}

function requireRef(params, scope, installationId) {
  const ref = params?.sessionRef
  if (!ref || typeof ref !== 'object') fail('ENGINE_ERROR', 'sessionRef обязателен')
  const environmentId = requireScope(scope)
  if (ref.installation?.engine_id !== ENGINE_ID) fail('ENGINE_ERROR', 'sessionRef.engine_id должен быть pi')
  if (ref.installation?.environment_id !== environmentId) {
    fail('PERMISSION_REQUIRED', 'sessionRef вне scope.environment_id')
  }
  if (ref.installation?.installation_id !== installationId) {
    fail('PERMISSION_REQUIRED', 'sessionRef вне installation scope')
  }
  if (typeof ref.native_session_id !== 'string' || ref.native_session_id.length === 0) {
    fail('ENGINE_ERROR', 'sessionRef.native_session_id обязателен')
  }
  return ref
}

export class PiAdapter {
  #sessionsRoot
  #installationId
  #sdkState = null
  #source = null

  constructor({ sessionsRoot = process.env.HARNESSPORT_PI_SESSIONS ?? join(homedir(), '.pi/agent/sessions'), installationId = process.env.HARNESSPORT_PI_INSTALLATION ?? 'pi', sdk = null } = {}) {
    if (typeof sessionsRoot !== 'string' || sessionsRoot.length === 0) {
      fail('ENGINE_ERROR', 'sessionsRoot обязателен')
    }
    this.#sessionsRoot = resolve(sessionsRoot)
    this.#installationId = installationId
    this.#sdkState = sdk
  }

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
    this.#source = new PiSessionSource({ sdk: state.module, sessionsRoot: this.#sessionsRoot })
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
    const environmentId = requireScope(scope)
    const capabilities = [
      { name: 'session.read', supported: false, reason: 'Pi SDK не найден', limits: null },
      { name: 'session.watch', supported: false, reason: 'Pi SDK не найден', limits: null },
      { name: 'session.send', supported: false, reason: 'read-only: native prompt не поддержан', limits: null },
    ]
    try {
      const source = await this.#ensureSource()
      await source.list()
      capabilities[0] = { name: 'session.read', supported: true, reason: null, limits: null }
      capabilities[1] = {
        name: 'session.watch',
        supported: true,
        reason: null,
        limits: { mode: 'file-snapshot', note: 'read-only JSONL poll, не live bridge' },
      }
    } catch (error) {
      capabilities[0].reason = error.message
      capabilities[1].reason = error.message
    }
    return { capabilities, environment_id: environmentId, engine: ENGINE_ID, read_only: true }
  }

  async listSessions(params, scope) {
    const environmentId = requireScope(scope)
    const source = await this.#ensureSource()
    let raw
    try {
      raw = await source.list()
    } catch (error) {
      fail(error.code === 'NOT_INSTALLED' ? 'NOT_INSTALLED' : 'ENGINE_ERROR', error.message)
    }
    return {
      sessions: normalizeSessions(raw, { environmentId, installationId: this.#installationId }),
      source: 'pi',
      mode: 'read-only',
    }
  }

  async getHistory(params, scope) {
    const ref = requireRef(params, scope, this.#installationId)
    const source = await this.#ensureSource()
    let data
    try {
      data = await source.history(ref.native_session_id, { leafId: params.leafId ?? null })
    } catch (error) {
      const code = error.code === 'SESSION_NOT_FOUND' ? 'SESSION_NOT_FOUND'
        : error.code === 'NOT_INSTALLED' ? 'NOT_INSTALLED' : 'ENGINE_ERROR'
      fail(code, error.message)
    }
    return {
      ...buildHistory({
        entries: data.entries,
        tree: data.tree,
        leafId: data.leafId,
        contextMessages: data.contextMessages,
        installationId: this.#installationId,
        environmentId: scope.environment_id,
        nativeSessionId: ref.native_session_id,
        cwd: data.info?.cwd ?? null,
      }),
      source: 'pi',
      transport: 'file',
    }
  }

  async watchSession(params, scope) {
    const ref = requireRef(params, scope, this.#installationId)
    const source = await this.#ensureSource()
    const maxEvents = Number.isInteger(params.maxEvents) && params.maxEvents > 0
      ? Math.min(params.maxEvents, 1000)
      : 100
    const cursor = typeof params.cursor === 'string' && params.cursor.length > 0 ? params.cursor : null
    let data
    try {
      data = await source.entries(ref.native_session_id)
    } catch (error) {
      const code = error.code === 'SESSION_NOT_FOUND' ? 'SESSION_NOT_FOUND'
        : error.code === 'NOT_INSTALLED' ? 'NOT_INSTALLED' : 'ENGINE_ERROR'
      fail(code, error.message)
    }
    return {
      ...normalizeWatch({
        entries: data.entries,
        cursor,
        maxEvents,
        sessionRef: sessionRef({
          environmentId: scope.environment_id,
          installationId: this.#installationId,
          nativeSessionId: ref.native_session_id,
          projectId: data.info?.cwd ?? null,
        }),
        cwd: data.info?.cwd ?? null,
      }),
      transport: 'file',
      session_ref: ref,
    }
  }

  async sendMessage() {
    fail('UNSUPPORTED', 'Pi adapter read-only: native prompt не поддержан в R4')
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
      case 'shutdown': return this.shutdown()
      default: fail('UNSUPPORTED', `неизвестный метод ${method}`)
    }
  }
}

export function createAdapter(options = {}) {
  return new PiAdapter(options)
}
