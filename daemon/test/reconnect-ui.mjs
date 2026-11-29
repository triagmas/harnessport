// Браузерная регрессия обрыва стрима — без живого DSH и без 3080.
// Настоящий frontend/app.js грузится в headless Chrome, но WebSocket подменён
// фейком (Page.addScriptToEvaluateOnNewDocument), поэтому сценарий полностью
// управляемый: обрыв на первой дельте, автоподписка после реконнекта, один
// полный ответ и ни одного повторного запроса.
import { createServer } from 'node:http'
import { readFileSync, existsSync, mkdirSync, mkdtempSync, rmSync } from 'node:fs'
import { join, dirname, extname } from 'node:path'
import { tmpdir, homedir } from 'node:os'
import { spawn } from 'node:child_process'
import { fileURLToPath } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))
const REPO = join(here, '..', '..')
const FRONTEND = join(REPO, 'frontend')
const CHROME = process.env.UI_CHROME ?? join(homedir(), '.cache/ms-playwright/chromium-1248/chrome-linux64/chrome')
const PORT = Number(process.env.RECONNECT_PORT ?? (45500 + (process.pid % 300)))
const CDP_PORT = Number(process.env.RECONNECT_CDP_PORT ?? (9700 + (process.pid % 100)))
const ROOT = mkdtempSync(join(tmpdir(), 'harnessport-reconnect-ui-'))

const results = []
const check = (name, ok, detail = '') => {
  results.push(Boolean(ok))
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${detail ? ' — ' + detail : ''}`)
}
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms))

// Статика фронтенда: index.html, app.js и прочее из frontend/.
const TYPES = { '.html': 'text/html; charset=utf-8', '.js': 'text/javascript; charset=utf-8', '.css': 'text/css; charset=utf-8', '.png': 'image/png' }
const server = createServer((req, res) => {
  const url = new URL(req.url, 'http://127.0.0.1')
  const file = join(FRONTEND, url.pathname === '/' ? 'index.html' : url.pathname.replace(/^\/+/, ''))
  if (!file.startsWith(FRONTEND) || !existsSync(file)) {
    res.writeHead(404, { 'content-type': 'text/plain' }).end('not found')
    return
  }
  res.writeHead(200, { 'content-type': TYPES[extname(file)] ?? 'application/octet-stream' }).end(readFileSync(file))
})
await new Promise(resolve => server.listen(PORT, '127.0.0.1', resolve))
const ORIGIN = `http://127.0.0.1:${PORT}`

// Фейковый WebSocket: запоминает отправленные кадры, эмитит серверные вручную.
const FAKE_WS = `
class FakeWebSocket {
  static OPEN = 1
  static CLOSED = 3
  static instances = []
  constructor(url) {
    this.url = url
    this.readyState = 0
    this.sent = []
    this.onopen = null
    this.onmessage = null
    this.onclose = null
    FakeWebSocket.instances.push(this)
    setTimeout(() => {
      this.readyState = FakeWebSocket.OPEN
      this.onopen?.({})
    }, 0)
  }
  send(data) { this.sent.push(JSON.parse(String(data))) }
  close() {
    if (this.readyState === FakeWebSocket.CLOSED) return
    this.readyState = FakeWebSocket.CLOSED
    this.onclose?.({})
  }
  serverSend(message) { this.onmessage?.({ data: JSON.stringify(message) }) }
}
window.WebSocket = FakeWebSocket
window.__ws = () => FakeWebSocket.instances.at(-1)
window.__wsCount = () => FakeWebSocket.instances.length
window.__sent = () => FakeWebSocket.instances.flatMap(socket => socket.sent)
window.__emit = message => FakeWebSocket.instances.at(-1).serverSend(message)
window.__emitFragment = (type, inner) => FakeWebSocket.instances.at(-1).serverSend({ type: 'web_frame', frame: type })
`

function httpGet(url, method = 'GET') {
  return new Promise((resolve, reject) => {
    fetch(url, { method }).then(async response => resolve({ status: response.status, body: await response.text() })).catch(reject)
  })
}

async function connectCdp(wsUrl) {
  const socket = new WebSocket(wsUrl)
  await new Promise((resolve, reject) => {
    socket.onopen = resolve
    socket.onerror = () => reject(new Error('CDP socket error'))
  })
  let nextId = 0
  const pending = new Map()
  socket.onmessage = event => {
    const message = JSON.parse(event.data)
    if (message.id && pending.has(message.id)) {
      const { resolve, reject } = pending.get(message.id)
      pending.delete(message.id)
      if (message.error) reject(new Error(JSON.stringify(message.error)))
      else resolve(message.result)
    }
  }
  const send = (method, params = {}) => new Promise((resolve, reject) => {
    const id = ++nextId
    pending.set(id, { resolve, reject })
    socket.send(JSON.stringify({ id, method, params }))
  })
  return { send }
}

let chrome
try {
  if (!existsSync(CHROME)) {
    console.log(`FAIL headless chrome найден — ${CHROME}`)
    process.exit(1)
  }
  chrome = spawn(CHROME, [
    '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
    '--hide-scrollbars', '--window-size=1000,800',
    `--remote-debugging-port=${CDP_PORT}`, `--user-data-dir=${join(ROOT, 'chrome')}`, 'about:blank',
  ], { stdio: ['ignore', 'pipe', 'pipe'] })

  let version
  for (let i = 0; i < 100; i++) {
    try { version = JSON.parse((await httpGet(`http://127.0.0.1:${CDP_PORT}/json/version`)).body); break } catch { await sleep(100) }
  }
  check('headless chrome запущен', Boolean(version?.webSocketDebuggerUrl), version?.Browser)

  const target = JSON.parse((await httpGet(`http://127.0.0.1:${CDP_PORT}/json/new?about:blank`, 'PUT')).body)
  const cdp = await connectCdp(target.webSocketDebuggerUrl)
  await cdp.send('Page.enable')
  await cdp.send('Runtime.enable')
  await cdp.send('Page.addScriptToEvaluateOnNewDocument', { source: FAKE_WS })

  const evaluate = async expression => {
    const result = await cdp.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true })
    if (result.exceptionDetails) throw new Error(result.exceptionDetails.exception?.description ?? result.exceptionDetails.text)
    return result.result.value
  }
  // Кадры шлём только в живой сокет: после обрыва новый появляется не сразу.
  const emitFrame = async message => {
    const ready = await waitFor('window.__ws() && window.__ws().readyState === 1', 15000)
    if (!ready) throw new Error('нет открытого фейкового сокета')
    await evaluate(`window.__emit(${JSON.stringify(message)})`)
  }
  const waitFor = async (expression, timeout = 15000) => {
    const started = Date.now()
    while (Date.now() - started < timeout) {
      try { if (await evaluate(expression)) return true } catch {}
      await sleep(100)
    }
    return false
  }

  // Страница: вход уже пройден (фейковый сокет), выбираем web-сессию.
  await cdp.send('Page.navigate', { url: `${ORIGIN}/` })
  check('страница загрузилась', await waitFor(`document.title === 'HarnessPort'`))
  // app.js выставляет этот хук последним: ждём, иначе клик уходит в пустоту.
  check('app.js готов', await waitFor('typeof window.__dshNewSocket === "function"'))
  await evaluate(`document.getElementById('connect').click()`)
  check('сокет открыт', await waitFor('window.__ws() && window.__ws().readyState === 1'))
  check('до выбора сессии запросов нет', (await evaluate('window.__sent().length')) === 0)

  await evaluate(`(() => {
    const select = document.getElementById('web-select')
    const option = document.createElement('option')
    option.value = 'session-test'
    option.textContent = 'сессия session-test'
    select.append(option)
    select.value = 'session-test'
    select.dispatchEvent(new Event('change'))
  })()`)
  check('выбрана сессия и ушла подписка', await waitFor(`window.__sent().some(m => m.type === 'web_watch' && m.sessionId === 'session-test')`))

  await evaluate(`document.getElementById('text').value = 'длинный ответ'; document.getElementById('composer').requestSubmit()`)
  check('запрос ушёл один раз', await waitFor(`window.__sent().filter(m => m.type === 'web_prompt').length === 1`))

  // Первый сокет: начало потока и первая дельта.
  await emitFrame({ type: 'web_frame', frame: { type: 'assistant-stream', frame: { type: 'start' } } })
  await emitFrame({ type: 'web_frame', frame: { type: 'assistant-stream', frame: { type: 'delta', chunk: { type: 'text-delta', text: 'альфа' } } } })
  check('первая дельта отрисована', await waitFor(`document.querySelectorAll('#web-log .web-line.assistant').length === 1 && document.getElementById('web-log').textContent.includes('альфа')`))

  // Обрыв: фронтенд должен сам переподключиться и переподписаться.
  await evaluate(`window.__ws().close()`)
  check('после обрыва появился новый сокет', await waitFor('window.__wsCount() === 2', 15000))
  check('автоподписка на ту же сессию', await waitFor(`window.__ws().sent.some(m => m.type === 'web_watch' && m.sessionId === 'session-test')`))
  check('повторного запроса после обрыва нет', (await evaluate(`window.__sent().filter(m => m.type === 'web_prompt').length`)) === 1)
  check('недорисованный черновик убран', (await evaluate(`document.querySelectorAll('#web-log .web-line.assistant.draft').length`)) === 0)

  // Возобновлённый поток: дельты, затем финальный кадр.
  await emitFrame({ type: 'web_frame', frame: { type: 'assistant-stream', frame: { type: 'delta', chunk: { type: 'text-delta', text: 'альфа-бета' } } } })
  await emitFrame({ type: 'web_frame', frame: { type: 'event', event: { type: 'assistant/message', data: { message: { content: [{ type: 'text', text: 'альфа-бета' }] } } } } })
  check('финальный ответ отрисован один раз', await waitFor(`(() => {
    const lines = [...document.querySelectorAll('#web-log .web-line.assistant')]
    return lines.length === 1 && lines[0].textContent === 'альфа-бета'
  })()`))
  check('текст не задвоился', (await evaluate(`(document.getElementById('web-log').textContent.match(/альфа-бета/g) ?? []).length`)) === 1)
  check('запрос так и остался один', (await evaluate(`window.__sent().filter(m => m.type === 'web_prompt').length`)) === 1)
} finally {
  // Сначала дожидаемся выхода Chrome: иначе он дописывает профиль и мешает rm.
  if (chrome && chrome.exitCode === null) {
    chrome.kill()
    await Promise.race([
      new Promise(resolve => chrome.once('exit', resolve)),
      sleep(5000),
    ])
  }
  server.close()
  // Chrome не успевает отпустить файлы профиля: ждём и удаляем без падения.
  await sleep(500)
  for (let attempt = 0; attempt < 5; attempt++) {
    try { rmSync(ROOT, { recursive: true, force: true }); break } catch { await sleep(300) }
  }
}

const passed = results.every(Boolean)
console.log(`\n${passed ? 'RECONNECT-UI OK' : 'RECONNECT-UI FAILED'} (${results.filter(Boolean).length}/${results.length})`)
process.exit(passed ? 0 : 1)
