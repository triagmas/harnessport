// Ядро DSH-адаптера: чистые операции поверх двух транспортов. Адаптер не
// запускает нативную установку для discovery и не смешивает SDK/web модели.

import { normalizeHistory, normalizeSessions, sessionRef } from './normalize.mjs'

export const SDK_API = '1'
export const PLUGIN_ID = 'harnessport-dsh'
export const ENGINE_ID = 'dsh'

export class AdapterError extends Error {
  constructor(code, message, data = null) {
    super(message)
    this.name = 'AdapterError'
    this.code = code
    this.data = data
  }
}

function fail(code, message) {
  throw new AdapterError(code, message)
}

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
  if (ref.installation?.engine_id !== ENGINE_ID) fail('ENGINE_ERROR', 'sessionRef.engine_id должен быть dsh')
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

export class DshAdapter {
  #sdk
  #web
  #installationId
  #logger
  #sent = new Map()
  #sessionTransport = new Map()

  constructor({ sdk = null, web = null, installationId = 'dsh-install', logger = () => {} } = {}) {
    if (sdk === null && web === null) fail('UNSUPPORTED', 'нет ни SDK stdio, ни Web mux транспорта')
    this.#sdk = sdk
    this.#web = web
    this.#installationId = installationId
    this.#logger = logger
  }

  #transport(name) {
    if (name === 'sdk') {
      if (!this.#sdk) fail('UNSUPPORTED', 'SDK stdio транспорт не сконфигурирован')
      return this.#sdk
    }
    if (name === 'web') {
      if (!this.#web) fail('UNSUPPORTED', 'Web mux транспорт не сконфигурирован')
      return this.#web
    }
    return fail('UNSUPPORTED', `неизвестный транспорт ${name}`)
  }

  #pickTransport(params) {
    const requested = params?.transport
    if (requested !== undefined) return this.#transport(requested)
    if (this.#sdk) return this.#sdk
    return this.#transport('web')
  }

  initialize(params = {}) {
    if (params.model !== undefined && params.model !== null) {
      // Модель задаётся на initialize текущего транспорта; web-модель отдельно.
      if (this.#sdk) this.#sdk.setModel?.(params.model)
    }
    return {
      sdkApi: SDK_API,
      pluginId: PLUGIN_ID,
      engine: ENGINE_ID,
      transports: { sdk: this.#sdkReady(), web: Boolean(this.#web) },
    }
  }

  #sdkReady() {
    return Boolean(this.#sdk) && (this.#sdk.available?.() ?? true)
  }

  #capabilities() {
    const sdkReady = this.#sdkReady()
    return [
      {
        name: 'session.read',
        supported: Boolean(this.#web),
        reason: this.#web ? null : 'SDK stdio не предоставляет session/list; нужен web transport',
        limits: null,
      },
      { name: 'session.watch', supported: Boolean(this.#web) || sdkReady, reason: null, limits: null },
      {
        name: 'session.send',
        supported: sdkReady || Boolean(this.#web),
        reason: sdkReady || this.#web ? null : this.#sdk?.unavailableReason?.() ?? 'dsh не найден: укажите HARNESSPORT_DSH_BIN',
        limits: null,
      },
    ]
  }

  detect() {
    return this.#capabilities()
  }

  getCapabilities() {
    return this.#capabilities()
  }

  async listSessions(params = {}, scope = {}) {
    const environmentId = requireScope(scope)
    const transportName = params?.transport
      ?? (this.#web ? 'web' : 'sdk')
    const transport = this.#transport(transportName)
    if (typeof transport.listSessions !== 'function') {
      fail('UNSUPPORTED', `${transportName} не умеет session/list`)
    }
    const raw = await transport.listSessions()
    const sessions = normalizeSessions(raw, {
      environmentId,
      installationId: this.#installationId,
      transport: transportName,
    })
    for (const session of sessions) {
      const key = [session.installation.environment_id, session.native_session_id].join('/')
      this.#sessionTransport.set(key, transportName)
    }
    return { sessions }
  }

  async getHistory(params = {}, scope = {}) {
    const ref = requireRef(params, scope, this.#installationId)
    const transportName = params?.transport ?? this.#sessionTransport.get(
      [ref.installation.environment_id, ref.native_session_id].join('/'),
    ) ?? (this.#web ? 'web' : 'sdk')
    const transport = this.#transport(transportName)
    if (typeof transport.getHistory !== 'function') {
      fail('UNSUPPORTED', `${transportName} не умеет getHistory`)
    }
    const messages = await transport.getHistory(ref)
    return { messages: normalizeHistory(messages, { transport: transportName }), source: 'dsh' }
  }

  async sendMessage(params = {}, scope = {}) {
    const environmentId = requireScope(scope)
    if (typeof params?.text !== 'string' || params.text.length === 0) {
      fail('ENGINE_ERROR', 'sendMessage требует text')
    }
    if (params.model !== undefined) {
      fail('UNSUPPORTED', 'model switch не поддержан: модель фиксируется на initialize транспорта')
    }
    const requestId = params.requestId
    if (typeof requestId !== 'string' || requestId.length === 0) {
      fail('ENGINE_ERROR', 'sendMessage требует requestId для идемпотентности')
    }
    if (this.#sent.has(requestId)) return this.#sent.get(requestId)

    const ref = params.sessionRef ?? null
    if (ref) requireRef({ sessionRef: ref }, scope, this.#installationId)
    const transportName = params.transport
      ?? (ref ? this.#sessionTransport.get([environmentId, ref.native_session_id].join('/')) : null)
      ?? (this.#sdk ? 'sdk' : 'web')
    const transport = this.#transport(transportName)
    if (typeof transport.prompt !== 'function') fail('UNSUPPORTED', `${transportName} не умеет prompt`)
    const result = await transport.prompt(ref, params.text)
    const value = {
      accepted: true,
      requestId,
      transport: transportName,
      sessionId: result?.sessionId ?? ref?.native_session_id ?? null,
    }
    this.#sent.set(requestId, value)
    return value
  }

  async shutdown() {
    await this.#sdk?.stop?.()
    await this.#web?.close?.()
    return { stopped: true }
  }
}

export function createAdapter(options = {}) {
  return new DshAdapter(options)
}

export async function handleRequest(adapter, request) {
  const id = request?.id ?? 0
  if (request?.jsonrpc !== '2.0') {
    return { jsonrpc: '2.0', id, error: { code: 'INCOMPATIBLE_VERSION', message: 'jsonrpc must be 2.0' } }
  }
  const params = request.params ?? {}
  const scope = request.scope ?? {}
  try {
    let result
    switch (request.method) {
      case 'initialize': result = await adapter.initialize(params); break
      case 'detect': result = adapter.detect(params); break
      case 'getCapabilities': result = adapter.getCapabilities(); break
      case 'listSessions': result = await adapter.listSessions(params, scope); break
      case 'getHistory': result = await adapter.getHistory(params, scope); break
      case 'sendMessage': result = await adapter.sendMessage(params, scope); break
      case 'sendCount': result = adapter.detect ? 0 : 0; break
      case 'shutdown': result = await adapter.shutdown(); break
      default: fail('UNSUPPORTED', `неизвестный метод ${request.method}`)
    }
    return { jsonrpc: '2.0', id, result }
  } catch (error) {
    return {
      jsonrpc: '2.0',
      id,
      error: { code: error.code ?? 'ENGINE_ERROR', message: error.message ?? String(error) },
    }
  }
}
