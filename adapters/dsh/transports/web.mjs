// Web mux транспорт: переиспользует web.mjs (токен 0600, login, mux, webRpc).
// Только loopback endpoint; токен не логируется.
import { randomUUID } from 'node:crypto'
import { loadWebToken, openMux, webLogin, webRpc } from '../../../daemon/src/web.mjs'
import { AdapterError } from '../adapter.mjs'

const LOOPBACK = new Set(['127.0.0.1', 'localhost', '::1', '[::1]'])

export function validateWebBase(raw) {
  let url
  try {
    url = new URL(raw)
  } catch {
    throw new AdapterError('UNSUPPORTED', 'web base: некорректный URL')
  }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') {
    throw new AdapterError('UNSUPPORTED', 'web base: только http(s) loopback')
  }
  if (!LOOPBACK.has(url.hostname)) {
    throw new AdapterError('UNSUPPORTED', `web base не loopback: ${url.hostname}`)
  }
  if (url.username || url.password) {
    throw new AdapterError('UNSUPPORTED', 'web base: credentials в URL запрещены')
  }
  return url
}

export class DshWebTransport {
  #deps
  #cookie = null
  #mux = null

  constructor({ base, tokenFile = null, deps = {} } = {}) {
    this.base = validateWebBase(base).origin
    this.tokenFile = tokenFile
    this.#deps = {
      loadToken: deps.loadToken ?? (() => loadWebToken(tokenFile ?? undefined)),
      login: deps.login ?? webLogin,
      rpc: deps.rpc ?? webRpc,
      openMux: deps.openMux ?? openMux,
    }
  }

  async ensure() {
    if (this.#cookie) return this.#cookie
    const token = this.#deps.loadToken()
    if (typeof token !== 'string' || token.length === 0) {
      throw new AdapterError('ENGINE_ERROR', 'web token пуст')
    }
    this.#cookie = await this.#deps.login(this.base, token)
    return this.#cookie
  }

  async listSessions() {
    const cookie = await this.ensure()
    const value = await this.#deps.rpc(this.base, cookie, 'session/list', { args: { _request: {} } })
    return value?.items ?? []
  }

  async prompt(ref, text, requestId = null) {
    let cookie
    try {
      cookie = await this.ensure()
    } catch (error) {
      error.beforeSend = true
      throw error
    }
    const result = await this.#deps.rpc(this.base, cookie, 'session/prompt', {
      args: {
        request: {
          // Стабильный scoped requestId из адаптера; иначе новый.
          requestId: requestId ?? randomUUID(),
          sessionId: ref?.native_session_id,
          mode: 'queue',
          content: [{ type: 'text', text }],
        },
      },
    })
    const upstream = result && typeof result === 'object' ? result : {}
    const has = key => Object.prototype.hasOwnProperty.call(upstream, key)
    // Не подменяем identity запроса ожидаемыми значениями: явные поля
    // upstream передаются как есть (или null при отсутствии), а принятие —
    // только по явному сигналу upstream. Документированный ответ web —
    // {accepted:true}; SDK — {messageId}; оба остаются accepted-only ack.
    const accepted = upstream.accepted === true
      || (upstream.accepted === undefined
        && typeof upstream.messageId === 'string' && upstream.messageId.length > 0)
    return {
      sessionId: has('sessionId') ? upstream.sessionId : null,
      requestId: has('requestId') ? upstream.requestId : null,
      accepted,
      correlation: 'rpc_envelope',
      raw: result,
    }
  }

  async getHistory() {
    throw new AdapterError('UNSUPPORTED', 'web session/follow history не заявлена в R3')
  }

  /**
   * Bounded session/follow. Deadline покрывает connect + follow; mux и
   * subscription закрываются на всех выходах; обрыв — typed DISCONNECTED,
   * не тихий partial success.
   */
  async watch(ref, { maxEvents = 100, timeoutMs = 5000 } = {}) {
    if (typeof ref?.native_session_id !== 'string' || ref.native_session_id.length === 0) {
      throw new AdapterError('ENGINE_ERROR', 'watch требует sessionRef.native_session_id')
    }
    return new Promise((resolve, reject) => {
      let finished = false
      let mux = null
      let subscription = null
      const controller = new AbortController()
      const frames = []
      const closeOwned = () => {
        try { controller.abort() } catch {}
        try { subscription?.close?.() } catch {}
        try { mux?.close?.() } catch {}
        this.#mux = null
      }
      const finish = (error = null) => {
        if (finished) return
        finished = true
        clearTimeout(timer)
        closeOwned()
        if (error) reject(error)
        else resolve(frames)
      }
      const timer = setTimeout(() => {
        finish(new AdapterError('DISCONNECTED', `watch: таймаут ${timeoutMs} мс (connect/follow)`))
      }, timeoutMs)
      ;(async () => {
        try {
          const cookie = await this.ensure()
          if (finished) return
          mux = await this.#deps.openMux(this.base, cookie, { signal: controller.signal })
          if (finished) { try { mux.close?.() } catch {} ; return }
          this.#mux = mux
          subscription = mux.stream('session/follow', {
            args: {
              request: {
                address: { kind: 'session', sessionId: ref.native_session_id },
                assistantStream: true,
              },
            },
          }, {
            onItem: frame => {
              if (finished) return
              frames.push(frame)
              if (frame?.event?.type === 'turn/end' || frames.length >= maxEvents) finish()
            },
            onError: () => finish(new AdapterError('DISCONNECTED', 'watch: обрыв session/follow')),
            onEnd: () => finish(),
          })
        } catch (error) {
          finish(error instanceof AdapterError
            ? error
            : new AdapterError('DISCONNECTED', `watch: ${error?.message ?? error}`))
        }
      })()
    })
  }

  async close() {
    this.#mux?.close?.()
    this.#mux = null
  }
}
