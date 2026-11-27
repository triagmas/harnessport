// Тонкий прокси к апстриму OpenAI Chat Completions: подстановка токена,
// SSE пробросом, тело не переписывается.
import { existsSync, readFileSync, statSync } from 'node:fs'
import { join } from 'node:path'
import { env } from './env.mjs'

/**
 * Ключ апстрима берётся только локально: env или файл 0600.
 * В чат/репозиторий он не попадает; чужой режим файла — отказ.
 * @param stateDir - каталог состояния демона (там файл по умолчанию).
 * @returns ключ или '' если не настроен.
 */
export function loadUpstreamKey(stateDir) {
  const fromEnv = env('UPSTREAM_KEY')
  if (fromEnv) return fromEnv
  const file = env('UPSTREAM_KEY_FILE', join(stateDir, 'upstream.key'))
  if (!existsSync(file)) return ''
  const mode = statSync(file).mode & 0o777
  if ((mode & 0o077) !== 0) {
    throw new Error(`файл ключа апстрима ${file}: права ${mode.toString(8)}, нужен 0600`)
  }
  return readFileSync(file, 'utf8').trim()
}

export function createUpstream({ base, apiKey }) {
  return async function upstream(req, res) {
    if (!base || !apiKey) {
      res.writeHead(503, { 'content-type': 'application/json' })
      res.end(JSON.stringify({ error: 'upstream not configured' }))
      return
    }
    try {
      // Профиль смотрит на демон как /v1/chat/completions; у апстрима уже есть /v1.
      const path = req.url.replace(/^\/v1/, '')
      const upstreamRes = await fetch(base.replace(/\/$/, '') + path, {
        method: req.method,
        headers: {
          'content-type': req.headers['content-type'] ?? 'application/json',
          accept: req.headers.accept ?? 'text/event-stream',
          authorization: `Bearer ${apiKey}`,
        },
        body: req.method === 'GET' ? undefined : req,
        duplex: 'half',
      })
      res.writeHead(upstreamRes.status, {
        'content-type': upstreamRes.headers.get('content-type') ?? 'text/event-stream',
        'cache-control': 'no-cache',
      })
      if (!upstreamRes.body) { res.end(); return }
      for await (const chunk of upstreamRes.body) res.write(chunk)
      res.end()
    } catch (error) {
      res.writeHead(502, { 'content-type': 'application/json' })
      res.end(JSON.stringify({ error: String(error?.message ?? error) }))
    }
  }
}
