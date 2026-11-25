// Проверка клиента web-профиля: токен, штатный вход, unary HTTP RPC и mux-стримы.
// Сервер и клиент — стандартный ws; mux отклоняет unary-метод, как живой DSH.
import { createServer } from 'node:http'
import { mkdtempSync, writeFileSync, chmodSync, rmSync } from 'node:fs'
import { join, dirname } from 'node:path'
import { tmpdir } from 'node:os'
import { fileURLToPath } from 'node:url'
import { loadWebToken, webLogin, openMux, webRpc, resolveWs } from '../src/web.mjs'

const here = dirname(fileURLToPath(import.meta.url))
const ROOT = mkdtempSync(join(tmpdir(), 'dsh-wsl-web-'))
const results = []
const check = (name, ok, detail = '') => {
  results.push(ok)
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${detail ? ' — ' + detail : ''}`)
}
process.on('exit', () => { try { rmSync(ROOT, { recursive: true, force: true }) } catch {} })

delete process.env.DSH_WEB_TOKEN
delete process.env.DSH_WEB_TOKEN_FILE

let missing = false
try { loadWebToken(ROOT) } catch { missing = true }
check('нет токена → отказ', missing)

const file = join(ROOT, 'web-token')
writeFileSync(file, 'file-token\n', { mode: 0o600 })
check('файл 0600 читается', loadWebToken(ROOT) === 'file-token')

chmodSync(file, 0o644)
let refused = false
try { loadWebToken(ROOT) } catch (error) { refused = /0600/.test(error.message) }
check('права 0644 → отказ', refused)

process.env.DSH_WEB_TOKEN = 'env-token'
check('env важнее файла', loadWebToken(ROOT) === 'env-token')
delete process.env.DSH_WEB_TOKEN

const { WebSocketServer } = resolveWs()
let seenEnvelope = null
const server = createServer((req, res) => {
  if (req.url.startsWith('/?token=good')) {
    res.writeHead(303, { location: '/', 'set-cookie': 'dsh=abc; HttpOnly; SameSite=Strict' })
    res.end()
    return
  }
  if (req.method === 'POST' && req.url.startsWith('/api/')) {
    let body = ''
    req.on('data', chunk => { body += chunk })
    req.on('end', () => {
      let message
      try { message = JSON.parse(body) } catch { message = null }
      if (req.url === '/api/session/list') seenEnvelope = message
      const rpcId = message?.rpcId
      const valid = message?.type === 'client-request'
        && typeof rpcId === 'string'
        && message.payload?.args?._request !== undefined
      const reply = {
        '/api/session/list': valid
          ? { type: 'server-response', rpcId, result: { ok: true, value: { items: [{ sessionId: 's1' }] } } }
          : { type: 'server-response', rpcId: 'x', result: { ok: false, error: { code: 'gateway/bad-request', message: 'bad envelope' } } },
        '/api/bad-type': { type: 'nope', rpcId, result: { ok: true, value: 1 } },
        '/api/bad-rpc': { type: 'server-response', rpcId: 'other', result: { ok: true, value: 1 } },
        '/api/bad-ok': { type: 'server-response', rpcId, result: { value: 1 } },
        '/api/fail': { type: 'server-response', rpcId, result: { ok: false, error: { code: 'probe/fail', message: 'boom' } } },
      }[req.url]
      res.writeHead(reply ? 200 : 404, { 'content-type': 'application/json' })
      res.end(JSON.stringify(reply ?? { error: 'not found' }))
    })
    return
  }
  res.writeHead(401, { 'content-type': 'text/plain' })
  res.end('unauthorized')
})
const wss = new WebSocketServer({ noServer: true })
wss.on('connection', ws => {
  ws.on('message', raw => {
    const message = JSON.parse(String(raw))
    if (message.endpoint === 'session/list') {
      ws.send(JSON.stringify({
        type: 'error', streamId: message.streamId,
        error: { code: 'gateway/bad-request', message: 'unary Remote methods cannot be opened through the stream carrier', details: {} },
      }))
      return
    }
    ws.send(JSON.stringify({ type: 'item', streamId: message.streamId, value: { endpoint: message.endpoint } }))
    ws.send(JSON.stringify({ type: 'end', streamId: message.streamId }))
  })
})
server.on('upgrade', (req, socket, head) => {
  const authorized = String(req.headers.cookie ?? '').includes('dsh=abc')
  if (req.url !== '/api/remote.mux' || !authorized) {
    socket.end('HTTP/1.1 401 Unauthorized\r\n\r\n')
    return
  }
  wss.handleUpgrade(req, socket, head, ws => wss.emit('connection', ws, req))
})

await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
const port = server.address().port
const base = `http://127.0.0.1:${port}`

let bad = false
try { await webLogin(base, 'wrong') } catch { bad = true }
check('неверный токен → отказ входа', bad)

const cookie = await webLogin(base, 'good')
check('вход даёт cookie', cookie === 'dsh=abc', cookie)

const value = await webRpc(base, cookie, 'session/list')
check('unary через HTTP вернул значение', value?.items?.[0]?.sessionId === 's1', JSON.stringify(value))
check('конверт client-request собран верно', seenEnvelope?.payload?.args?._request !== undefined)

for (const [method, pattern] of [
  ['bad-type', /некорректный ответ/],
  ['bad-rpc', /некорректный ответ/],
  ['bad-ok', /некорректный ответ/],
  ['fail', /probe\/fail: boom/],
]) {
  let message = ''
  try { await webRpc(base, cookie, method) } catch (error) { message = error.message }
  check(`${method}: ошибка не проглатывается`, pattern.test(message), message)
}

const mux = await openMux(base, cookie)
let unaryRefused = false
try { await mux.call('session/list', { args: { _request: {} } }) } catch (error) { unaryRefused = /unary/i.test(error.message) }
check('mux отклоняет unary-метод', unaryRefused)

const streamValue = await mux.call('session/follow', { args: { _request: {} } })
check('mux принимает стрим-метод', streamValue.endpoint === 'session/follow', JSON.stringify(streamValue))
mux.close()
server.close()
await new Promise(resolve => setTimeout(resolve, 100))

const passed = results.every(Boolean)
console.log(`\n${passed ? 'WEB-CLIENT OK' : 'WEB-CLIENT FAILED'} (${results.filter(Boolean).length}/${results.length})`)
process.exit(passed ? 0 : 1)
