// Демо на мок-профиле: поднимает фальшивый web-профиль и демон, отдаёт UI
// с вымышленной сессией. Живые сессии и токены не используются.
// Запуск: node tools/demo-mock.mjs [--port 41860] [--open]
import { spawn } from 'node:child_process'
import { createServer } from 'node:http'
import { mkdtempSync, mkdirSync, symlinkSync, existsSync, writeFileSync, readFileSync } from 'node:fs'
import { join, dirname } from 'node:path'
import { tmpdir, homedir } from 'node:os'
import { fileURLToPath } from 'node:url'
import { resolveWs } from '../daemon/src/web.mjs'

const here = dirname(fileURLToPath(import.meta.url))
const args = process.argv.slice(2)
const getArg = (name, fallback) => {
  const index = args.indexOf(`--${name}`)
  return index >= 0 ? args[index + 1] : fallback
}
const PORT = Number(getArg('port', '41860'))
const WEB_PORT = PORT + 1
const ROOT = mkdtempSync(join(tmpdir(), 'dsh-wsl-demo-'))
const TEST_HOME = join(ROOT, 'home')
const REAL_HOME = join(homedir(), '.dsh')

mkdirSync(TEST_HOME, { recursive: true })
if (existsSync(join(REAL_HOME, 'profiles'))) symlinkSync(join(REAL_HOME, 'profiles'), join(TEST_HOME, 'profiles'))
for (const file of ['AGENTS.md', '.credentials.yaml']) {
  if (existsSync(join(REAL_HOME, file))) symlinkSync(join(REAL_HOME, file), join(TEST_HOME, file))
}

// Путь, понятный Windows: диск /mnt/x → X:\, остальное — через \\wsl$\<дистрибутив>.
function toWindowsPath(path) {
  const drive = path.match(/^\/mnt\/([a-z])\//)
  if (drive) return path.replace(/^\/mnt\/([a-z])\//, `${drive[1].toUpperCase()}:\\`).replace(/\//g, '\\')
  const distro = process.env.WSL_DISTRO_NAME || 'wsl'
  return `\\\\wsl$\\${distro}${path.replace(/\//g, '\\')}`
}

const { WebSocketServer } = resolveWs()
// Активные подписки на сессию: на новый промпт отвечаем в тот же поток.
const streams = new Map()

// Состояние каждой демо-сессии: история переигрывается при новой подписке,
// поэтому переключение между сессиями не смешивает ленты.
const sessions = new Map([
  ['demo-1', {
    title: 'Демо: 7 + 5',
    messages: [
      { role: 'user', text: 'Сколько будет 7 + 5? Ответь только числом.' },
      { role: 'assistant', text: '12' },
    ],
  }],
  ['demo-2', {
    title: 'Демо: второй диалог',
    messages: [
      { role: 'user', text: 'Привет! Это вторая демо-сессия?' },
      { role: 'assistant', text: 'Да, это demo-2: отдельная лента и своя история.' },
    ],
  }],
])
let turn = 0

function push(sessionId, value) {
  const stream = streams.get(sessionId)
  if (!stream) return
  stream.ws.send(JSON.stringify({ type: 'item', streamId: stream.streamId, value }))
}

function framesFor(message) {
  if (message.role === 'user') {
    return [{ type: 'event', event: { type: 'user/message', data: { message: { content: [{ type: 'text', text: message.text }] } } } }]
  }
  return [
    { type: 'assistant-stream', frame: { type: 'start' } },
    { type: 'assistant-stream', frame: { type: 'chunk', chunk: { type: 'text-delta', text: message.text } } },
    { type: 'event', event: { type: 'assistant/message', data: { message: { content: [{ type: 'text', text: message.text }] } } } },
    { type: 'event', event: { type: 'turn/end', data: { reason: { kind: 'completed' } } } },
  ]
}

function sendHistory(sessionId, send) {
  const session = sessions.get(sessionId)
  if (!session) return
  send({ type: 'snapshot', header: { id: sessionId, cwd: '/home/demo/project', createdAt: new Date().toISOString() } })
  send({ type: 'event', event: { type: 'session/title', data: { title: session.title } } })
  for (const message of session.messages) {
    for (const frame of framesFor(message)) send(frame)
  }
}

function answer(sessionId, text) {
  turn++
  const session = sessions.get(sessionId) ?? sessions.get('demo-1')
  const reply = `Демо-ответ ${turn} (${sessionId}): принял «${text}»`
  session.messages.push({ role: 'user', text })
  session.messages.push({ role: 'assistant', text: reply })
  const frames = [
    { type: 'event', event: { type: 'step/start', data: {} } },
    ...framesFor({ role: 'user', text }),
    ...framesFor({ role: 'assistant', text: reply }),
  ]
  frames.forEach((value, index) => setTimeout(() => push(sessionId, value), index * 100))
}

const webMock = createServer((req, res) => {
  if (req.url.startsWith('/?token=demo')) {
    res.writeHead(303, { location: '/?auto=1', 'set-cookie': 'dsh=demo; HttpOnly' })
    res.end()
    return
  }
  if (req.method === 'POST' && req.url === '/api/session/list') {
    let body = ''
    req.on('data', chunk => { body += chunk })
    req.on('end', () => {
      const message = JSON.parse(body)
      res.writeHead(200, { 'content-type': 'application/json' })
      res.end(JSON.stringify({ type: 'server-response', rpcId: message.rpcId, result: { ok: true, value: { items: [
        { sessionId: 'demo-1', title: 'Демо: 7 + 5', running: true },
        { sessionId: 'demo-2', title: 'Демо: второй диалог', running: false },
      ] } } }))
    })
    return
  }
  if (req.method === 'POST' && req.url === '/api/session/prompt') {
    let body = ''
    req.on('data', chunk => { body += chunk })
    req.on('end', () => {
      const message = JSON.parse(body)
      const request = message.payload?.args?.request ?? {}
      const text = (request.content ?? []).filter(block => block.type === 'text').map(block => block.text).join(' ')
      res.writeHead(200, { 'content-type': 'application/json' })
      res.end(JSON.stringify({ type: 'server-response', rpcId: message.rpcId, result: { ok: true, value: { accepted: true } } }))
      answer(request.sessionId ?? 'demo-1', text || 'пусто')
    })
    return
  }
  res.writeHead(404, { 'content-type': 'text/plain' }).end('not found')
})
const wss = new WebSocketServer({ noServer: true })
wss.on('connection', ws => {
  ws.on('message', raw => {
    const message = JSON.parse(String(raw))
    if (message.type !== 'open') return
    const sessionId = message.payload?.args?.request?.address?.sessionId
    console.log('[demo] watch', sessionId)
    streams.set(sessionId, { ws, streamId: message.streamId })
    ws.on('close', () => { if (streams.get(sessionId)?.ws === ws) streams.delete(sessionId) })
    sendHistory(sessionId, value => ws.send(JSON.stringify({ type: 'item', streamId: message.streamId, value })))
  })
})
webMock.on('upgrade', (req, socket, head) => {
  if (req.url !== '/api/remote.mux' || !String(req.headers.cookie ?? '').includes('dsh=demo')) {
    socket.end('HTTP/1.1 401 Unauthorized\r\n\r\n')
    return
  }
  wss.handleUpgrade(req, socket, head, ws => wss.emit('connection', ws, req))
})
await new Promise(resolve => webMock.listen(WEB_PORT, '127.0.0.1', resolve))
const tokenFile = join(ROOT, 'demo-token')
writeFileSync(tokenFile, 'demo', { mode: 0o600 })

const daemon = spawn(process.execPath, [join(here, '..', 'daemon', 'src', 'server.mjs')], {
  env: {
    ...process.env,
    HARNESSPORT_PORT: String(PORT),
    HARNESSPORT_HOME: join(ROOT, 'state'),
    DSH_HOME: TEST_HOME,
    DSH_WEB_BASE: `http://127.0.0.1:${WEB_PORT}`,
    DSH_WEB_TOKEN_FILE: tokenFile,
    HARNESSPORT_PROVIDER: 'dsh-wsl-gw',
    HARNESSPORT_MODEL: 'dsh-wsl-test',
    HARNESSPORT_MODELS: 'dsh-wsl-test',
    HARNESSPORT_LIMITS_NOTE: 'демо: мок-профиль',
  },
  stdio: ['ignore', 'pipe', 'inherit'],
})

// Токен не печатаем и не передаём в argv: адрес кладём в файл 0600,
// а в лог отдаём только путь к нему.
const urlFile = join(ROOT, 'ui-url')
const tokenFileDaemon = join(ROOT, 'state', 'token')
let url = ''
daemon.stdout.on('data', chunk => {
  const text = String(chunk)
  process.stdout.write(text.replace(/token=\w+/g, 'token=<скрыт>'))
  // Адрес собираем из порта в логе и токена из файла: в логе токена нет.
  const match = text.match(/listening http:\/\/127\.0\.0\.1:(\d+)\//)
  if (match && !url && existsSync(tokenFileDaemon)) {
    const token = readFileSync(tokenFileDaemon, 'utf8').trim()
    url = `http://127.0.0.1:${match[1]}/?token=${token}&auto=1`
    writeFileSync(urlFile, url, { mode: 0o600 })
    console.log(`UI: адрес в ${urlFile} (токен не печатается)`)
    if (args.includes('--open')) {
      // Открываем ярлык: в argv уходит путь к файлу, а не адрес с токеном.
      const shortcut = join(ROOT, 'ui.url')
      writeFileSync(shortcut, `[InternetShortcut]\nURL=${url}\n`, { mode: 0o600 })
      const winPath = toWindowsPath(shortcut)
      const explorer = process.env.HARNESSPORT_EXPLORER ?? '/mnt/c/Windows/explorer.exe'
      spawn(explorer, [winPath], { stdio: 'ignore', detached: true }).unref()
    }
  }
})

const shutdown = () => { daemon.kill('SIGTERM'); webMock.close(); process.exit(0) }
process.on('SIGTERM', shutdown)
process.on('SIGINT', shutdown)
