// Этап 3, проверка маппинга §6.2 без браузера: text, thinking, tool_call,
// approval_request → answer, tool_result, final. Мок апстрима даёт два шага.
import { spawn } from 'node:child_process'
import { createServer, request } from 'node:http'
import { connect } from 'node:net'
import { readFileSync, readdirSync, rmSync, existsSync, mkdirSync, symlinkSync, mkdtempSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { join, dirname } from 'node:path'
import { tmpdir, homedir } from 'node:os'

const here = dirname(fileURLToPath(import.meta.url))
// Порт обязан совпадать с baseURL профиля dsh-wsl (41800).
const PORT = Number(process.env.EVENTS_PORT ?? 41800)
const MOCK_PORT = Number(process.env.EVENTS_MOCK_PORT ?? 41804)
// Уникальный корень на прогон: параллельные тесты не делят пути и токены.
const ROOT = mkdtempSync(join(tmpdir(), 'dsh-wsl-stage3-'))
const STATE = join(ROOT, 'state')
const ORIGIN = `http://127.0.0.1:${PORT}`
// Изолированный DSH_HOME: сессии теста не смешиваются с чужими в ~/.dsh/sessions.
const REAL_HOME = join(homedir(), '.dsh')
const TEST_HOME = join(ROOT, 'home')
const results = []
let daemon
let mock
const cleanup = () => {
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

const sse = chunk => 'data: ' + JSON.stringify(chunk) + '\n\n'
let upstreamCalls = 0
function mockUpstream(req, res) {
  upstreamCalls++
  req.resume()
  req.on('end', () => {
    res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' })
    if (upstreamCalls === 1) {
      const base = { id: 'mock-1', object: 'chat.completion.chunk', created: 1, model: 'mock' }
      res.write(sse({ ...base, choices: [{ index: 0, delta: { role: 'assistant', reasoning_content: 'думаю' }, finish_reason: null }] }))
      res.write(sse({ ...base, choices: [{ index: 0, delta: { content: 'текст' }, finish_reason: null }] }))
      res.write(sse({ ...base, choices: [{ index: 0, delta: { tool_calls: [{ index: 0, id: 'call_1', type: 'function', function: { name: 'bash', arguments: JSON.stringify({ command: 'touch /tmp/dsh-wsl-approval-probe', description: 'approval probe', sandbox_permissions: 'danger-full-access', justification: 'проверка approval-канала' }) } }] }, finish_reason: null }] }))
      res.write(sse({ ...base, choices: [{ index: 0, delta: {}, finish_reason: 'tool_calls' }] }))
    } else {
      const base = { id: 'mock-2', object: 'chat.completion.chunk', created: 2, model: 'mock' }
      res.write(sse({ ...base, choices: [{ index: 0, delta: { role: 'assistant', content: 'готово' }, finish_reason: null }] }))
      res.write(sse({ ...base, choices: [{ index: 0, delta: {}, finish_reason: 'stop' }] }))
    }
    res.end('data: [DONE]\n\n')
  })
}

function httpGet(path) {
  return new Promise((resolve, reject) => {
    const req = request({ host: '127.0.0.1', port: PORT, path, method: 'GET' }, res => {
      let body = ''
      res.on('data', chunk => { body += chunk })
      res.on('end', () => resolve({ status: res.statusCode, headers: res.headers, body }))
    })
    req.on('error', reject)
    req.end()
  })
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

function parseFrames(buffer) {
  const messages = []
  let offset = 0
  while (buffer.length - offset >= 2) {
    const second = buffer[offset + 1]
    let length = second & 0x7f
    let header = 2
    if (length === 126) {
      if (buffer.length - offset < 4) break
      length = buffer.readUInt16BE(offset + 2)
      header = 4
    } else if (length === 127) {
      if (buffer.length - offset < 10) break
      length = Number(buffer.readBigUInt64BE(offset + 2))
      header = 10
    }
    const masked = (second & 0x80) !== 0
    const maskLength = masked ? 4 : 0
    if (buffer.length - offset < header + maskLength + length) break
    let payload = buffer.subarray(offset + header + maskLength, offset + header + maskLength + length)
    if (masked) {
      const mask = buffer.subarray(offset + header, offset + header + 4)
      payload = Buffer.from(payload.map((byte, i) => byte ^ mask[i % 4]))
    }
    if ((buffer[offset] & 0x0f) === 1) messages.push(payload.toString('utf8'))
    offset += header + maskLength + length
  }
  return { messages, rest: buffer.subarray(offset) }
}

function ws(headers) {
  return new Promise(resolve => {
    const socket = connect(PORT, '127.0.0.1')
    const messages = []
    let buffer = Buffer.alloc(0)
    let upgraded = false
    socket.on('data', chunk => {
      buffer = Buffer.concat([buffer, chunk])
      if (!upgraded) {
        const end = buffer.indexOf('\r\n\r\n')
        if (end < 0) return
        upgraded = buffer.subarray(0, end).toString('latin1').startsWith('HTTP/1.1 101')
        buffer = buffer.subarray(end + 4)
        resolve({ socket, messages })
      }
      const { messages: frames, rest } = parseFrames(buffer)
      buffer = rest
      for (const frame of frames) {
        try { messages.push(JSON.parse(frame)) } catch {}
      }
    })
    socket.on('error', () => resolve({ socket, messages }))
    socket.write([
      'GET / HTTP/1.1', `Host: 127.0.0.1:${PORT}`, 'Upgrade: websocket',
      'Connection: Upgrade', 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==',
      'Sec-WebSocket-Version: 13', ...headers, '', '',
    ].join('\r\n'))
  })
}

rmSync(STATE, { recursive: true, force: true })
mkdirSync(TEST_HOME, { recursive: true })
symlinkSync(join(REAL_HOME, 'profiles'), join(TEST_HOME, 'profiles'))
for (const file of ['AGENTS.md', '.credentials.yaml']) {
  if (existsSync(join(REAL_HOME, file))) symlinkSync(join(REAL_HOME, file), join(TEST_HOME, file))
}
mock = createServer(mockUpstream)
await new Promise(resolve => mock.listen(MOCK_PORT, '127.0.0.1', resolve))
daemon = spawn(process.execPath, [join(here, '..', 'src', 'server.mjs')], {
  env: {
    ...process.env, HARNESSPORT_PORT: String(PORT), HARNESSPORT_HOME: STATE,
    DSH_HOME: TEST_HOME,
    HARNESSPORT_UPSTREAM_BASE: `http://127.0.0.1:${MOCK_PORT}/v1`,
    HARNESSPORT_UPSTREAM_KEY: 'mock-real-key',
    HARNESSPORT_PROVIDER: 'dsh-wsl-gw',
    HARNESSPORT_MODEL: 'dsh-wsl-test',
    HARNESSPORT_MODELS: 'dsh-wsl-test',
    HARNESSPORT_DEBUG: '1',
  },
  stdio: ['ignore', 'pipe', 'pipe'],
})
let logs = ''
daemon.stdout.on('data', chunk => { logs += chunk })
daemon.stderr.on('data', chunk => { logs += chunk })
for (let i = 0; i < 100 && !logs.includes('listening'); i++) await sleep(50)
const token = readFileSync(join(STATE, 'token'), 'utf8').trim()
const auth = await httpGet(`/?token=${token}`)
const cookie = String(auth.headers['set-cookie']).split(';')[0]

const client = await ws([`Origin: ${ORIGIN}`, `Cookie: ${cookie}`])
const seen = () => client.messages.map(m => m.type)
const waitFor = async (predicate, timeout = 90_000) => {
  const started = Date.now()
  while (Date.now() - started < timeout) {
    const found = client.messages.find(predicate)
    if (found) return found
    await sleep(50)
  }
  return undefined
}
await waitFor(m => m.type === 'ready')
const sessionMessage = client.messages.find(m => m.type === 'session')
client.messages.length = 0
sendFrame(client.socket, JSON.stringify({ type: 'prompt', text: 'проверка этапа 3' }))

let approval = null
for (let i = 0; i < 1800 && !client.messages.some(m => m.type === 'final'); i++) {
  const request = client.messages.find(m => m.type === 'approval_request')
  if (request && !approval) {
    approval = request
    sendFrame(client.socket, JSON.stringify({ type: 'answer', approvalId: request.id, outcome: 'rejected' }))
  }
  await sleep(50)
}

const types = new Set(seen())
check('session выдан до prompt', Boolean(sessionMessage?.sessionId), sessionMessage?.sessionId)
check('text получен', types.has('text'), client.messages.find(m => m.type === 'text')?.text)
check('thinking получен', types.has('thinking'), client.messages.find(m => m.type === 'thinking')?.text)
check('tool_call получен', types.has('tool_call'), client.messages.find(m => m.type === 'tool_call')?.name)
check('approval_request получен', types.has('approval_request'), approval?.toolName)
check('tool_result получен', types.has('tool_result'), client.messages.find(m => m.type === 'tool_result')?.isError)
check('final получен', types.has('final'), client.messages.find(m => m.type === 'final')?.reason)
check('два запроса к апстриму', upstreamCalls === 2, `calls=${upstreamCalls}`)

client.socket.destroy()
daemon.kill('SIGTERM')
mock.close()
await sleep(700)

function sessionDir(id) {
  const root = join(TEST_HOME, 'sessions')
  if (!existsSync(root)) return null
  if (existsSync(join(root, id))) return join(root, id)
  for (const name of readdirSync(root)) {
    if (existsSync(join(root, name, id))) return join(root, name, id)
  }
  return null
}
const isolated = sessionDir(sessionMessage.sessionId)
check('сессия ушла в изолированный DSH_HOME', Boolean(isolated), isolated ?? 'не найдена')

const passed = results.every(Boolean)
console.log(`\n${passed ? 'STAGE3 OK' : 'STAGE3 FAILED'} (${results.filter(Boolean).length}/${results.length})`)
if (!passed) {
  console.log('\n--- messages ---\n' + client.messages.map(m => JSON.stringify(m)).join('\n'))
  console.log('\n--- daemon log ---\n' + logs)
}
process.exit(passed ? 0 : 1)
