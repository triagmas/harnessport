// Общие проверки loopback-шлюза: сравнение секретов без утечки длины/байтов,
// Origin/CSRF для write-маршрутов и ограниченное чтение JSON-тела.
import { createHash, timingSafeEqual } from 'node:crypto'

export const DEFAULT_WRITE_BODY_LIMIT = 64 * 1024
export const DEFAULT_WRITE_BODY_TIMEOUT_MS = 5000

/**
 * Сравнение секретов за постоянное время. Хеширование выравнивает длину:
 * Unicode-строки одинаковой JS-длины, но разной UTF-8 длины не бросают
 * RangeError из timingSafeEqual.
 */
export function sameToken(a, b) {
  if (typeof a !== 'string' || typeof b !== 'string') return false
  const left = createHash('sha256').update(a, 'utf8').digest()
  const right = createHash('sha256').update(b, 'utf8').digest()
  return timingSafeEqual(left, right)
}

/** Точный Origin из разрешённого списка (без суффиксов/подстрок). */
export function isApprovedOrigin(req, origins) {
  const origin = req.headers.origin
  return typeof origin === 'string' && origins.includes(origin)
}

/** Bearer-токен из Authorization; иные схемы не принимаются. */
export function bearerCredential(req) {
  const header = req.headers.authorization
  if (typeof header !== 'string') return null
  if (!header.startsWith('Bearer ')) return null
  return header.slice('Bearer '.length)
}

/** JSON content-type: application/json с необязательными параметрами. */
export function isJsonContentType(req) {
  const raw = req.headers['content-type']
  if (typeof raw !== 'string') return false
  const media = raw.split(';', 1)[0].trim().toLowerCase()
  return media === 'application/json'
}

/**
 * Читает тело с жёстким лимитом байт и deadline. Возвращает результат, а не
 * бросает; при отказе потребитель не вызывает upstream. После отказа чтение
 * переводится в drain, чтобы сокет не завис на необработанных данных.
 */
export function readBoundedJson(req, {
  limit = DEFAULT_WRITE_BODY_LIMIT,
  timeoutMs = DEFAULT_WRITE_BODY_TIMEOUT_MS,
} = {}) {
  return new Promise(resolve => {
    let settled = false
    let bytes = 0
    const chunks = []
    let timer
    const cleanup = () => {
      clearTimeout(timer)
      req.removeListener('data', onData)
      req.removeListener('end', onEnd)
      req.removeListener('error', onError)
      req.removeListener('aborted', onAborted)
    }
    const finish = result => {
      if (settled) return
      settled = true
      cleanup()
      if (result.ok || result.status !== 400) {
        // Отбрасываем остаток тела без накопления в памяти.
        req.on('data', () => {})
        req.resume?.()
      }
      resolve(result)
    }
    const fail = (status, error) => finish({ ok: false, status, error })
    const onData = chunk => {
      bytes += chunk.length
      if (bytes > limit) {
        req.pause?.()
        fail(413, 'тело запроса превышает лимит')
        return
      }
      chunks.push(chunk)
    }
    const onEnd = () => {
      if (bytes === 0) {
        fail(400, 'тело запроса обязательно')
        return
      }
      try {
        const value = JSON.parse(Buffer.concat(chunks).toString('utf8'))
        finish({ ok: true, value })
      } catch {
        fail(400, 'некорректный JSON')
      }
    }
    const onError = () => fail(400, 'ошибка чтения тела')
    const onAborted = () => fail(400, 'запрос прерван')
    req.on('data', onData)
    req.on('end', onEnd)
    req.on('error', onError)
    req.on('aborted', onAborted)
    timer = setTimeout(() => {
      req.pause?.()
      fail(408, 'истёк deadline чтения тела')
    }, timeoutMs)
  })
}
