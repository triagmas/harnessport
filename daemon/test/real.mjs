// Реальный прогон без мока: dsh-wsl использует аккаунт DeepSeek из ~/.dsh.
// Требует сохранённый грант (dsh web уже авторизован). Токены не читает и не печатает.
import { spawn } from 'node:child_process'
import { request } from 'node:http'
import { connect } from 'node:net'
import { readFileSync, mkdtempSync, rmSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { join, dirname } from 'node:path'
import { tmpdir } from 'node:os'

const here = dirname(fileURLToPath(import.meta.url))
const PORT = Number(process.env.REAL_PORT ?? 41800)
const STATE = mkdtempSync(join(tmpdir(), 'dsh-wsl-real-'))
const results = []
const check = (name, ok, detail = '') => {
  results.push(ok)
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${detail ? ' — ' + detail : ''}`)
}
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms))

function httpGet(url) {
  return new Promise((resolve, reject) => {
    const req = request(url, { method: 'GET' }, res => {
      let body = ''
      res.on('data', chunk => { body += chunk })
      res.on('end', () => resolve({ status: res.statusCode, headers: res.headers, body }))
    })
    req.on('error', reject)
    req.end()
  })
}

function connectWs(headers) {
  return new Promise(resolve => {
    const socket = connect(PORT, '127.0.0.1')
    let buffer = Buffer.alloc(0)
    let upgraded = false
    let frames = Buffer.alloc(0)
    socket.on('data', chunk => {
      buffer = Buffer.concat([buffer, chunk])
      if (!upgraded) {
        const end = buffer.indexOf('\r\n\r\n')
        if (end < 0) return
        const head = buffer.subarray(0, end).toString('latin1')
        buffer = buffer.subarray(end + 4)
        upgraded = head.startsWith('HTTP/1.1 101')
        if (!upgraded) { resolve({ status: head.split('\r\n')[0], socket, messages: [] }); socket.destroy(); return }
        resolve({ status: head.split('\r\n')[0], socket, get messages() { return parseFrames(frames) } })
      } else {
        frames = Buffer.concat([frames, chunk])
      }
    })
    socket.on('error', () => resolve({ status: 'socket error', socket, messages: [] }))
    socket.write([
      'GET / HTTP/1.1', `Host: 127.0.0.1:${PORT}`, 'Upgrade: websocket',
      'Connection: Upgrade', 'Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==',
      'Sec-WebSocket-Version: 13', ...headers, '', '',
    ].join('\r\n'))
  })
}

function parseFrames(buffer) {
  const out = []
  let offset = 0
  while (offset + 2 <= buffer.length) {
    const second = buffer[offset + 1]
    let length = second & 0x7f
    let head = 2
    if (length === 126) { length = buffer.readUInt16BE(offset + 2); head = 4 }
    else if (length === 127) { length = Number(buffer.readBigUInt64BE(offset + 2)); head = 10 }
    if (offset + head + length > buffer.length) break
    const payload = buffer.subarray(offset + head, offset + head + length)
    if ((second & 0x80) === 0) {
      try { out.push(JSON.parse(payload.toString('utf8'))) } catch {}
    }
    offset += head + length
  }
  return out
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

// Боевые значения по умолчанию: provider cliproxy, model gpt-6.2-sol.
const PROVIDER = process.env.HARNESSPORT_PROVIDER ?? 'commandcode'
const MODEL = process.env.HARNESSPORT_MODEL ?? 'deepseek/deepseek-v4.1-flash'
if (PROVIDER === 'commandcode' && !process.env.COMMANDCODE_API_KEY) {
  console.log('REAL SKIP: COMMANDCODE_API_KEY не задан в окружении — реальный вызов невозможен.')
  console.log('Запусти там, где ключ экспортирован (в чат ключ не передавай).')
  process.exit(0)
}

const daemon = spawn(process.execPath, [join(here, '..', 'src', 'server.mjs')], {
  env: {
    ...process.env, HARNESSPORT_PORT: String(PORT), HARNESSPORT_HOME: STATE,
    HARNESSPORT_PROVIDER: PROVIDER, HARNESSPORT_MODEL: MODEL, HARNESSPORT_MODELS: MODEL,
  },
  stdio: ['ignore', 'pipe', 'pipe'],
})
let logs = ''
daemon.stdout.on('data', chunk => { logs += chunk })
daemon.stderr.on('data', chunk => { logs += chunk })
process.on('exit', () => {
  try { daemon.kill('SIGTERM') } catch {}
  try { rmSync(STATE, { recursive: true, force: true }) } catch {}
})

for (let i = 0; i < 100 && !logs.includes('listening'); i++) await sleep(100)
check('демон поднялся', logs.includes('listening'))
const token = readFileSync(join(STATE, 'token'), 'utf8').trim()
const auth = await httpGet(`http://127.0.0.1:${PORT}/?token=${token}`)
const cookie = String(auth.headers['set-cookie']).split(';')[0]
const client = await connectWs([
  `Origin: http://127.0.0.1:${PORT}`, `Cookie: ${cookie}`,
])
let messages = []
for (let i = 0; i < 200; i++) {
  messages = client.messages
  if (messages.some(m => m.type === 'ready' || m.type === 'error')) break
  await sleep(100)
}
check('initialize прошёл', messages.some(m => m.type === 'ready'), messages.find(m => m.type === 'error')?.message)

sendFrame(client.socket, JSON.stringify({ type: 'prompt', text: 'Ответь одним словом: пинг.' }))
let text = ''
for (let i = 0; i < 600; i++) {
  messages = client.messages
  text = messages.filter(m => m.type === 'text').map(m => m.text).join('')
  if (messages.some(m => m.type === 'final')) break
  await sleep(100)
}
const final = messages.find(m => m.type === 'final')
check('ответ модели получен', text.trim().length > 0, text.slice(0, 120))
check('ход завершён', final?.reason === 'completed', final?.reason)

client.socket.destroy()
daemon.kill('SIGTERM')
await sleep(500)

const passed = results.every(Boolean)
console.log(`\n${passed ? 'REAL OK' : 'REAL FAILED'} (${results.filter(Boolean).length}/${results.length})`)
if (!passed) { console.log('\n--- messages ---'); for (const m of messages) console.log(m.type, JSON.stringify(m).slice(0, 300)); console.log('\n--- daemon log ---\n' + logs) }
process.exit(passed ? 0 : 1)
