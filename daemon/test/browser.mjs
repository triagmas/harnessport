// Этап 4, браузерная проверка UI через CDP: вход, лимиты, выбор модели,
// лента с инструментами и подтверждением. Мок апстрима даёт два шага.
import { spawn } from 'node:child_process'
import { createServer, request } from 'node:http'
import { readFileSync, readdirSync, writeFileSync, mkdirSync, mkdtempSync, rmSync, symlinkSync, existsSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { resolveWs } from '../src/web.mjs'
import { join, dirname } from 'node:path'
import { tmpdir, homedir } from 'node:os'

const here = dirname(fileURLToPath(import.meta.url))
const PORT = Number(process.env.UI_PORT ?? 41800)       // обязан совпадать с baseURL профиля
const MOCK_PORT = Number(process.env.UI_MOCK_PORT ?? 41804)
const CDP_PORT = Number(process.env.UI_CDP_PORT ?? 9444)
const CHROME = process.env.UI_CHROME
  ?? join(homedir(), '.cache/ms-playwright/chromium-1248/chrome-linux64/chrome')
const ROOT = mkdtempSync(join(tmpdir(), 'dsh-wsl-ui-'))
const STATE = join(ROOT, 'state')
const REAL_HOME = join(homedir(), '.dsh')
const TEST_HOME = join(ROOT, 'home')
const SCREENSHOT = join(here, '..', '..', 'docs', 'stage4-ui.png')
const STORE_SCREENSHOT = join(here, '..', '..', 'docs', 'stage5-store.png')
const WEB_SCREENSHOT = join(here, '..', '..', 'docs', 'ui-polish.png')
const ORIGIN = `http://127.0.0.1:${PORT}`
const results = []
const check = (name, ok, detail = '') => {
  results.push(ok)
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${detail ? ' — ' + detail : ''}`)
}
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms))
function childDsh() {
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

const sse = chunk => 'data: ' + JSON.stringify(chunk) + '\n\n'
let upstreamCalls = 0
let upstreamModel = ''
function mockUpstream(req, res) {
  upstreamCalls++
  let body = ''
  req.on('data', chunk => { body += chunk })
  req.on('end', () => {
    try { upstreamModel = JSON.parse(body).model } catch {}
    res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' })
    if ([1, 2, 4].includes(upstreamCalls)) {
      const base = { id: `ui-${upstreamCalls}`, object: 'chat.completion.chunk', created: upstreamCalls, model: 'mock' }
      const name = `call_${upstreamCalls}`
      const probe = upstreamCalls === 1 ? 'a' : upstreamCalls === 2 ? 'b' : 'c'
      res.write(sse({ ...base, choices: [{ index: 0, delta: { role: 'assistant', reasoning_content: 'думаю' }, finish_reason: null }] }))
      res.write(sse({ ...base, choices: [{ index: 0, delta: { content: 'текст' }, finish_reason: null }] }))
      res.write(sse({ ...base, choices: [{ index: 0, delta: { tool_calls: [{ index: 0, id: name, type: 'function', function: { name: 'bash', arguments: JSON.stringify({ command: `touch /tmp/dsh-wsl-ui-probe-${probe}`, description: 'ui probe', sandbox_permissions: 'danger-full-access', justification: 'ui probe' }) } }] }, finish_reason: null }] }))
      res.write(sse({ ...base, choices: [{ index: 0, delta: {}, finish_reason: 'tool_calls' }] }))
    } else {
      const base = { id: 'ui-2', object: 'chat.completion.chunk', created: 2, model: 'mock' }
      res.write(sse({ ...base, choices: [{ index: 0, delta: { role: 'assistant', content: 'готово' }, finish_reason: null }] }))
      res.write(sse({ ...base, choices: [{ index: 0, delta: {}, finish_reason: 'stop' }] }))
    }
    res.end('data: [DONE]\n\n')
  })
}

function httpGet(url, method = 'GET') {
  return new Promise((resolve, reject) => {
    const req = request(url, { method }, res => {
      let body = ''
      res.on('data', chunk => { body += chunk })
      res.on('end', () => resolve({ status: res.statusCode, headers: res.headers, body }))
    })
    req.on('error', reject)
    req.end()
  })
}

/** Минимальный CDP-клиент поверх встроенного WebSocket. */
async function connectCdp(wsUrl) {
  const socket = new WebSocket(wsUrl)
  await new Promise((resolve, reject) => {
    socket.onopen = resolve
    socket.onerror = () => reject(new Error('CDP socket error'))
  })
  let nextId = 0
  const pending = new Map()
  const events = []
  socket.onmessage = event => {
    const message = JSON.parse(event.data)
    if (message.id && pending.has(message.id)) {
      const { resolve, reject } = pending.get(message.id)
      pending.delete(message.id)
      if (message.error) reject(new Error(JSON.stringify(message.error)))
      else resolve(message.result)
    } else if (message.method) {
      events.push(message)
    }
  }
  const send = (method, params = {}) => new Promise((resolve, reject) => {
    const id = ++nextId
    pending.set(id, { resolve, reject })
    socket.send(JSON.stringify({ id, method, params }))
  })
  return { send, events, socket }
}

const mock = createServer(mockUpstream)
await new Promise(resolve => mock.listen(MOCK_PORT, '127.0.0.1', resolve))

mkdirSync(TEST_HOME, { recursive: true })
symlinkSync(join(REAL_HOME, 'profiles'), join(TEST_HOME, 'profiles'))
for (const file of ['AGENTS.md', '.credentials.yaml']) {
  if (existsSync(join(REAL_HOME, file))) symlinkSync(join(REAL_HOME, file), join(TEST_HOME, file))
}

// Фикстура backend-индекса: generator уже проверен отдельно; UI должен показать
// только host-выборку с metadata category=backend, labels=[no-ui].
const BACKEND = join(ROOT, 'backend-index.json')
writeFileSync(BACKEND, JSON.stringify({
  format: 1,
  generatedAt: new Date().toISOString(),
  plugins: [{
    name: 'pkg-host', title: 'pkg-host',
    versions: [{ version: '1.0.0', source: 'local' }],
    metadata: { category: 'backend', labels: ['no-ui'] },
    engines: { dsh: '>=0.2.0', node: '>=20' },
  }],
}))

const FAKE_BIN = join(ROOT, 'bin')
mkdirSync(FAKE_BIN, { recursive: true })
writeFileSync(join(FAKE_BIN, 'dsh'), '#!/usr/bin/env bash\necho "installed $*"\nexit 0\n', { mode: 0o755 })

const WEB_PORT = PORT + 7
const webTokenFile = join(ROOT, 'web-token')
writeFileSync(webTokenFile, 'good', { mode: 0o600 })
const webPrompts = []
const webWatches = []
let listRevision = 0
// Подписки web-мока: на промпт отвечаем в тот же поток, чтобы UI-тест видел ответ.
const webStreams = new Map()
// Уникальный маркер на каждую подписку: доказывает, что пришёл именно новый watch.
let watchSeq = 0
// Фиксированное время: метка уникальна для подписки, но скриншот не «плывёт».
const WATCH_EPOCH = 1795600665000 // 2026-11-25T09:57:45Z
// История по сессиям: при повторной подписке мок переигрывает её, как живой DSH.
const webHistory = new Map([
  ['web-1', [{ role: 'user', text: 'Сколько будет 7 + 5? Ответь только числом.' }, { role: 'assistant', text: '12' }]],
  ['web-2', [{ role: 'user', text: 'Вторая сессия, свой вопрос.' }, { role: 'assistant', text: 'ответ второй' }]],
])
let webTurn = 0
const webMock = createServer((req, res) => {
  if (req.url.startsWith('/?token=good')) {
    res.writeHead(303, { location: '/', 'set-cookie': 'dsh=good; HttpOnly' })
    res.end()
    return
  }
  if (req.method === 'POST' && (req.url === '/api/session/list' || req.url === '/api/session/prompt')) {
    let body = ''
    req.on('data', chunk => { body += chunk })
    req.on('end', () => {
      const message = JSON.parse(body)
      if (req.url === '/api/session/list') {
        listRevision++
        res.writeHead(200, { 'content-type': 'application/json' })
        res.end(JSON.stringify({ type: 'server-response', rpcId: message.rpcId, result: { ok: true, value: { items: [
          { sessionId: 'web-1', title: `Тестовая web r${listRevision}`, running: false },
          { sessionId: 'web-2', title: `Вторая r${listRevision}`, running: false },
        ] } } }))
        return
      }
      const request = message.payload.args.request ?? message.payload.args._request
      webPrompts.push(request)
      res.writeHead(200, { 'content-type': 'application/json' })
      res.end(JSON.stringify({ type: 'server-response', rpcId: message.rpcId, result: { ok: true, value: { accepted: true } } }))
      const stream = webStreams.get(request?.sessionId)
      if (stream) {
        webTurn++
        const text = request.content?.filter(block => block.type === 'text').map(block => block.text).join(' ') ?? ''
        const reply = `ответ ${webTurn}: ${text}`
        const history = webHistory.get(request.sessionId) ?? []
        history.push({ role: 'user', text }, { role: 'assistant', text: reply })
        webHistory.set(request.sessionId, history)
        const frames = [
          { type: 'event', event: { type: 'user/message', data: { message: { content: [{ type: 'text', text }] } } } },
          { type: 'event', event: { type: 'step/start', data: {} } },
          { type: 'assistant-stream', frame: { type: 'start' } },
          { type: 'assistant-stream', frame: { type: 'chunk', chunk: { type: 'text-delta', text: reply } } },
          { type: 'event', event: { type: 'assistant/message', data: { message: { content: [{ type: 'text', text: reply }] } } } },
          { type: 'event', event: { type: 'turn/end', data: { reason: { kind: 'completed' } } } },
        ]
        frames.forEach((value, index) => setTimeout(() => {
          try { stream.ws.send(JSON.stringify({ type: 'item', streamId: stream.streamId, value })) } catch {}
        }, index * 60))
      }
    })
    return
  }
  res.writeHead(401, { 'content-type': 'text/plain' }).end('unauthorized')
})
const { WebSocketServer } = resolveWs()
const webWss = new WebSocketServer({ noServer: true })
webWss.on('connection', ws => {
  ws.on('message', raw => {
    const message = JSON.parse(String(raw))
    if (message.type !== 'open') return
    const sessionId = message.payload?.args?.request?.address?.sessionId
    webWatches.push(sessionId)
    webStreams.set(sessionId, { ws, streamId: message.streamId })
    const seq = ++watchSeq
    ws.on('close', () => { if (webStreams.get(sessionId)?.ws === ws) webStreams.delete(sessionId) })
    const send = value => ws.send(JSON.stringify({ type: 'item', streamId: message.streamId, value }))
    // Время снапшота уникально для подписки: по нему тест отличает новый поток
    // от текста, оставшегося от прежнего.
    const createdAt = new Date(WATCH_EPOCH + seq * 1000).toISOString()
    send({ type: 'snapshot', header: { id: sessionId, cwd: '/home/demo/project', createdAt } })
    send({ type: 'event', event: { type: 'session/title', data: { title: `Демонстрационная сессия ${sessionId}` } } })
    for (const entry of webHistory.get(sessionId) ?? []) {
      if (entry.role === 'user') {
        send({ type: 'event', event: { type: 'user/message', data: { message: { content: [{ type: 'text', text: entry.text }] } } } })
      } else {
        send({ type: 'assistant-stream', frame: { type: 'start' } })
        send({ type: 'assistant-stream', frame: { type: 'chunk', chunk: { type: 'text-delta', text: entry.text } } })
        send({ type: 'event', event: { type: 'assistant/message', data: { message: { content: [{ type: 'text', text: entry.text }] } } } })
        send({ type: 'event', event: { type: 'turn/end', data: { reason: { kind: 'completed' } } } })
      }
    }
  })
})
webMock.on('upgrade', (req, socket, head) => {
  if (req.url !== '/api/remote.mux' || !String(req.headers.cookie ?? '').includes('dsh=good')) {
    socket.end('HTTP/1.1 401 Unauthorized\r\n\r\n')
    return
  }
  webWss.handleUpgrade(req, socket, head, ws => webWss.emit('connection', ws, req))
})
await new Promise(resolve => webMock.listen(WEB_PORT, '127.0.0.1', resolve))

const daemon = spawn(process.execPath, [join(here, '..', 'src', 'server.mjs')], {
  env: {
    ...process.env, HARNESSPORT_PORT: String(PORT), HARNESSPORT_HOME: STATE, DSH_HOME: TEST_HOME,
    HARNESSPORT_UPSTREAM_BASE: `http://127.0.0.1:${MOCK_PORT}/v1`,
    HARNESSPORT_UPSTREAM_KEY: 'mock-real-key',
    HARNESSPORT_PROVIDER: 'dsh-wsl-gw',
    HARNESSPORT_MODEL: 'dsh-wsl-test',
    HARNESSPORT_MODELS: 'dsh-wsl-test',
    HARNESSPORT_LIMITS_NOTE: 'лимиты: фикстура 7f3a',
    HARNESSPORT_BACKEND_INDEX: BACKEND,
    HARNESSPORT_PLUGIN_BIN: join(FAKE_BIN, 'dsh'),
    DSH_WEB_BASE: `http://127.0.0.1:${WEB_PORT}`,
    DSH_WEB_TOKEN_FILE: webTokenFile,
  },
  stdio: ['ignore', 'pipe', 'pipe'],
})
let logs = ''
daemon.stdout.on('data', chunk => { logs += chunk })
daemon.stderr.on('data', chunk => { logs += chunk })
for (let i = 0; i < 100 && !logs.includes('listening'); i++) await sleep(50)
check('демон поднялся', logs.includes('listening'))

const token = readFileSync(join(STATE, 'token'), 'utf8').trim()
const chrome = spawn(CHROME, [
  '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
  '--hide-scrollbars', '--window-size=1000,800',
  `--remote-debugging-port=${CDP_PORT}`, `--user-data-dir=${join(ROOT, 'chrome')}`, 'about:blank',
], { stdio: ['ignore', 'pipe', 'pipe'] })
let chromeLogs = ''
chrome.stderr.on('data', chunk => { chromeLogs += chunk })

let version
for (let i = 0; i < 100; i++) {
  try { version = JSON.parse((await httpGet(`http://127.0.0.1:${CDP_PORT}/json/version`)).body); break }
  catch { await sleep(100) }
}
check('headless chrome запущен', Boolean(version?.webSocketDebuggerUrl), version?.Browser)

const target = JSON.parse((await httpGet(`http://127.0.0.1:${CDP_PORT}/json/new?about:blank`, 'PUT')).body)
const cdp = await connectCdp(target.webSocketDebuggerUrl)
await cdp.send('Page.enable')
await cdp.send('Runtime.enable')

async function evaluate(expression) {
  const result = await cdp.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true })
  if (result.exceptionDetails) throw new Error(result.exceptionDetails.exception?.description ?? result.exceptionDetails.text)
  return result.result.value
}

async function waitFor(expression, timeout = 20000) {
  const started = Date.now()
  while (Date.now() - started < timeout) {
    try { if (await evaluate(expression)) return true } catch {}
    await sleep(100)
  }
  return false
}

try {
  await cdp.send('Page.navigate', { url: `${ORIGIN}/?token=${token}` })
  check('страница загрузилась', await waitFor(`document.title === 'HarnessPort'`, 15000))
  check('экран входа показан', await evaluate(`!document.getElementById('login').classList.contains('hidden')`))
  check('тэглайн на экране входа', await evaluate(`document.querySelector('#login .tagline')?.textContent === 'Your Harness. Any Environment.'`))
  check('до подключения пояснения лимитов нет', await evaluate(`document.getElementById('limits-note').textContent === ''`))
  await evaluate(`document.getElementById('connect').click()`)
  check('статус онлайн', await waitFor(`document.getElementById('status').textContent === 'онлайн'`, 120000))
  check('модель выбрана из конфига', await evaluate(`document.getElementById('model').value`) === 'dsh-wsl-test',
    await evaluate(`document.getElementById('model').value`))
  check('лимиты: значения «—»', await evaluate(`['lim-5h','lim-week','lim-month'].every(id => document.getElementById(id).textContent === '—')`))
  check('лимиты: пояснение от демона', await waitFor(`document.getElementById('limits-note').textContent === 'лимиты: фикстура 7f3a'`))

  await evaluate(`document.getElementById('text').value = 'проверка интерфейса'; document.getElementById('composer').requestSubmit()`)
  check('thinking в ленте', await waitFor(`document.querySelector('.msg.thinking')?.textContent === 'думаю'`))
  check('text в ленте', await waitFor(`document.querySelector('.msg.text')?.textContent === 'текст'`))
  check('tool_call в ленте', await waitFor(`document.querySelector('.msg.tool')?.textContent.includes('bash')`))
  check('approval показан', await waitFor(`document.querySelectorAll('.msg.approval').length === 1 && document.querySelectorAll('.msg.approval button[data-outcome="rejected"]').length === 1`))

  // Регрессия: reconnect при живом старом сокете. Демон переносит pending
  // approval ДО destroy; UI склеивает повтор по id — одна карточка и одни кнопки.
  await evaluate(`window.__dshNewSocket()`)
  check('замена сокета: карточка одна', await waitFor(`document.querySelectorAll('.msg.approval').length === 1`, 10000))
  check('замена сокета: кнопки одни', await evaluate(`document.querySelectorAll('.msg.approval button[data-outcome]').length === 2`))
  // Второй клиент: replay pending approval и решение из него применяется у первого.
  await evaluate(`window.__s2 = new WebSocket('ws://' + location.host + '/'); window.__s2msgs = []; window.__s2.onmessage = e => window.__s2msgs.push(JSON.parse(e.data))`)
  check('второй клиент получил replay approval', await waitFor(`window.__s2msgs.some(m => m.type === 'approval_request')`, 10000))
  check('replay относится к карточке на странице', await evaluate(`(() => {
    const replay = window.__s2msgs.find(m => m.type === 'approval_request')
    const card = document.querySelector('.msg.approval')
    return Boolean(replay && card && replay.id === card.dataset.id && replay.sessionId === card.dataset.sessionId)
  })()`))
  await evaluate(`(() => {
    const replay = window.__s2msgs.find(m => m.type === 'approval_request')
    window.__s2.send(JSON.stringify({ type: 'answer', approvalId: replay.id, outcome: 'rejected' }))
  })()`)
  // Проверяем именно первую карточку: вторая approval может прийти в это же время.
  check('после решения кнопок нет', await waitFor(`document.querySelectorAll('.msg.approval')[0]?.querySelectorAll('button[data-outcome]').length === 0`))
  check('в первой карточке пометка о другом окне', await evaluate(`document.querySelectorAll('.msg.approval')[0]?.textContent.includes('решено в другом окне')`))
  check('tool_result A', await waitFor(`document.querySelectorAll('.msg.result').length >= 1`))
  check('второй approval пришёл', await waitFor(`document.querySelectorAll('.msg.approval').length === 2`, 20000))

  // Разрыв связи: решение не отправляется, кнопки остаются и работают после reconnect.
  await evaluate(`window.__dshWs.close()`)
  check('после разрыва офлайн', await waitFor(`document.getElementById('status').textContent === 'офлайн'`))
  await evaluate(`document.querySelectorAll('.msg.approval')[1].querySelector('button[data-outcome="rejected"]').click()`)
  check('кнопки остались без соединения', await evaluate(`document.querySelectorAll('.msg.approval')[1].querySelectorAll('button[data-outcome]').length === 2`))
  check('подсказка о повторе', await evaluate(`document.querySelectorAll('.msg.approval')[1].querySelector('.hint:not([hidden])')?.textContent.includes('повторите')`))
  check('переподключение', await waitFor(`document.getElementById('status').textContent === 'онлайн'`, 20000))
  check('после reconnect карточек по-прежнему 2', await evaluate(`document.querySelectorAll('.msg.approval').length === 2`))
  await evaluate(`document.querySelectorAll('.msg.approval')[1].querySelector('button[data-outcome="rejected"]').click()`)
  check('после второго решения кнопок нет', await waitFor(`document.querySelectorAll('.msg.approval button[data-outcome]').length === 0`))
  check('tool_result B', await waitFor(`document.querySelectorAll('.msg.result').length >= 2`))
  check('final в ленте', await waitFor(`document.querySelector('.msg.final')?.textContent.includes('completed')`))
  check('модель совпала с запросом в DSH', upstreamModel === 'dsh-wsl-test', upstreamModel)

  // Все клиенты ушли во время ожидания подтверждения: dsh обязан выжить,
  // иначе после переподключения решать нечего.
  await evaluate(`document.getElementById('text').value = 'третий'; document.getElementById('composer').requestSubmit()`)
  check('третий approval пришёл', await waitFor(`document.querySelectorAll('.msg.approval').length === 3`, 30000))
  const dshPid = childDsh()
  await evaluate(`window.__dshWs.close(); window.__s2.close()`)
  check('все клиенты отключены', await waitFor(`document.getElementById('status').textContent === 'офлайн'`))
  // Ждём дольше grace period (1 с): таймер остановки не должен сработать.
  await sleep(1600)
  check('dsh пережил grace period при ожидающем approval', dshPid !== null && childDsh() === dshPid, `${dshPid} -> ${childDsh()}`)
  await evaluate(`document.getElementById('connect').click()`)
  check('переподключение после полного разрыва', await waitFor(`document.getElementById('status').textContent === 'онлайн'`, 30000))
  check('approval повторён после reconnect', await waitFor(`document.querySelectorAll('.msg.approval').length === 3`, 10000))
  await evaluate(`document.querySelectorAll('.msg.approval')[2].querySelector('button[data-outcome="rejected"]').click()`)
  check('третий ход завершён', await waitFor(`document.querySelectorAll('.msg.final').length >= 2`, 30000))

  // Случайный id сессии маскируем только на снимке, затем возвращаем обратно.
  await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 1, y: 1 })
  const stageSessionLabel = await evaluate(`document.getElementById('session').textContent`)
  await evaluate(`document.getElementById('session').textContent = 'сессия fixture'`)
  const shot = await cdp.send('Page.captureScreenshot', { format: 'png' })
  await evaluate(`document.getElementById('session').textContent = ${JSON.stringify(stageSessionLabel)}`)
  writeFileSync(SCREENSHOT, Buffer.from(shot.data, 'base64'))
  console.log(`screenshot: ${SCREENSHOT}`)

  // Магазин: backend-выборка (без client) и фронтенд-плагин с установкой/снятием.
  await evaluate(`document.getElementById('open-store').click()`)
  check('магазин открылся', await waitFor(`!document.getElementById('store').classList.contains('hidden')`))
  check('backend без client', await waitFor(`document.getElementById('store-backend').textContent.includes('pkg-host') && !document.getElementById('store-backend').textContent.includes('pkg-client')`))
  check('metadata backend видна', await evaluate(`document.getElementById('store-backend').textContent.includes('backend · no-ui')`))
  await evaluate(`document.querySelector('#store-backend button[data-plugin="pkg-host"]').click()`)
  check('backend-плагин установлен из UI', await waitFor(`document.getElementById('store-backend').textContent.includes('установлено')`, 15000))
  check('фронтенд-плагин в каталоге', await waitFor(`document.getElementById('store-frontend').textContent.includes('Hello banner')`))
  await evaluate(`document.querySelector('#store-frontend button[data-action="install"]').click()`)
  check('плагин установлен', await waitFor(`document.getElementById('plugins').textContent.includes('Привет из плагина hello')`))
  check('плагин сохранён', await evaluate(`localStorage.getItem('dsh-wsl:plugins')?.includes('hello')`))
  const storeShot = await cdp.send('Page.captureScreenshot', { format: 'png' })
  writeFileSync(STORE_SCREENSHOT, Buffer.from(storeShot.data, 'base64'))
  await evaluate(`document.querySelector('#store-frontend button[data-action="remove"]').click()`)
  check('плагин снят', await waitFor(`!document.getElementById('plugins').textContent.includes('Привет из плагина hello')`))
  await evaluate(`document.getElementById('store-close').click()`)

  await evaluate(`document.getElementById('web-load').click()`)
  check('web: список сессий загружен', await waitFor(`document.getElementById('web-select').options.length === 2`))
  check('web: подписка открылась без change', await waitFor(`document.getElementById('web-log').textContent.includes('snapshot')`))
  await evaluate(`document.getElementById('text').value = 'проверка web'; document.getElementById('composer').requestSubmit()`)
  await sleep(300)
  check('web: prompt ушёл в выбранную сессию', webPrompts.at(-1)?.sessionId === 'web-1'
    && webPrompts.at(-1)?.content?.[0]?.text === 'проверка web')
  // Новое сообщение из UI должно вернуться в ленту ответом.
  check('web: новый промпт виден в ленте', await waitFor(`[...document.querySelectorAll('#web-log .web-line.assistant')].some(line => line.textContent.includes('проверка web'))`, 15000))
  // Переключение сессий: ответы остаются в своих лентах.
  await evaluate(`document.getElementById('web-select').value = 'web-2'; document.getElementById('web-select').dispatchEvent(new Event('change'))`)
  check('web: вторая сессия показывает свою историю', await waitFor(`document.getElementById('web-log').innerText.includes('Вторая сессия, свой вопрос.')`, 15000))
  check('web: вторая сессия без чужого ответа', await evaluate(`!document.getElementById('web-log').innerText.includes('проверка web')`))
  await evaluate(`document.getElementById('web-select').value = 'web-1'; document.getElementById('web-select').dispatchEvent(new Event('change'))`)
  check('web: возврат в первую сессию с её историей', await waitFor(`document.getElementById('web-log').innerText.includes('проверка web')`, 15000))
  check('web: первая сессия без чужого ответа', await evaluate(`!document.getElementById('web-log').innerText.includes('Вторая сессия, свой вопрос.')`))
  await evaluate(`document.getElementById('web-select').value = 'web-2'; document.getElementById('web-select').dispatchEvent(new Event('change'))`)
  await sleep(300)
  check('web: смена сессии переоткрыла подписку', webWatches.at(-1) === 'web-2')
  // Обновление списка не должно сбрасывать выбор и терять ленту сессии.
  const revisionBefore = listRevision
  const watchesBefore = webWatches.length
  const seqBefore = watchSeq
  await evaluate(`document.getElementById('web-load').click()`)
  // Ждём именно новый ответ списка: подпись опции меняется на r<next>.
  check('web: пришёл новый список сессий', await waitFor(`document.getElementById('web-select').options[0]?.textContent.includes('r${revisionBefore + 1}')`, 15000))
  check('web: выбор web-2 пережил обновление списка', await evaluate(`document.getElementById('web-select').value === 'web-2'`))
  // Маркер новой подписки в ленте: текст мог остаться от прежнего потока.
  // Метка времени новой подписки: текст прежнего потока её не содержит.
  const stamp = WATCH_EPOCH + (seqBefore + 1) * 1000
  const marker = await evaluate(`new Date(${stamp}).toLocaleString('ru-RU')`)
  // Метка должна стоять в строке снапшота именно web-2, иначе это подписка на другую сессию.
  const expected = `web-2 · /home/demo/project · ${marker}`
  check('web: в ленте метка новой подписки на web-2', await waitFor(`document.getElementById('web-log').innerText.includes(${JSON.stringify(expected)})`, 15000), expected)
  check('web: лента web-2 восстановлена после обновления', await waitFor(`document.getElementById('web-log').innerText.includes('Вторая сессия, свой вопрос.')`, 15000))
  check('web: после обновления новая подписка на web-2',
    webWatches.length > watchesBefore && webWatches.at(-1) === 'web-2',
    `${watchesBefore} -> ${webWatches.length}, last=${webWatches.at(-1)}`)
  // Скриншот для документации — только на фикстуре, без живых данных.
  await evaluate(`document.getElementById('web-select').value = 'web-1'; document.getElementById('web-select').dispatchEvent(new Event('change'))`)
  check('web: лента показывает ответ ассистента', await waitFor(`[...document.querySelectorAll('#web-log .web-line.assistant')].some(line => line.textContent === '12')`))
  check('web: служебные строки без сырого JSON', await evaluate(`!document.getElementById('web-log').textContent.includes('"header"')`))
  // Случайный id сессии маскируем только на снимке: сервер не подменяем,
  // а исходное значение возвращаем, чтобы дальнейшие проверки его не потеряли.
  // Курсор уводим в угол: hover-подсветка кнопки иначе мерцает на снимках.
  await cdp.send('Input.dispatchMouseEvent', { type: 'mouseMoved', x: 1, y: 1 })
  const realSessionLabel = await evaluate(`document.getElementById('session').textContent`)
  await evaluate(`document.getElementById('session').textContent = 'сессия fixture'`)
  const webShot = await cdp.send('Page.captureScreenshot', { format: 'png' })
  await evaluate(`document.getElementById('session').textContent = ${JSON.stringify(realSessionLabel)}`)
  writeFileSync(WEB_SCREENSHOT, Buffer.from(webShot.data, 'base64'))
  console.log(`screenshot: ${WEB_SCREENSHOT}`)

  // Перезагрузка UI не рвёт сессию: демон отдаёт тот же sessionId.
  const sessionBefore = await evaluate(`document.getElementById('session').textContent`)
  await cdp.send('Page.reload')
  check('страница пережила reload', await waitFor(`document.title === 'HarnessPort'`, 15000))
  check('app.js после reload загрузился', await waitFor(`document.getElementById('connect')?.onclick !== null`))
  await evaluate(`document.getElementById('connect').click()`)
  check('после reload снова онлайн', await waitFor(`document.getElementById('status').textContent === 'онлайн'`, 20000))
  const sessionAfter = await evaluate(`document.getElementById('session').textContent`)
  check('сессия пережила reload', sessionBefore === sessionAfter && sessionAfter.length > 0, sessionAfter)
} catch (error) {
  console.log('\n--- ui error ---', error.message)
  try {
    console.log('status:', await evaluate(`document.getElementById('status').textContent`))
    const errors = cdp.events.filter(event => event.method === 'Runtime.exceptionThrown' || event.method === 'Log.entryAdded')
    for (const event of errors.slice(-5)) console.log(JSON.stringify(event.params).slice(0, 600))
  } catch (inner) { console.log('diagnostics failed:', inner.message) }
  console.log('\n--- daemon log ---\n' + logs)
  throw error
} finally {
  try { cdp.socket.close() } catch {}
  chrome.kill('SIGKILL')
  daemon.kill('SIGTERM')
  mock.close()
  webWss.close()
  webMock.close()
  await sleep(500)
  rmSync(ROOT, { recursive: true, force: true })
}

const passed = results.every(Boolean)
console.log(`\n${passed ? 'UI OK' : 'UI FAILED'} (${results.filter(Boolean).length}/${results.length})`)
if (!passed) console.log('\n--- daemon log ---\n' + logs + '\n--- chrome ---\n' + chromeLogs.split('\n').slice(-15).join('\n'))
process.exit(passed ? 0 : 1)
