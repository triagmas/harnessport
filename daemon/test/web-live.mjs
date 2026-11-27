// Живая проверка UI на web-профиле: новая сессия, подписка, prompt, ответ.
// Не трогает текущие сессии; dsh web не перезапускает.
import { spawn } from 'node:child_process'
import { request } from 'node:http'
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import { join, dirname } from 'node:path'
import { tmpdir, homedir } from 'node:os'
import { loadWebToken, webLogin, webRpc } from '../src/web.mjs'

const here = dirname(fileURLToPath(import.meta.url))
const CHROME = process.env.UI_CHROME ?? join(homedir(), '.cache/ms-playwright/chromium-1248/chrome-linux64/chrome')
const PORT = Number(process.env.UI_PORT ?? 41800)
const CDP_PORT = Number(process.env.UI_CDP_PORT ?? 9446)
const WEB_BASE = process.env.DSH_WEB_BASE ?? 'http://127.0.0.1:3080'
const ROOT = mkdtempSync(join(tmpdir(), 'dsh-wsl-weblive-'))
const STATE = join(ROOT, 'state')
const results = []
const check = (name, ok, detail = '') => {
  results.push(ok)
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${detail ? ' — ' + detail : ''}`)
}
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms))

function httpGet(url, method = 'GET') {
  return new Promise((resolve, reject) => {
    const req = request(url, { method }, res => {
      let body = ''
      res.on('data', chunk => { body += chunk })
      res.on('end', () => resolve({ status: res.statusCode, body }))
    })
    req.on('error', reject)
    req.end()
  })
}

async function connectCdp(wsUrl) {
  const socket = new WebSocket(wsUrl)
  await new Promise((resolve, reject) => { socket.onopen = resolve; socket.onerror = () => reject(new Error('CDP socket error')) })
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
  return { send, socket }
}

// 1. Новая тестовая сессия.
const cookie = await webLogin(WEB_BASE, loadWebToken())
const created = await webRpc(WEB_BASE, cookie, 'session/create', { args: { request: { cwd: '/mnt/f/_Project/DSH WSL' } } })
const sessionId = created?.sessionId
check('новая сессия создана', typeof sessionId === 'string' && sessionId.startsWith('session-'), sessionId)

// 2. Демон с живым токеном web-профиля.
const tokenFile = join(ROOT, 'web-token')
writeFileSync(tokenFile, loadWebToken(), { mode: 0o600 })
const daemon = spawn(process.execPath, [join(here, '..', 'src', 'server.mjs')], {
  env: {
    ...process.env, HARNESSPORT_PORT: String(PORT), HARNESSPORT_HOME: STATE,
    DSH_WEB_BASE: WEB_BASE, DSH_WEB_TOKEN_FILE: tokenFile,
  },
  stdio: ['ignore', 'pipe', 'pipe'],
})
let logs = ''
daemon.stdout.on('data', chunk => { logs += chunk })
daemon.stderr.on('data', chunk => { logs += chunk })

// 3. Chrome и CDP.
mkdirSync(join(ROOT, 'chrome'), { recursive: true })
const chrome = spawn(CHROME, [
  '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
  '--hide-scrollbars', '--window-size=1100,900',
  `--remote-debugging-port=${CDP_PORT}`, `--user-data-dir=${join(ROOT, 'chrome')}`, 'about:blank',
], { stdio: ['ignore', 'pipe', 'pipe'] })
let chromeLogs = ''
chrome.stderr.on('data', chunk => { chromeLogs += chunk })

let target
for (let i = 0; i < 100; i++) {
  try {
    target = await httpGet(`http://127.0.0.1:${CDP_PORT}/json/new?about:blank`, 'PUT')
    if (target.status === 200) break
  } catch {}
  await sleep(100)
}
const wsUrl = JSON.parse(target.body).webSocketDebuggerUrl
const cdp = await connectCdp(wsUrl)
await cdp.send('Page.enable')
await cdp.send('Runtime.enable')
const evaluate = async expression => {
  const result = await cdp.send('Runtime.evaluate', { expression, returnByValue: true, awaitPromise: true })
  if (result.exceptionDetails) throw new Error(result.exceptionDetails.exception?.description ?? result.exceptionDetails.text)
  return result.result.value
}
const waitFor = async (expression, timeoutMs = 20000) => {
  const deadline = Date.now() + timeoutMs
  while (Date.now() < deadline) {
    try { if (await evaluate(expression)) return true } catch {}
    await sleep(150)
  }
  return false
}

try {
  for (let i = 0; i < 100 && !logs.includes('listening'); i++) await sleep(100)
  check('демон поднялся', logs.includes('listening'))
  const token = (await import('node:fs')).readFileSync(join(STATE, 'token'), 'utf8').trim()
  const origin = `http://127.0.0.1:${PORT}`
  await cdp.send('Page.navigate', { url: `${origin}/?token=${token}` })
  check('страница загрузилась', await waitFor(`document.title === 'HarnessPort'`, 15000))
  check('app.js загрузился', await waitFor(`document.getElementById('connect').onclick !== null`, 15000))
  await evaluate(`document.getElementById('connect').click()`)
  check('приложение открылось', await waitFor(`!document.getElementById('app').classList.contains('hidden')`, 30000))

  await evaluate(`document.getElementById('web-load').click()`)
  check('список сессий загружен', await waitFor(`document.getElementById('web-select').options.length > 0`, 30000),
    await evaluate(`document.getElementById('web-hint').textContent`))
  const optionText = await evaluate(`Array.from(document.getElementById('web-select').options).find(o => o.value === ${JSON.stringify(sessionId)})?.textContent ?? ''`)
  check('новая сессия в списке', optionText.length > 0, optionText)
  await evaluate(`document.getElementById('web-select').value = ${JSON.stringify(sessionId)}; document.getElementById('web-select').dispatchEvent(new Event('change'))`)
  check('подписка на новую сессию', await waitFor(`document.getElementById('web-log').textContent.includes('snapshot')`, 30000))

  // Контрольное число 12 отсутствует в тексте промпта дословно.
  await evaluate(`document.getElementById('text').value = 'Сколько будет 7 + 5? Ответь только числом.'; document.getElementById('composer').requestSubmit()`)
  const answered = await waitFor(`Array.from(document.querySelectorAll('#web-log .web-line.assistant')).some(line => line.textContent === '12')`, 120000)
  const finished = await waitFor(`document.getElementById('web-log').textContent.includes('turn/end')`, 120000)
  const exactlyOnce = await waitFor(`(() => {
    const lines = Array.from(document.querySelectorAll('#web-log .web-line.assistant'))
    return lines.length === 1 && lines[0].textContent === '12'
      && !lines[0].classList.contains('draft')
  })()`, 30000)
  check('ответ 12 ровно один раз после завершения хода', answered && finished && exactlyOnce,
    (await evaluate(`document.getElementById('web-log').textContent`)).slice(-200))

  await evaluate(`document.querySelector('#web-log .web-line.assistant')?.scrollIntoView({ block: 'center' })`)
  await sleep(300)
  const shot = await cdp.send('Page.captureScreenshot', { format: 'png' })
  writeFileSync(join(here, '..', '..', 'docs', 'web-ui.png'), Buffer.from(shot.data, 'base64'))
} catch (error) {
  console.log('UI ERROR:', error.message)
  results.push(false)
} finally {
  try { cdp.socket.close() } catch {}
  chrome.kill('SIGKILL')
  daemon.kill('SIGTERM')
  await sleep(500)
  rmSync(ROOT, { recursive: true, force: true })
}

const passed = results.every(Boolean)
console.log(`\n${passed ? 'WEB-UI OK' : 'WEB-UI FAILED'} (${results.filter(Boolean).length}/${results.length})`)
if (!passed) console.log('\n--- daemon ---\n' + logs.split('\n').slice(-15).join('\n') + '\n--- chrome ---\n' + chromeLogs.split('\n').slice(-10).join('\n'))
process.exit(passed ? 0 : 1)
