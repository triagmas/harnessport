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

  async prompt(ref, text) {
    const cookie = await this.ensure()
    const result = await this.#deps.rpc(this.base, cookie, 'session/prompt', {
      args: {
        request: {
          requestId: randomUUID(),
          sessionId: ref?.native_session_id,
          mode: 'queue',
          content: [{ type: 'text', text }],
        },
      },
    })
    return { sessionId: ref?.native_session_id ?? null, raw: result }
  }

  async getHistory() {
    throw new AdapterError('UNSUPPORTED', 'web session/follow history не заявлена в R3')
  }

  async close() {
    this.#mux?.close?.()
    this.#mux = null
  }
}
