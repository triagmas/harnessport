// Обрыв стрима против изолированного мока DSH web (без живого 3080).
// Мок отдаёт первый кусок ответа и замолкает: продолжение приходит только на
// новый session/follow, то есть после повторной подписки. Мок сам считает
// запросы session/prompt. Проверяется: повторная подписка, финальный ответ
// ровно один раз, отсутствие второго запроса.
import { createServer } from 'node:http'
import { mkdtempSync, mkdirSync, rmSync, writeFileSync, readFileSync } from 'node:fs'
import { join, dirname } from 'node:path'
import { tmpdir, homedir } from 'node:os'
import { spawn } from 'node:child_process'
import { createRequire } from 'node:module'
import { randomUUID } from 'node:crypto'
import { fileURLToPath } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))
const REPO = join(here, '..', '..')
const ROOT = mkdtempSync(join(tmpdir(), 'harnessport-reconnect-mock-'))
const STATE = join(ROOT, 'state')
const DSH_HOME = join(ROOT, 'dsh-home')
mkdirSync(STATE, { recursive: true })
mkdirSync(DSH_HOME, { recursive: true })

const results = []
const check = (name, ok, detail = '') => {
  results.push(Boolean(ok))
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${detail ? ' — ' + detail : ''}`)
}
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms))

const require = createRequire('/home/triag/.local/lib/node_modules/@deepseek-ai/dsh/package.json')
const { WebSocket, WebSocketServer } = require('ws')
const WS_MODULE = require.resolve('ws')

const MOCK_PORT = Number(process.env.MOCK_PORT ?? (46200 + (process.pid % 200)))
const DAEMON_PORT = Number(process.env.DAEMON_PORT ?? (46400 + (process.pid % 200)))
const WEB_TOKEN = 'mock-web-token-for-reconnect-test-0001'
const SESSION = 'session-mock'

// --- Мок DSH web -----------------------------------------------------------
const counters = { prompts: 0, follows: 0 }
let followSocket = null

const mockServer = createServer((req, res) => {
  const url = new URL(req.url, 'http://127.0.0.1')
  if (req.method === 'GET' && url.pathname === '/') {
    res.writeHead(302, { 'set-cookie': 'dsh_mock=ok; Path=/; HttpOnly', location: '/' })
    res.end()
    return
  }
  let body = ''
  req.on('data', chunk => { body += chunk })
  req.on('end', () => {
    // Демон сверяет rpcId с отправленным: мок обязан его повторить.
    let rpcId = 'x'
    try { rpcId = JSON.parse(body).rpcId ?? 'x' } catch {}
    const rpc = value => {
      res.writeHead(200, { 'content-type': 'application/json' })
      res.end(JSON.stringify({ type: 'server-response', rpcId, result: { ok: true, value } }))
    }
    if (req.method === 'POST' && url.pathname === '/api/session/list') {
      rpc({ items: [{ sessionId: SESSION, title: 'мок-сессия', running: true, cwd: '/tmp' }] })
      return
    }
    if (req.method === 'POST' && url.pathname === '/api/session/prompt') {
      counters.prompts++
      rpc({ accepted: true })
      // Второй запрос в той же подписке: отдельный ход, без новой подписки.
      if (counters.prompts === 2) {
        setTimeout(() => {
          if (!followSocket) return
          const sendItem = value => followSocket.send(JSON.stringify({ type: 'item', streamId: counters.secondStreamId, value }))
          sendItem({ type: 'event', event: { type: 'turn/start', data: {} } })
          sendItem({ type: 'event', event: { type: 'assistant/message', data: { message: { content: [{ type: 'text', text: 'гамма' }] } } } })
          sendItem({ type: 'event', event: { type: 'turn/end', data: {} } })
          // Настоящий поток может закрыться следом: это не новый ход и не
          // повод присылать третий web_end.
          setTimeout(() => {
            if (followSocket?.readyState !== 1) return
            followSocket.send(JSON.stringify({ type: 'end', streamId: counters.secondStreamId }))
          }, 300)
        }, 200)
      }
      return
    }
    res.writeHead(404, { 'content-type': 'text/plain' }).end('not found')
  })
})
const wss = new WebSocketServer({ noServer: true })
mockServer.on('upgrade', (req, socket, head) => {
  if (!new URL(req.url, 'http://127.0.0.1').pathname.startsWith('/api/remote.mux')) {
    socket.destroy()
    return
  }
  wss.handleUpgrade(req, socket, head, ws => wss.emit('connection', ws, req))
})

wss.on('connection', socket => {
  socket.on('message', raw => {
    let message
    try { message = JSON.parse(String(raw)) } catch { return }
    if (message.type !== 'open' || message.endpoint !== 'session/follow') return
    const { streamId } = message
    const item = value => socket.send(JSON.stringify({ type: 'item', streamId, value }))
    counters.follows++
    followSocket = socket
    counters.secondStreamId = streamId
    if (counters.follows === 1) {
      // Первая подписка: состояние, начало потока и одна дельта. Дальше тишина:
      // продолжение придёт только после новой подписки.
      item({ type: 'snapshot', header: { id: SESSION }, records: [] })
      item({ type: 'assistant-stream', frame: { type: 'start' } })
      item({ type: 'assistant-stream', frame: { type: 'delta', chunk: { type: 'text-delta', text: 'альфа' } } })
      return
    }
    // Вторая подписка: остаток ответа и финал.
    item({ type: 'assistant-stream', frame: { type: 'delta', chunk: { type: 'text-delta', text: 'альфа-бета' } } })
    item({ type: 'event', event: { type: 'assistant/message', data: { message: { content: [{ type: 'text', text: 'альфа-бета' }] } } } })
    item({ type: 'event', event: { type: 'turn/end', data: {} } })
    // Поток не закрываем: настоящий session/follow живёт дальше, иначе второй
    // ход в этой же подписке уже некуда присылать.
  })
})

await new Promise(resolve => mockServer.listen(MOCK_PORT, '127.0.0.1', resolve))

// Токен мока в файле 0600: демон читает его как токен web-профиля.
const tokenFile = join(ROOT, 'web-token')
writeFileSync(tokenFile, WEB_TOKEN, { mode: 0o600 })

// --- Подставной dsh для SDK-части ------------------------------------------
// Демон поднимает дочерний dsh на каждый WS; без него он закрывает сокет с
// INITIALIZE_FAILED. Заглушка отвечает на initialize и живёт, ничего не делая.
const fakeBin = join(ROOT, 'bin')
mkdirSync(fakeBin, { recursive: true })
writeFileSync(join(fakeBin, 'dsh'), `#!/usr/bin/env node
// Проверка версии при старте демона вызывает \`dsh --version\` синхронно.
if (process.argv.includes('--version')) {
  process.stdout.write('0.2.2-rc.3\\n')
  process.exit(0)
}
const { createInterface } = require('node:readline')
const rl = createInterface({ input: process.stdin })
rl.on('line', line => {
  let message
  try { message = JSON.parse(line) } catch { return }
  if (message.id === undefined) return
  const result = message.method === 'initialize'
    ? { serverInfo: { name: 'fake-dsh', version: '0.0.1' }, models: ['dsh-wsl-test'] }
    : { ok: true }
  process.stdout.write(JSON.stringify({ id: message.id, result, error: null }) + '\\n')
})
setInterval(() => {}, 1 << 30)
`, { mode: 0o755 })

// --- Наш демон против мока -------------------------------------------------
const daemon = spawn(process.execPath, [join(REPO, 'daemon', 'src', 'server.mjs')], {
  env: {
    ...process.env,
    HARNESSPORT_PORT: String(DAEMON_PORT),
    HARNESSPORT_HOME: STATE,
    DSH_WEB_BASE: `http://127.0.0.1:${MOCK_PORT}`,
    DSH_WEB_TOKEN_FILE: tokenFile,
    DSH_HOME,
    PATH: `${fakeBin}:${process.env.PATH}`,
    // Заглушка dsh в PATH ломает поиск ws через `which dsh` — путь задаём явно.
    DSH_WS_PATH: WS_MODULE,
  },
  stdio: ['ignore', 'pipe', 'pipe'],
})
let daemonLog = ''
daemon.stdout.on('data', chunk => { daemonLog += chunk })
daemon.stderr.on('data', chunk => { daemonLog += chunk })

try {
  for (let i = 0; i < 100; i++) {
    if (daemonLog.includes('listening')) break
    await sleep(100)
  }
  check('демон поднялся', daemonLog.includes('listening'), daemonLog.split('\n').find(line => line.includes('listening')) ?? 'нет')
  const daemonToken = readFileSync(join(STATE, 'token'), 'utf8').trim()

  const login = await fetch(`http://127.0.0.1:${DAEMON_PORT}/?token=${encodeURIComponent(daemonToken)}`, { redirect: 'manual' })
  const cookie = (login.headers.getSetCookie?.() ?? [login.headers.get('set-cookie') ?? ''])
    .map(line => line.split(';')[0]).filter(Boolean).join('; ')
  check('вход в демон', Boolean(cookie), `HTTP ${login.status}`)

  // Коллектор кадров: так же собирает текст, как фронтенд.
  const collect = frames => {
    let draft = ''
    let final = ''
    let ended = false
    for (const frame of frames) {
      if (frame.type === 'assistant-stream' && frame.frame?.chunk?.type === 'text-delta') draft += frame.frame.chunk.text ?? ''
      if (frame.type === 'event' && frame.event?.type === 'assistant/message') {
        final = (frame.event.data?.message?.content ?? []).filter(block => block.type === 'text').map(block => block.text).join('')
      }
      if (frame.type === 'event' && frame.event?.type === 'turn/end') ended = true
    }
    return { draft, final, ended }
  }

  const connectClient = () => {
    const socket = new WebSocket(`ws://127.0.0.1:${DAEMON_PORT}/`, { headers: { cookie, origin: `http://127.0.0.1:${DAEMON_PORT}` } })
    const frames = []
    const errors = []
    const ended = []
    socket.on('message', raw => {
      let message
      try { message = JSON.parse(String(raw)) } catch { return }
      if (message.type === 'web_frame') frames.push(message.frame)
      else if (message.type === 'error') errors.push(message)
      else if (message.type === 'web_end') ended.push(message)
    })
    return new Promise((resolve, reject) => {
      socket.on('open', () => resolve({ socket, frames, errors, ended }))
      socket.on('error', reject)
      setTimeout(() => reject(new Error('ws не открылся')), 10000)
    })
  }

  // 1. Первый клиент: подписка, запрос, первая дельта, затем обрыв сокета.
  const first = await connectClient()
  first.socket.send(JSON.stringify({ type: 'web_watch', sessionId: SESSION }))
  await sleep(300)
  first.socket.send(JSON.stringify({ type: 'web_prompt', sessionId: SESSION, text: 'скажи альфа-бета' }))
  for (let i = 0; i < 100; i++) {
    if (collect(first.frames).draft.length > 0) break
    await sleep(100)
  }
  if (first.errors.length > 0) console.log('DEBUG ошибки клиента:', JSON.stringify(first.errors).slice(0, 200))
  const beforeBreak = collect(first.frames)
  check('до обрыва пришла первая дельта', beforeBreak.draft === 'альфа', beforeBreak.draft)
  // Запрос идёт отдельным HTTP-вызовом и может прийти на миллисекунды позже
  // первой дельты — ждём счётчик, а не проверяем его сразу.
  for (let i = 0; i < 50 && counters.prompts === 0; i++) await sleep(100)
  check('запрос посчитан моком один раз', counters.prompts === 1, String(counters.prompts))
  check('подписок было одна', counters.follows === 1, String(counters.follows))
  first.socket.terminate()

  // 2. Второй клиент: только подписка (без запроса) — стрим должен продолжиться.
  const second = await connectClient()
  second.socket.send(JSON.stringify({ type: 'web_watch', sessionId: SESSION }))
  for (let i = 0; i < 150; i++) {
    const view = collect(second.frames)
    if (view.final && view.ended) break
    await sleep(100)
  }
  const after = collect(second.frames)
  check('после реконнекта пришёл финальный ответ', after.final === 'альфа-бета', after.final || '(пусто)')
  check('ход закрыт', after.ended)
  check('демон прислал web_end на turn/end', second.ended.length === 1, String(second.ended.length))
  check('мок получил вторую подписку', counters.follows === 2, String(counters.follows))
  check('повторного запроса не было', counters.prompts === 1, String(counters.prompts))
  // Так же, как фронтенд: финальный кадр заменяет черновик, поэтому текст
  // должен встречаться в отрисованном ровно один раз.
  const rendered = after.final || after.draft
  check('текст не задвоился', rendered === 'альфа-бета' && (rendered.match(/альфа-бета/g) ?? []).length === 1, rendered)
  const finals = second.frames.filter(frame => frame.type === 'event' && frame.event?.type === 'assistant/message')
  check('финальный кадр один', finals.length === 1, String(finals.length))

  // Второй ход в ТОЙ ЖЕ подписке: web_end обязан прийти снова, без web_watch.
  second.socket.send(JSON.stringify({ type: 'web_prompt', sessionId: SESSION, text: 'второй ход' }))
  for (let i = 0; i < 100; i++) {
    if (second.ended.length >= 2) break
    await sleep(100)
  }
  check('второй ход: web_end пришёл снова', second.ended.length === 2, String(second.ended.length))
  check('второй ход: запросов стало два', counters.prompts === 2, String(counters.prompts))
  check('второй ход: подписок по-прежнему две', counters.follows === 2, String(counters.follows))
  const secondText = collect(second.frames).final
  check('второй ход: пришёл свой текст', secondText === 'гамма', secondText)

  // Транспортный end после второго хода не должен порождать третий web_end.
  await sleep(800)
  check('закрытие потока не дало третьего web_end', second.ended.length === 2, String(second.ended.length))
  second.socket.close()
} finally {
  daemon.kill()
  followSocket?.terminate()
  wss.close()
  mockServer.close()
  await sleep(300)
  for (let attempt = 0; attempt < 5; attempt++) {
    try { rmSync(ROOT, { recursive: true, force: true }); break } catch { await sleep(200) }
  }
}

const passed = results.every(Boolean)
console.log(`\n${passed ? 'RECONNECT-MOCK OK' : 'RECONNECT-MOCK FAILED'} (${results.filter(Boolean).length}/${results.length})`)
process.exit(passed ? 0 : 1)
