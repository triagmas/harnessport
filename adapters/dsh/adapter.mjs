// Ядро DSH-адаптера: чистые операции поверх двух транспортов. Адаптер не
// запускает нативную установку для discovery и не смешивает SDK/web модели.

import { HISTORY_SCHEMA, normalizeHistory, normalizeSessions, normalizeWatchFrames } from './normalize.mjs'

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

function scopedKey(parts) {
  // JSON-массив коллизийно-безопасен для непрозрачных id с '/'.
  return JSON.stringify(parts)
}

function hasOwn(value, key) {
  return value !== null && typeof value === 'object'
    && Object.prototype.hasOwnProperty.call(value, key)
}

function hasMessageId(value) {
  return hasOwn(value, 'messageId')
    && typeof value.messageId === 'string' && value.messageId.length > 0
}

/**
 * Явное поле ответа upstream: raw имеет приоритет; wrapper-транспорта
 * использует null только для «поле отсутствовало». Так null в raw остаётся
 * явным (невалидным) значением, а не молча становится omitted.
 */
function explicitField(raw, result, field) {
  if (hasOwn(raw, field)) return { present: true, value: raw[field] }
  if (hasOwn(result, field) && result[field] !== null && result[field] !== undefined) {
    return { present: true, value: result[field] }
  }
  return { present: false, value: undefined }
}

function upstreamAccepted(raw, result) {
  if (hasOwn(raw, 'accepted')) return raw.accepted === true
  if (hasOwn(result, 'accepted')) return result.accepted === true
  return hasMessageId(raw) || hasMessageId(result)
}

function identityCorrelation(field, expected) {
  if (!field.present) {
    return { correlation: 'rpc_envelope', value: expected, mismatch: false }
  }
  if (typeof field.value !== 'string' || field.value.length === 0 || field.value !== expected) {
    return { correlation: 'mismatch', value: field.value, mismatch: true }
  }
  return { correlation: 'explicit', value: field.value, mismatch: false }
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
  #requests = new Map()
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
    const watchReady = Boolean(this.#web?.watch) || Boolean(sdkReady && this.#sdk?.watch)
    // Если сконфигурирован web, discovery идёт по web-сессиям: SDK history
    // хранит только собственные in-memory события процесса и не покрывает
    // обнаруженные web-сессии. Поэтому engine-level history.read честно
    // неподдержан для mixed sdk+web; standalone SDK-only история остаётся.
    const historyReady = Boolean(
      !this.#web && sdkReady && typeof this.#sdk?.getHistory === 'function',
    )
    const historyReason = historyReady
      ? null
      : this.#web
        ? 'DSH web history не поддержана для обнаруженных web-сессий; SDK history — только собственные in-memory события процесса'
        : 'DSH SDK history недоступна: SDK не готов или не предоставляет getHistory'
    return [
      {
        name: 'session.read',
        supported: Boolean(this.#web),
        reason: this.#web ? null : 'SDK stdio не предоставляет session/list; нужен web transport',
        limits: null,
      },
      {
        name: 'history.read',
        supported: historyReady,
        reason: historyReason,
        limits: historyReady
          ? { schema: HISTORY_SCHEMA, transport: 'sdk', scope: 'own_process_memory_only' }
          : null,
      },
      {
        name: 'session.watch',
        supported: watchReady,
        reason: watchReady ? null : 'watch/session.follow не поддержан транспортом',
        limits: null,
      },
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
    return {
      schema: HISTORY_SCHEMA,
      session_ref: ref,
      source: 'dsh',
      transport: transportName,
      messages: normalizeHistory(messages, { transport: transportName, sessionRef: ref }),
    }
  }

  async watchSession(params = {}, scope = {}) {
    const ref = requireRef(params, scope, this.#installationId)
    const transportName = params?.transport
      ?? this.#sessionTransport.get([ref.installation.environment_id, ref.native_session_id].join('/'))
      ?? (this.#web?.watch ? 'web' : 'sdk')
    const transport = this.#transport(transportName)
    if (typeof transport.watch !== 'function') {
      fail('UNSUPPORTED', `${transportName} не умеет session/follow`)
    }
    const maxEvents = Number.isInteger(params.maxEvents) && params.maxEvents > 0
      ? Math.min(params.maxEvents, 1000)
      : 100
    const timeoutMs = Number.isInteger(params.timeoutMs) && params.timeoutMs > 0
      ? Math.min(params.timeoutMs, 30000)
      : 5000
    const frames = await transport.watch(ref, { maxEvents, timeoutMs })
    return {
      events: normalizeWatchFrames(frames, { sessionRef: ref, transport: transportName }),
      transport: transportName,
      session_ref: ref,
      bounded: { max_events: maxEvents, timeout_ms: timeoutMs },
    }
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
    // Полный scope: installation/session в scope не должны расходиться с ref.
    if (scope.installation_id !== undefined && scope.installation_id !== this.#installationId) {
      fail('PERMISSION_REQUIRED', 'scope.installation_id не совпадает с установкой адаптера')
    }
    const ref = params.sessionRef ?? null
    if (ref) requireRef({ sessionRef: ref }, scope, this.#installationId)
    const sessionId = ref?.native_session_id ?? (typeof params.sessionId === 'string' ? params.sessionId : null)
    if (!sessionId) fail('ENGINE_ERROR', 'sendMessage требует sessionRef или sessionId')
    if (scope.session_ref !== undefined) {
      const scoped = scope.session_ref
      if (scoped?.native_session_id !== sessionId
        || scoped?.installation?.environment_id !== environmentId
        || scoped?.installation?.installation_id !== this.#installationId) {
        fail('PERMISSION_REQUIRED', 'scope.session_ref не совпадает с sessionRef/sessionId')
      }
    }

    // Transport выбирается ДО кэша и входит в fingerprint.
    const transportName = params.transport
      ?? this.#sessionTransport.get([environmentId, sessionId].join('/'))
      ?? (this.#sdk ? 'sdk' : 'web')
    const transport = this.#transport(transportName)
    if (typeof transport.prompt !== 'function') fail('UNSUPPORTED', `${transportName} не умеет prompt`)

    const key = scopedKey([environmentId, this.#installationId, sessionId, requestId])
    const payload = scopedKey([params.text, transportName])
    const existing = this.#requests.get(key)
    if (existing) {
      if (existing.payload !== payload) {
        fail('ENGINE_ERROR', 'requestId уже использован с другим payload/transport в этом scope')
      }
      if (existing.state === 'pending') return existing.promise
      if (existing.state === 'ambiguous') {
        fail('ENGINE_ERROR', 'результат предыдущего prompt неизвестен: повтор не отправлен')
      }
      return existing.value
    }

    const promise = (async () => {
      const result = await transport.prompt(ref ?? { native_session_id: sessionId }, params.text, requestId)
      const raw = result && hasOwn(result, 'raw') ? result.raw : result
      const sessionField = explicitField(raw, result, 'sessionId')
      const requestField = explicitField(raw, result, 'requestId')
      const session = identityCorrelation(sessionField, sessionId)
      const request = identityCorrelation(requestField, requestId)
      // Принятие — только явный ack upstream и отсутствие противоречия в
      // identity/requestId. Явное противоречие не подменяем ожидаемым
      // значением; omitted identity остаётся RPC-envelope корреляцией, а не
      // доказанной identity. accepted !== completed: terminal status не
      // выдумывается, accepted-only остаётся unknown на стороне R7.
      const accepted = upstreamAccepted(raw, result) && !session.mismatch && !request.mismatch
      return {
        accepted,
        requestId: request.value,
        transport: transportName,
        sessionId: session.value,
        correlation: { session: session.correlation, request: request.correlation },
        ...(ref && !session.mismatch ? { session_ref: ref } : {}),
      }
    })()
    const claim = { payload, state: 'pending', promise, value: null }
    this.#requests.set(key, claim)
    try {
      claim.value = await promise
      claim.state = 'done'
      return claim.value
    } catch (error) {
      if (error?.beforeSend === true) {
        // Доказанный отказ до отправки: повтор безопасен.
        this.#requests.delete(key)
      } else {
        // Любая ошибка после передачи prompt: результат неизвестен.
        claim.state = 'ambiguous'
      }
      throw error
    }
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
      case 'watchSession': result = await adapter.watchSession(params, scope); break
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
