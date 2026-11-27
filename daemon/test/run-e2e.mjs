// Локальный e2e: ./run.sh без HARNESSPORT_NO_OPEN → опенер открывает UI →
// UI подключается к демону → демон к web-профилю → в списке есть сессия WSL.
import { spawn } from 'node:child_process'
import { mkdtempSync, rmSync, writeFileSync, copyFileSync, existsSync, readFileSync } from 'node:fs'
import { join, dirname } from 'node:path'
import { tmpdir, homedir } from 'node:os'
import { fileURLToPath } from 'node:url'
import { loadWebToken, webLogin, webRpc } from '../src/web.mjs'

const here = dirname(fileURLToPath(import.meta.url))
const ROOT = mkdtempSync(join(tmpdir(), 'dsh-wsl-run-e2e-'))
const PORT = Number(process.env.E2E_PORT ?? (42000 + (process.pid % 500)))
const CDP_PORT = Number(process.env.E2E_CDP_PORT ?? (9447 + (process.pid % 100)))
const CHROME = process.env.UI_CHROME ?? join(homedir(), '.cache/ms-playwright/chromium-1248/chrome-linux64/chrome')
const results = []
const check = (name, ok, detail = '') => {
  results.push(ok)
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${detail ? ' — ' + detail : ''}`)
}
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms))

const logStream = []
try {
// Ожидаемая сессия — из живого web-профиля.
const webBase = process.env.DSH_WEB_BASE ?? 'http://127.0.0.1:3080'
const cookie = await webLogin(webBase, loadWebToken())
const sessions = await webRpc(webBase, cookie, 'session/list', { args: { _request: {} } })
const expected = (sessions.items ?? []).find(item => item.running) ?? (sessions.items ?? [])[0]
check('web-профиль отдал сессии', Array.isArray(sessions.items) && sessions.items.length > 0,
  String(sessions.items?.length ?? 0))

// Токен для демона — копия 0600.
const tokenFile = join(ROOT, 'web-token')
writeFileSync(tokenFile, loadWebToken(), { mode: 0o600 })
const state = join(ROOT, 'state')
const urlFile = join(ROOT, 'opened-url')
const logFile = join(ROOT, 'run.log')

const runner = spawn(join(here, '..', '..', 'run.sh'), [], {
  cwd: join(here, '..', '..'),
  detached: true,
  env: {
    ...process.env,
    HARNESSPORT_PORT: String(PORT),
    HARNESSPORT_HOME: state,
    DSH_WEB_BASE: webBase,
    DSH_WEB_TOKEN_FILE: tokenFile,
    HARNESSPORT_OPENER: join(here, 'opener.sh'),
    OPENED_URL_FILE: urlFile,
    HARNESSPORT_PID_FILE: join(ROOT, 'daemon.pid'),
    HARNESSPORT_OPENER_PID_FILE: join(ROOT, 'opener.pid'),
    OPENED_CDP_PORT: String(CDP_PORT),
    OPENED_PROFILE: join(ROOT, 'chrome'),
    CHROME_BIN: CHROME,
  },
  stdio: ['ignore', 'pipe', 'pipe'],
})
runner.stdout.on('data', chunk => { logStream.push(String(chunk)); writeFileSync(logFile, logStream.join('')) })
runner.stderr.on('data', chunk => { logStream.push(String(chunk)); writeFileSync(logFile, logStream.join('')) })

for (let i = 0; i < 200 && !existsSync(urlFile); i++) await sleep(100)
check('run.sh открыл UI (опенер получил URL)', existsSync(urlFile))
if (!existsSync(urlFile)) console.log('--- run.sh ---\n' + logStream.join('').split('\n').slice(0, 15).join('\n'))
if (existsSync(urlFile)) {
  const opened = (await import('node:fs')).readFileSync(urlFile, 'utf8').trim()
  check('URL ведёт на наш демон', opened.startsWith(`http://127.0.0.1:${PORT}/?token=`), opened.split('?')[0])
  // Опенер получает путь к файлу, а не адрес: токена нет в argv.
  const openerPid = readFileSync(join(ROOT, 'opener.pid'), 'utf8').trim()
  const openerArgv = (() => {
    try { return readFileSync(`/proc/${openerPid}/cmdline`, 'utf8').split('\0').join(' ') } catch { return '' }
  })()
  check('в argv опенера нет токена', openerArgv !== '' && !/token=[A-Za-z0-9]{16,}/.test(openerArgv), openerArgv.slice(0, 120))
  check('опенер получил путь к файлу с адресом', /ui-url/.test(openerArgv), openerArgv.slice(0, 120))
}

// CDP: ждём страницу Chrome.
let target = null
for (let i = 0; i < 100 && !target; i++) {
  try {
    const list = await fetch(`http://127.0.0.1:${CDP_PORT}/json/list`, { signal: AbortSignal.timeout(1000) }).then(response => response.json())
    target = list.find(entry => entry.type === 'page' && entry.url.includes(`127.0.0.1:${PORT}`))
  } catch {}
  if (!target) await sleep(100)
}
check('Chrome открыл страницу UI', target !== null)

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

if (target) {
  const cdp = await connectCdp(target.webSocketDebuggerUrl)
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

  check('app.js загрузился в открытом окне', await waitFor(`document.getElementById('connect')?.onclick != null`, 15000))
  await evaluate(`document.getElementById('connect').click()`)
  check('UI подключился к демону (онлайн)', await waitFor(`document.getElementById('status').textContent === 'онлайн'`, 60000))
  await evaluate(`document.getElementById('web-load').click()`)
  check('список сессий WSL загружен', await waitFor(`document.getElementById('web-select').options.length > 0`, 30000),
    await evaluate(`document.getElementById('web-hint').textContent`))
  const hasExpected = await evaluate(`Array.from(document.getElementById('web-select').options).some(option => option.value === ${JSON.stringify(expected?.sessionId)})`)
  check('ожидаемая сессия WSL видна в UI', hasExpected, expected?.sessionId ?? '—')

  const shot = await cdp.send('Page.captureScreenshot', { format: 'png' })
  // Живой снимок содержит реальные id сессий и пути — только вне репозитория.
  const shotFile = join(ROOT, 'web-ui-run.png')
  writeFileSync(shotFile, Buffer.from(shot.data, 'base64'))
  console.log(`screenshot (вне репозитория): ${shotFile}`)
  cdp.socket.close()
}

} finally {
  // Гасим всю группу и дожидаемся выхода, иначе остаются Chrome/опенер/демон.
  try { process.kill(-runner.pid, 'SIGTERM') } catch {}
  for (let i = 0; i < 50; i++) {
    try { process.kill(-runner.pid, 0) } catch { break }
    await sleep(100)
  }
  // Убиваем всю группу по pgid из /proc: process.kill(-pid) не всегда успевает.
  const { readdirSync } = await import('node:fs')
  const killGroup = () => {
    for (const pid of readdirSync('/proc')) {
      if (!/^\d+$/.test(pid) || Number(pid) === process.pid) continue
      try {
        const stat = readFileSync(`/proc/${pid}/stat`, 'utf8')
        const fields = stat.slice(stat.lastIndexOf(')') + 2).split(' ')
        if (Number(fields[2]) === runner.pid) process.kill(Number(pid), 'SIGKILL')
      } catch {}
    }
  }
  killGroup()
  try { process.kill(-runner.pid, 'SIGKILL') } catch {}
  await sleep(200)
  killGroup()
  // Гасим именно свои PID, которые сообщил run.sh, и ждём их исчезновения.
  const ownPids = ['daemon.pid', 'opener.pid']
    .map(name => { try { return Number(readFileSync(join(ROOT, name), 'utf8').trim()) } catch { return 0 } })
    .filter(pid => pid > 0)
  const pidAlive = pid => { try { process.kill(pid, 0); return true } catch { return false } }
  // Сначала SIGTERM: опенер по нему гасит свой Chrome, SIGKILL этого не даёт.
  for (const pid of ownPids) { try { process.kill(pid, 'SIGTERM') } catch {} }
  for (let i = 0; i < 30 && ownPids.some(pidAlive); i++) await sleep(100)
  for (const pid of ownPids) { try { process.kill(pid, 'SIGKILL') } catch {} }
  for (let i = 0; i < 30 && ownPids.some(pidAlive); i++) await sleep(100)
  check('свои PID завершены', !ownPids.some(pidAlive), ownPids.join(','))

  // Проверяем, что наши порты и процессы действительно освободились.
  const { execFileSync } = await import('node:child_process')
  const listeners = () => {
    try {
      return execFileSync('ss', ['-ltnp'], { encoding: 'utf8' })
        .split('\n').filter(line => line.includes(`:${PORT} `) || line.includes(`:${CDP_PORT} `))
    } catch { return [] }
  }
  const alive = () => {
    try {
      return execFileSync('pgrep', ['-af', ROOT], { encoding: 'utf8' }).trim()
    } catch { return '' }
  }
  for (let i = 0; i < 30 && (listeners().length > 0 || alive()); i++) await sleep(100)
  check('порты теста освобождены', listeners().length === 0, listeners().join(' | ').slice(0, 120))
  check('процессы теста завершены', alive() === '', alive().slice(0, 120))
  await sleep(200)
  rmSync(ROOT, { recursive: true, force: true })
}

const passed = results.every(Boolean)
console.log(`\n${passed ? 'RUN-E2E OK' : 'RUN-E2E FAILED'} (${results.filter(Boolean).length}/${results.length})`)
if (!passed) console.log('\n--- run.sh ---\n' + logStream.join('').split('\n').slice(-20).join('\n'))
process.exit(passed ? 0 : 1)
