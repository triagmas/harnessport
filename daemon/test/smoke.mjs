// Этап 2, проверка без браузера: 401/403, cookie, точный Origin, ленивый спавн,
// версия при старте и гейтвейный ключ (чужой Bearer не доходит до апстрима).
import { spawn } from 'node:child_process'
import { createServer } from 'node:http'
import { request } from 'node:http'
import { connect } from 'node:net'
import { readFileSync, readdirSync, rmSync, statSync, writeFileSync, mkdirSync, chmodSync, mkdtempSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { join, dirname } from 'node:path'
import { tmpdir } from 'node:os'

const here = dirname(fileURLToPath(import.meta.url))
const PORT = Number(process.env.SMOKE_PORT ?? 41801)
const MOCK_PORT = PORT + 1
// Уникальный корень на прогон: параллельные тесты не делят пути и токены.
const ROOT = mkdtempSync(join(tmpdir(), 'dsh-wsl-stage2-'))
const STATE = join(ROOT, 'state')
const FAKE_BIN = join(ROOT, 'fake-bin')
const UNKNOWN_STATE = join(ROOT, 'unknown-state')
const ORIGIN = `http://127.0.0.1:${PORT}`
const results = []
let daemon
let mock
let unknown
const cleanup = () => {
  try { unknown?.kill('SIGTERM') } catch {}
  try { daemon?.kill('SIGTERM') } catch {}
  try { mock?.close() } catch {}
  try { rmSync(ROOT, { recursive: true, force: true }) } catch {}
}
process.on('exit', cleanup)
const check = (name, ok, detail = '') => {
  results.push(ok)
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${detail ? ' — ' + detail : ''}`)
}
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms))

function findDsh() {
  // Только дети нашего демона: иначе чужой UI-демон даёт ложное «dsh уже есть».
  if (!daemon?.pid) return null
  for (const pid of readdirSync('/proc')) {
    if (!/^\d+$/.test(pid)) continue
    try {
      const stat = readFileSync(`/proc/${pid}/stat`, 'utf8')
      const ppid = Number(stat.slice(stat.lastIndexOf(')') + 2).split(' ')[1])
      if (ppid !== daemon.pid) continue
      const cmd = readFileSync(`/proc/${pid}/cmdline`, 'utf8').replace(/\0/g, ' ')
      if (cmd.includes('--profile dsh-wsl')) return Number(pid)
    } catch {}
  }
  return null
}

function childEnv(pid) {
  const raw = readFileSync(`/proc/${pid}/environ`, 'utf8')
  return Object.fromEntries(raw.split('\0').filter(Boolean).map(pair => {
    const at = pair.indexOf('=')
    return [pair.slice(0, at), pair.slice(at + 1)]
  }))
}

function sendFrame(socket, text) {
  const payload = Buffer.from(text)
  const mask = Buffer.from([1, 2, 3, 4])
  const masked = Buffer.from(payload.map((byte, i) => byte ^ mask[i % 4]))
  const head = payload.length < 126
    ? Buffer.from([0x81, 0x80 | payload.length])
    : Buffer.from([0x81, 0x80 | 126, payload.length >> 8, payload.length & 0xff])
  socket.write(Buffer.concat([head, mask, masked]))
}

function call(method, path, body, headers = {}) {
  return callOn(PORT, method, path, body, headers)
}

function callOn(port, method, path, body, headers = {}) {
  return new Promise((resolve, reject) => {
    const req = request({ host: '127.0.0.1', port, path, method, headers }, res => {
      let text = ''
      res.on('data', chunk => { text += chunk })
      res.on('end', () => resolve({ status: res.statusCode, headers: res.headers, body: text }))
    })
    req.on('error', reject)
    if (body !== undefined) req.write(body)
    req.end()
  })
}

function ws(headers, keep = false) {
  return wsOn(PORT, headers, keep)
}

function wsOn(port, headers, keep = false) {
  return new Promise(resolve => {
    const socket = connect(port, '127.0.0.1')
    let buffer = Buffer.alloc(0)
    let upgraded = false
    let frames = ''
    socket.on('data', chunk => {
      buffer = Buffer.concat([buffer, chunk])
      if (!upgraded) {
        const end = buffer.indexOf('\r\n\r\n')
        if (end < 0) return
        const head = buffer.subarray(0, end).toString('latin1')
        buffer = buffer.subarray(end + 4)
        upgraded = head.startsWith('HTTP/1.1 101')
        if (!upgraded) { resolve({ status: head.split('\r\n')[0], socket, frames: '' }); socket.destroy(); return }
        if (buffer.length) frames += buffer.toString('latin1')
        resolve({ status: head.split('\r\n')[0], socket, get frames() { return frames } })
        if (!keep) socket.destroy()
      } else {
        frames += chunk.toString('latin1')
      }
    })
    socket.on('error', () => resolve({ status: 'socket error', socket, frames: '' }))
    socket.write([
      'GET / HTTP/1.1', `Host: 127.0.0.1:${port}`, 'Upgrade: websocket',
      'Connection: Upgrade', 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==',
      'Sec-WebSocket-Version: 13', ...headers, '', '',
    ].join('\r\n'))
  })
}

// --- проверка версии: подставной dsh 9.9.9 должен дать громкий отказ ---
mkdirSync(FAKE_BIN, { recursive: true })
writeFileSync(join(FAKE_BIN, 'dsh'), '#!/bin/sh\necho 9.9.9\n')
chmodSync(join(FAKE_BIN, 'dsh'), 0o755)
const fake = spawn(process.execPath, [join(here, '..', 'src', 'server.mjs')], {
  env: { ...process.env, PATH: `${FAKE_BIN}:${process.env.PATH}`, HARNESSPORT_PORT: String(PORT + 2) },
  stdio: ['ignore', 'pipe', 'pipe'],
})
let fakeOut = ''
fake.stdout.on('data', chunk => { fakeOut += chunk })
fake.stderr.on('data', chunk => { fakeOut += chunk })
const fakeCode = await new Promise(resolve => fake.on('exit', resolve))
check('несовпадение версии → отказ', fakeCode === 1 && /FATAL/.test(fakeOut), fakeOut.trim().split('\n').at(-1))

// --- мок апстрима: считает попадания и запоминает Authorization ---
let mockHits = 0
let mockAuth = ''
mock = createServer((req, res) => {
  mockHits++
  mockAuth = req.headers.authorization ?? ''
  req.resume()
  req.on('end', () => {
    res.writeHead(200, { 'content-type': 'text/event-stream' })
    res.end('data: {"id":"mock","choices":[{"index":0,"delta":{"content":"mock-ok"},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n')
  })
})
await new Promise(resolve => mock.listen(MOCK_PORT, '127.0.0.1', resolve))

daemon = spawn(process.execPath, [join(here, '..', 'src', 'server.mjs')], {
  env: {
    ...process.env, HARNESSPORT_PORT: String(PORT), HARNESSPORT_HOME: STATE,
    HARNESSPORT_PROVIDER: 'dsh-wsl-gw', HARNESSPORT_MODEL: 'dsh-wsl-test', HARNESSPORT_MODELS: 'dsh-wsl-test',
    HARNESSPORT_UPSTREAM_BASE: `http://127.0.0.1:${MOCK_PORT}/v1`,
    HARNESSPORT_UPSTREAM_KEY: 'mock-real-key',
  },
  stdio: ['ignore', 'pipe', 'pipe'],
})
let logs = ''
daemon.stdout.on('data', chunk => { logs += chunk })
daemon.stderr.on('data', chunk => { logs += chunk })
for (let i = 0; i < 100 && !logs.includes('listening'); i++) await sleep(50)
if (!logs.includes('listening')) { console.log('FAIL daemon did not start\n' + logs); process.exit(1) }

const token = readFileSync(join(STATE, 'token'), 'utf8').trim()
check('токен лежит с режимом 0600', (statSync(join(STATE, 'token')).mode & 0o777) === 0o600)
check('GET / без токена → 401', (await call('GET', '/')).status === 401)
check('GET /?token=wrong → 401', (await call('GET', `/?token=${'0'.repeat(64)}`)).status === 401)
const ok = await call('GET', `/?token=${token}`)
check('GET /?token=right → 302 + cookie', ok.status === 302
  && String(ok.headers['set-cookie'] ?? '').includes('HttpOnly')
  && String(ok.headers['set-cookie'] ?? '').includes('SameSite=Strict'))

// --- гейтвей: чужой или отсутствующий Bearer не должен дойти до апстрима ---
const post = (auth) => call('POST', '/v1/chat/completions', '{"model":"x","messages":[]}',
  auth === undefined ? { 'content-type': 'application/json' } : { 'content-type': 'application/json', authorization: auth })
check('POST /v1 без Authorization → 401', (await post(undefined)).status === 401)
check('POST /v1 с неверным Bearer → 401', (await post('Bearer wrong-key')).status === 401)
check('мок апстрима не тронут чужими ключами', mockHits === 0, `hits=${mockHits}`)

check('до auth процесса dsh нет', findDsh() === null)
const noCookie = await ws([`Origin: ${ORIGIN}`])
check('WS без cookie → 401', noCookie.status.includes('401'))
const badOrigin = await ws(['Origin: http://evil.example', `Cookie: harnessport_token=${token}`])
check('WS чужой Origin → 403', badOrigin.status.includes('403'))
const crossSite = await ws([`Origin: ${ORIGIN}`, `Cookie: harnessport_token=${token}`, 'Sec-Fetch-Site: cross-site'])
check('WS sec-fetch-site cross-site → 403', crossSite.status.includes('403'))

const good = await ws([`Origin: ${ORIGIN}`, `Cookie: harnessport_token=${token}`], true)
check('WS верный Origin+cookie → 101', good.status.includes('101'))
for (let i = 0; i < 200 && !good.frames.includes('"type":"ready"'); i++) await sleep(50)
check('после auth пришёл ready', good.frames.includes('"type":"ready"'), good.frames.slice(0, 120))
const dshPid = findDsh()
check('после auth процесс dsh есть', dshPid !== null)

const gatewayKey = dshPid ? childEnv(dshPid).HARNESSPORT_GW_KEY : ''
check('ребёнок получил per-run ключ', typeof gatewayKey === 'string' && gatewayKey.length === 64)
const withKey = await post(`Bearer ${gatewayKey}`)
check('верный Bearer гейтвея → 200', withKey.status === 200)
check('мок апстрима получил запрос', mockHits === 1, `hits=${mockHits}`)
check('апстриму ушёл серверный токен, не клиентский', mockAuth === 'Bearer mock-real-key', mockAuth)
check('SSE проброшен', withKey.body.includes('mock-ok'))

good.socket.destroy()
daemon.kill('SIGTERM')
mock.close()
await sleep(700)
check('после SIGTERM процесс dsh снят', findDsh() === null)

// --- явный UNKNOWN_MODEL: демон с несуществующей моделью ---
const unknownPort = PORT + 4
unknown = spawn(process.execPath, [join(here, '..', 'src', 'server.mjs')], {
  env: { ...process.env, HARNESSPORT_PORT: String(unknownPort), HARNESSPORT_HOME: UNKNOWN_STATE, HARNESSPORT_PROVIDER: 'dsh-wsl-gw', HARNESSPORT_MODEL: 'no-such-model' },
  stdio: ['ignore', 'pipe', 'pipe'],
})
let unknownLogs = ''
unknown.stdout.on('data', chunk => { unknownLogs += chunk })
unknown.stderr.on('data', chunk => { unknownLogs += chunk })
for (let i = 0; i < 100 && !unknownLogs.includes('listening'); i++) await sleep(50)
const unknownToken = readFileSync(join(UNKNOWN_STATE, 'token'), 'utf8').trim()
const authUnknown = await callOn(unknownPort, 'GET', `/?token=${unknownToken}`)
const cookieUnknown = String(authUnknown.headers['set-cookie']).split(';')[0]
const unknownClient = await wsOn(unknownPort, [
  `Origin: http://127.0.0.1:${unknownPort}`, `Cookie: ${cookieUnknown}`,
], true)
for (let i = 0; i < 200 && !/"type":"(error|ready)"/.test(unknownClient.frames); i++) await sleep(50)
if (!unknownClient.frames.includes('"type":"error"')) {
  sendFrame(unknownClient.socket, JSON.stringify({ type: 'prompt', text: 'x' }))
  for (let i = 0; i < 200 && !unknownClient.frames.includes('"code":"UNKNOWN_MODEL"'); i++) await sleep(50)
}
check('UNKNOWN_MODEL показан явно', unknownClient.frames.includes('"code":"UNKNOWN_MODEL"'), unknownClient.frames.slice(0, 200))
unknownClient.socket.destroy()
unknown.kill('SIGTERM')

const passed = results.every(Boolean)
console.log(`\n${passed ? 'STAGE2 OK' : 'STAGE2 FAILED'} (${results.filter(Boolean).length}/${results.length})`)
if (!passed) console.log('\n--- daemon log ---\n' + logs)
process.exit(passed ? 0 : 1)
