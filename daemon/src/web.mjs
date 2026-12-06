// Клиент web-профиля DSH: штатный вход по токену и mux /api/remote.mux.
// Токен берётся из env или файла 0600; журнал и логи не читаются.
// WebSocket — стандартная библиотека ws (проверяет Sec-WebSocket-Accept сама).
import { existsSync, readFileSync, realpathSync, statSync } from 'node:fs'
import { execFileSync } from 'node:child_process'
import { createRequire } from 'node:module'
import { homedir } from 'node:os'
import { stateDir } from './env.mjs'
import { join } from 'node:path'
import { request as httpRequest } from 'node:http'
import { randomUUID } from 'node:crypto'

export const MUX_PATH = '/api/remote.mux'

export function defaultStateDir() {
  return stateDir(homedir())
}

/**
 * Прочитать токен web-профиля: env DSH_WEB_TOKEN или файл 0600.
 * @param stateDir - каталог состояния (по умолчанию ~/.dsh/harnessport).
 * @returns токен.
 */
export function loadWebToken(stateDir = defaultStateDir()) {
  const fromEnv = process.env.DSH_WEB_TOKEN
  if (fromEnv) return fromEnv
  const file = process.env.DSH_WEB_TOKEN_FILE ?? join(stateDir, 'web-token')
  if (!existsSync(file)) {
    throw new Error(`токен web-профиля не задан: положи в ${file} с правами 0600 или задай DSH_WEB_TOKEN`)
  }
  const mode = statSync(file).mode & 0o777
  if ((mode & 0o077) !== 0) {
    throw new Error(`файл токена ${file}: права ${mode.toString(8)}, нужен 0600`)
  }
  return readFileSync(file, 'utf8').trim()
}

/**
 * Найти стандартную ws-библиотеку: своя зависимость, env или установка dsh.
 * @returns модуль ws.
 */
export function resolveWs() {
  const req = createRequire(import.meta.url)
  if (process.env.DSH_WS_PATH) return req(process.env.DSH_WS_PATH)
  try {
    return req('ws')
  } catch {
    const bin = realpathSync(execFileSync('which', ['dsh'], { encoding: 'utf8' }).trim())
    return createRequire(bin)('ws')
  }
}

/**
 * Штатный вход: GET /?token=... отдаёт 303 и HttpOnly-cookie.
 * @param base - корень web-профиля, например http://127.0.0.1:3080
 * @param token - токен из loadWebToken.
 * @returns значение заголовка Cookie.
 */
export function webLogin(base, token) {
  const url = new URL('/?token=' + encodeURIComponent(token), base)
  return new Promise((resolve, reject) => {
    const req = httpRequest(url, { method: 'GET', headers: { accept: 'text/html' } }, res => {
      res.resume()
      const cookies = res.headers['set-cookie']
      const cookie = Array.isArray(cookies) ? cookies[0]?.split(';')[0] : String(cookies ?? '').split(';')[0]
      if ((res.statusCode === 303 || res.statusCode === 302 || res.statusCode === 200) && cookie) {
        resolve(cookie)
      } else {
        reject(new Error(`вход не удался: HTTP ${res.statusCode}, cookie ${cookie ? 'есть' : 'нет'}`))
      }
    })
    req.on('error', reject)
    req.end()
  })
}

/**
 * Открыть mux и вернуть вызов одного endpoint.
 * @param base - корень web-профиля.
 * @param cookie - cookie из webLogin.
 * @returns { call, close }.
 */
export function openMux(base, cookie, { signal } = {}) {
  const { WebSocket } = resolveWs()
  const url = new URL(MUX_PATH, base)
  return new Promise((resolve, reject) => {
    if (signal?.aborted) {
      reject(new Error('mux: открытие отменено'))
      return
    }
    const ws = new WebSocket(url, { headers: { Cookie: cookie, Origin: url.origin } })
    const pending = new Map()
    let opened = false

    const api = {
      call(endpoint, payload = { args: {} }, timeoutMs = 30000) {
        const streamId = randomUUID()
        return new Promise((resolveCall, rejectCall) => {
          const timer = setTimeout(() => {
            pending.delete(streamId)
            rejectCall(new Error(`mux ${endpoint}: таймаут ${timeoutMs} мс`))
          }, timeoutMs)
          pending.set(streamId, {
            items: [],
            resolve(value) { clearTimeout(timer); resolveCall(value) },
            reject(error) { clearTimeout(timer); rejectCall(error) },
          })
          ws.send(JSON.stringify({ type: 'open', streamId, endpoint, payload }))
        })
      },
      stream(endpoint, payload, handlers = {}) {
        const streamId = randomUUID()
        pending.set(streamId, {
          streaming: true,
          onItem: handlers.onItem ?? (() => {}),
          onEnd: handlers.onEnd ?? (() => {}),
          onError: handlers.onError ?? (() => {}),
        })
        ws.send(JSON.stringify({ type: 'open', streamId, endpoint, payload }))
        return {
          close() {
            if (!pending.has(streamId)) return
            pending.delete(streamId)
            ws.send(JSON.stringify({ type: 'cancel', streamId }))
          },
        }
      },
      close() { ws.close() },
    }

    const failAll = error => {
      for (const [streamId, entry] of pending) {
        pending.delete(streamId)
        if (entry.streaming) entry.onError(error)
        else entry.reject(error)
      }
    }
    const cleanupSignal = () => signal?.removeEventListener?.('abort', onAbort)
    const onAbort = () => {
      cleanupSignal()
      const error = new Error('mux: открытие отменено')
      if (opened) {
        try { ws.close() } catch {}
      } else {
        try {
          if (typeof ws.terminate === 'function') ws.terminate()
          else ws.close()
        } catch {}
        failAll(error)
        reject(error)
      }
    }
    signal?.addEventListener?.('abort', onAbort, { once: true })

    ws.on('open', () => {
      opened = true
      cleanupSignal()
      resolve(api)
    })
    ws.on('error', error => {
      cleanupSignal()
      failAll(error)
      reject(error)
    })
    ws.on('close', () => {
      cleanupSignal()
      failAll(new Error('mux закрыт'))
      if (!opened) reject(new Error('mux закрыт до open'))
    })
    ws.on('message', data => {
      let message
      try { message = JSON.parse(String(data)) } catch { return }
      const entry = pending.get(message.streamId)
      if (!entry) return
      if (message.type === 'item') {
        if (entry.streaming) entry.onItem(message.value)
        else entry.items.push(message.value)
      } else if (message.type === 'error') {
        pending.delete(message.streamId)
        if (entry.streaming) entry.onError(new Error(message.error?.message ?? 'mux error'))
        else entry.reject(new Error(message.error?.message ?? 'mux error'))
      } else if (message.type === 'end') {
        pending.delete(message.streamId)
        if (entry.streaming) entry.onEnd()
        else entry.resolve(entry.items.length === 1 ? entry.items[0] : entry.items)
      }
    })
  })
}

/**
 * Unary Remote-вызов: POST /api/<method> с конвертом client-request.
 * @param base - корень web-профиля.
 * @param cookie - cookie из webLogin.
 * @param method - endpoint, например session/list.
 * @param payload - тело вызова, по умолчанию { args: { _request: {} } }.
 * @param timeoutMs - таймаут.
 * @returns значение из result.value.
 */
export async function webRpc(base, cookie, method, payload = { args: { _request: {} } }, timeoutMs = 30000) {
  const url = new URL(`/api/${method}`, base)
  const rpcId = randomUUID()
  const body = JSON.stringify({ type: 'client-request', rpcId, method, payload })
  const res = await fetch(url, {
    method: 'POST',
    headers: { cookie, 'content-type': 'application/json' },
    body,
    signal: AbortSignal.timeout(timeoutMs),
  })
  if (!res.ok) throw new Error(`HTTP ${res.status} для ${method}`)
  const json = await res.json()
  if (json?.type !== 'server-response' || json.rpcId !== rpcId || typeof json.result?.ok !== 'boolean') {
    throw new Error(`${method}: некорректный ответ (type=${json?.type}, rpcId ${json?.rpcId === rpcId ? 'совпал' : 'не совпал'}, ok=${typeof json?.result?.ok})`)
  }
  if (!json.result.ok) {
    const error = json.result.error
    throw new Error(`${method}: ${error?.code ?? 'error'}: ${error?.message ?? ''}`)
  }
  return json.result.value
}
