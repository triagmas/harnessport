// R9 browser integration through CDP against the shipped Rust daemon and the
// repository's synthetic R9 fixture adapter. No real agent, native profile,
// SSH, container or public network is used. The token is entered into the
// password field and never printed or placed in a URL.
import { spawn } from 'node:child_process'
import { request } from 'node:http'
import { existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { tmpdir } from 'node:os'

const here = dirname(fileURLToPath(import.meta.url))
const repo = resolve(here, '..', '..', '..')
const ADAPTER = join(here, 'fixtures', 'r9-adapter.mjs')
const CHROME = process.env.UI_CHROME
  ?? join(process.env.HOME ?? '', '.cache/ms-playwright/chromium-1248/chrome-linux64/chrome')
const DAEMON_BIN = process.env.R9_DAEMON_BIN
  ?? join(process.env.CARGO_TARGET_DIR ?? join(repo, 'target'), 'debug', 'harnessportd')
const CDP_PORT = Number(process.env.R9_CDP_PORT ?? 9452)
const SCREENSHOTS = process.env.R9_SCREENSHOTS
  ?? join(repo, 'docs', 'reviews', 'r9-screenshots')
const ROOT = mkdtempSync(join(tmpdir(), 'r9-browser-'))
const HOME = join(ROOT, 'home')
const CHROME_PROFILE = join(ROOT, 'chrome')
const VIEWPORT = { width: 1454, height: 842 }
const ENV = 'env-r7'

const results = []
function check(name, ok, detail = '') {
  results.push(Boolean(ok))
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${detail === '' ? '' : ` — ${detail}`}`)
}
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms))

function sessionRef(engine, installation, native, project) {
  return {
    installation: { environment_id: ENV, engine_id: engine, installation_id: installation },
    native_session_id: native,
    project_id: project,
  }
}

function writeJson(path, value) {
  writeFileSync(path, JSON.stringify(value, null, 2))
}

function makeManifest(dir, scenario, engine, installation) {
  const path = join(dir, `manifest-${engine}.json`)
  writeJson(path, {
    id: `r9-fixture-${engine}`,
    kind: 'engine-adapter',
    version: '0.1.0',
    sdk_api: '1',
    engine,
    entry: ['node', ADAPTER, scenario, engine, installation],
    permissions: ['session.read', 'history.read', 'session.send'],
  })
  return path.replaceAll('\\', '/')
}

function writeConfig(dir) {
  const expires = Date.now() + 10 * 60 * 1000
  const scope = (engine, installation, native, project) => ({
    environment_id: ENV,
    installation_id: installation,
    engine_id: engine,
    session_ref: sessionRef(engine, installation, native, project),
  })
  const bindings = [
    { scenario: 'active', engine: 'dsh', installation: 'dsh-fixture' },
    { scenario: 'readonly', engine: 'pi', installation: 'pi-fixture' },
    { scenario: 'accepted_false', engine: 'codex', installation: 'codex-fixture' },
  ].map(({ scenario, engine, installation }) => ({
    manifest: makeManifest(dir, scenario, engine, installation),
    environment_id: ENV,
    installation_id: installation,
    engine_id: engine,
  }))
  const grants = [
    { id: 'g-read', permission: 'session.read', expires_at_unix_ms: expires, scope: { environment_id: ENV } },
    { id: 'g-send-audit', permission: 'session.send', expires_at_unix_ms: expires, scope: scope('dsh', 'dsh-fixture', 'ses_audit', 'proj-r9') },
    { id: 'g-watch-audit', permission: 'session.watch', expires_at_unix_ms: expires, scope: scope('dsh', 'dsh-fixture', 'ses_audit', 'proj-r9') },
    { id: 'g-task-audit', permission: 'task.read', expires_at_unix_ms: expires, scope: scope('dsh', 'dsh-fixture', 'ses_audit', 'proj-r9') },
    { id: 'g-observe-audit', permission: 'tool.observe', expires_at_unix_ms: expires, scope: scope('dsh', 'dsh-fixture', 'ses_audit', 'proj-r9') },
    { id: 'g-observe-review', permission: 'tool.observe', expires_at_unix_ms: expires, scope: scope('dsh', 'dsh-fixture', 'ses_review', 'proj-r9') },
    // history.read — отдельное явное право на конкретную сессию; broad
    // session.read выше не должен его подразумевать.
    { id: 'g-history-audit', permission: 'history.read', expires_at_unix_ms: expires, scope: scope('dsh', 'dsh-fixture', 'ses_audit', 'proj-r9') },
    { id: 'g-history-dsh-review', permission: 'history.read', expires_at_unix_ms: expires, scope: scope('dsh', 'dsh-fixture', 'ses_review', 'proj-r9') },
    { id: 'g-history-pi', permission: 'history.read', expires_at_unix_ms: expires, scope: scope('pi', 'pi-fixture', 'ses_pi', 'proj-pi') },
    { id: 'g-history-pi-review', permission: 'history.read', expires_at_unix_ms: expires, scope: scope('pi', 'pi-fixture', 'ses_review', 'proj-pi') },
    { id: 'g-history-unknown', permission: 'history.read', expires_at_unix_ms: expires, scope: scope('codex', 'codex-fixture', 'ses_unknown', 'proj-test') },
    { id: 'g-send-unknown', permission: 'session.send', expires_at_unix_ms: expires, scope: scope('codex', 'codex-fixture', 'ses_unknown', 'proj-test') },
    { id: 'g-task-unknown', permission: 'task.read', expires_at_unix_ms: expires, scope: scope('codex', 'codex-fixture', 'ses_unknown', 'proj-test') },
  ]
  const path = join(dir, 'r7.json')
  writeJson(path, {
    bindings,
    environments: [{
      id: ENV, host_os: 'linux', kind: 'wsl_distro', locator: 'fixture://r9', state: 'online',
    }],
    fixture_approvals: true,
    grants,
  })
  return path
}

function httpRequest(url, method, token, body) {
  return new Promise((resolvePromise, reject) => {
    const parsed = new URL(url)
    const payload = body === undefined ? '' : JSON.stringify(body)
    const headers = { connection: 'close' }
    if (token) headers.authorization = `Bearer ${token}`
    if (body !== undefined) {
      headers['content-type'] = 'application/json'
      headers['content-length'] = Buffer.byteLength(payload)
    }
    const req = request({
      hostname: parsed.hostname,
      port: parsed.port,
      path: parsed.pathname + parsed.search,
      method,
      headers,
    }, response => {
      let text = ''
      response.setEncoding('utf8')
      response.on('data', chunk => { text += chunk })
      response.on('end', () => {
        let json = null
        try { json = JSON.parse(text) } catch { /* text is not JSON */ }
        resolvePromise({ status: response.statusCode, headers: response.headers, text, json })
      })
    })
    req.on('error', reject)
    if (body !== undefined) req.write(payload)
    req.end()
  })
}

async function api(origin, token, method, path, body) {
  return httpRequest(`${origin}${path}`, method, token, body)
}

async function connectCdp(wsUrl) {
  const socket = new WebSocket(wsUrl)
  await new Promise((resolvePromise, reject) => {
    socket.onopen = resolvePromise
    socket.onerror = () => reject(new Error('CDP socket error'))
  })
  let nextId = 0
  const pending = new Map()
  const events = []
  socket.onmessage = event => {
    const message = JSON.parse(event.data)
    if (message.id && pending.has(message.id)) {
      const { resolve: done, reject: fail } = pending.get(message.id)
      pending.delete(message.id)
      if (message.error) fail(new Error(JSON.stringify(message.error)))
      else done(message.result)
    } else if (message.method) {
      events.push(message)
    }
  }
  const send = (method, params = {}) => new Promise((resolvePromise, reject) => {
    const id = ++nextId
    pending.set(id, { resolve: resolvePromise, reject })
    socket.send(JSON.stringify({ id, method, params }))
  })
  return { send, events, socket }
}

async function main() {
  if (!existsSync(DAEMON_BIN)) throw new Error(`daemon binary not found: ${DAEMON_BIN}`)
  if (!existsSync(CHROME)) throw new Error(`browser binary not found: ${CHROME}`)
  if (!existsSync(ADAPTER)) throw new Error(`fixture adapter not found: ${ADAPTER}`)
  mkdirSync(HOME, { recursive: true })
  mkdirSync(CHROME_PROFILE, { recursive: true })
  mkdirSync(SCREENSHOTS, { recursive: true })
  const configPath = writeConfig(ROOT)
  const stateDir = join(ROOT, 'state')

  const daemon = spawn(DAEMON_BIN, [
    '--bind', '127.0.0.1:0',
    '--state', stateDir,
    '--r7-config', configPath,
    '--r9-ui',
  ], {
    env: { ...process.env, HARNESSPORT_ALLOW_BOOT: '0' },
    stdio: ['ignore', 'pipe', 'pipe'],
  })
  let daemonLogs = ''
  daemon.stdout.on('data', chunk => { daemonLogs += chunk })
  daemon.stderr.on('data', chunk => { daemonLogs += chunk })

  let origin = ''
  for (let attempt = 0; attempt < 300 && origin === ''; attempt += 1) {
    const match = /http:\/\/[0-9a-fA-F:.\]]+:[0-9]+\/v1/.exec(daemonLogs)
    if (match) origin = match[0].replace(/\/v1$/, '')
    else await sleep(50)
  }
  if (!origin) {
    try { daemon.kill('SIGKILL') } catch { /* ignore */ }
    throw new Error(`daemon did not start: ${daemonLogs.trim()}`)
  }
  check('daemon стартовал с --r9-ui на loopback', true, origin)
  const token = readFileSync(join(stateDir, 'api-token'), 'utf8').trim()

  // Seed fixture-only approvals/questions. The browser never calls seed routes.
  const auditRef = sessionRef('dsh', 'dsh-fixture', 'ses_audit', 'proj-r9')
  const reviewRef = sessionRef('dsh', 'dsh-fixture', 'ses_review', 'proj-r9')
  const seed = async body => {
    const result = await api(origin, token, 'POST', '/v1/approvals', body)
    if (result.status !== 200 && result.status !== 201) throw new Error(`seed failed: ${result.status} ${result.text}`)
  }
  await seed({ kind: 'approval', session_ref: auditRef, action: 'fixture approval: проверить контракт истории' })
  await seed({ kind: 'question', session_ref: auditRef, action: 'fixture question: какой объём проверки?' })
  await seed({ kind: 'approval', session_ref: reviewRef, action: 'fixture approval: отправка задачи в dsh-сессию' })
  check('fixture approvals/questions засеяны через Core', true)

  const chrome = spawn(CHROME, [
    '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
    '--hide-scrollbars', '--no-first-run', '--disable-background-networking',
    '--disable-component-update', '--disable-sync', '--force-device-scale-factor=1',
    `--window-size=${VIEWPORT.width},${VIEWPORT.height}`,
    `--remote-debugging-port=${CDP_PORT}`, `--user-data-dir=${CHROME_PROFILE}`, 'about:blank',
  ], {
    env: { ...process.env, HOME, XDG_CONFIG_HOME: join(HOME, '.config'), XDG_CACHE_HOME: join(HOME, '.cache') },
    stdio: ['ignore', 'pipe', 'pipe'],
  })
  let chromeLogs = ''
  chrome.stderr.on('data', chunk => { chromeLogs += chunk })

  let cdp = null
  let target = null
  try {
    let version = null
    for (let attempt = 0; attempt < 150 && !version; attempt += 1) {
      try {
        const response = await httpRequest(`http://127.0.0.1:${CDP_PORT}/json/version`, 'GET')
        version = response.json
      } catch { await sleep(100) }
    }
    check('headless Chrome запущен', Boolean(version?.webSocketDebuggerUrl), version?.Browser ?? '')
    if (!version) throw new Error(`Chrome did not start: ${chromeLogs.split('\n').slice(-8).join('\n')}`)
    const created = await httpRequest(`http://127.0.0.1:${CDP_PORT}/json/new?about:blank`, 'PUT')
    target = created.json
    cdp = await connectCdp(target.webSocketDebuggerUrl)
    await cdp.send('Page.enable')
    await cdp.send('Runtime.enable')
    await cdp.send('Network.enable')
    await cdp.send('Emulation.setDeviceMetricsOverride', {
      width: VIEWPORT.width, height: VIEWPORT.height, deviceScaleFactor: 1, mobile: false,
    })

    const evaluate = async expression => {
      const result = await cdp.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true })
      if (result.exceptionDetails) {
        throw new Error(result.exceptionDetails.exception?.description ?? result.exceptionDetails.text)
      }
      return result.result.value
    }
    const waitFor = async (expression, timeout = 15000) => {
      const started = Date.now()
      while (Date.now() - started < timeout) {
        try { if (await evaluate(expression)) return true } catch { /* page still settling */ }
        await sleep(100)
      }
      return false
    }
    const clickSelector = async selector => evaluate(`(() => {
      const el = document.querySelector(${JSON.stringify(selector)})
      if (!el) return false
      el.click()
      return true
    })()`)
    const clickButtonText = async (container, text) => evaluate(`(() => {
      const root = document.querySelector(${JSON.stringify(container)})
      if (!root) return false
      const el = [...root.querySelectorAll('button')].find(button => button.textContent.trim() === ${JSON.stringify(text)})
      if (!el) return false
      el.click()
      return true
    })()`)
    const clickTab = async label => clickButtonText('.inspector-tabs', label)
    const clickRow = async needle => evaluate(`(() => {
      const row = [...document.querySelectorAll('.session-row')].find(item => (item.title || '').includes(${JSON.stringify(needle)}))
      if (!row) return false
      row.click()
      return true
    })()`)
    const selectedTitle = () => evaluate(`document.querySelector('.chat-title')?.textContent ?? ''`)
    const selectedSubtitle = () => evaluate(`document.querySelector('.chat-subtitle')?.textContent ?? ''`)
    const textOf = selector => evaluate(`document.querySelector(${JSON.stringify(selector)})?.textContent ?? ''`)
    const fillComposer = text => evaluate(`(() => {
      const input = document.querySelector('#composer-input')
      if (!input) return false
      input.value = ${JSON.stringify(text)}
      input.dispatchEvent(new Event('input', { bubbles: true }))
      return true
    })()`)
    const submitLogin = async value => evaluate(`(() => {
      const input = document.getElementById('login-token')
      if (!input) return false
      input.value = ${JSON.stringify(value)}
      document.querySelector('.login-card').requestSubmit()
      return true
    })()`)
    const clearFocus = () => evaluate(`document.activeElement?.blur?.(); document.querySelector('.transcript').scrollTop = 0; document.querySelector('.sidebar-scroll').scrollTop = 0; true`)
    const screenshot = async name => {
      await clearFocus()
      await sleep(180)
      const shot = await cdp.send('Page.captureScreenshot', { format: 'png', fromSurface: true })
      const path = join(SCREENSHOTS, name)
      writeFileSync(path, Buffer.from(shot.data, 'base64'))
      return path
    }
    const checkNoSecretsInPageStorage = async label => {
      const state = await evaluate(`({
        local: localStorage.length,
        session: sessionStorage.length,
        cookie: document.cookie,
        href: location.href,
        html: document.documentElement?.outerHTML ?? ''
      })`)
      check(`${label}: storage/cookie пусты`, state.local === 0 && state.session === 0 && state.cookie === '')
      check(`${label}: token не в URL и DOM`, !state.href.includes(token) && !state.html.includes(token))
    }

    await cdp.send('Page.navigate', { url: `${origin}/r9/` })
    check('страница R9 загрузилась', await waitFor(`document.readyState === 'complete' && Boolean(document.querySelector('.login-card'))`))
    check('экран входа показан, сессии не загружены', await evaluate(`document.querySelector('.r9-shell')?.dataset.phase === 'login' && document.querySelectorAll('.session-row').length === 0`))
    check('экран входа: пароль и подсказка', await evaluate(`document.querySelector('#login-token')?.type === 'password' && document.querySelector('.login-copy')?.textContent.includes('только в памяти')`))

    // 401 path: wrong token is rejected and cleared; the login screen remains.
    await submitLogin('not-a-valid-fixture-token')
    check('неверный токен отклонён (401)', await waitFor(`document.querySelector('.login-error') && !document.querySelector('.login-error').hidden && document.querySelector('.r9-shell').dataset.phase === 'login'`))
    check('ошибка 401 не раскрывает токен', await evaluate(`!document.body.textContent.includes('not-a-valid-fixture-token')`))

    await submitLogin(token)
    check('область сессий загрузилась после входа', await waitFor(`document.querySelector('.r9-shell')?.dataset.phase === 'ready' && document.querySelectorAll('.session-row').length === 7`, 20000))
    check('подключение к Core показано', await waitFor(`document.querySelector('.conn-label')?.textContent === 'Core доступен'`))
    await checkNoSecretsInPageStorage('после входа')
    check('пароль очищен после входа', await evaluate(`document.querySelector('#login-token')?.value === ''`))

    // Exact SessionRef rows: same native id in two installations is distinct.
    const rows = await evaluate(`[...document.querySelectorAll('.session-row')].map(row => ({ title: row.title, key: row.dataset.sessionKey }))`)
    const duplicateRows = rows.filter(row => row.title.includes('ses_review'))
    check('дубликат native_session_id показан двумя строками', duplicateRows.length === 2 && duplicateRows[0].key !== duplicateRows[1].key)
    check('duplicate rows различают установки', duplicateRows.some(row => row.title.includes('dsh-fixture')) && duplicateRows.some(row => row.title.includes('pi-fixture')))
    check('рабочие пространства сгруппированы', await evaluate(`document.querySelectorAll('.workspace-head').length === 4`))

    await clickRow('ses_audit · dsh-fixture')
    check('выбрана точная сессия ses_audit', await waitFor(`document.querySelector('.chat-title')?.textContent === 'ses_audit' && document.querySelector('.chat-subtitle')?.textContent.includes('dsh-fixture')`))
    check('история и code block загружены', await waitFor(`document.querySelectorAll('.transcript .message').length >= 2 && Boolean(document.querySelector('.transcript .code-block'))`))
    check('история показывает markdown-заголовок и список', await evaluate(`Boolean(document.querySelector('.transcript .md-h')) && document.querySelectorAll('.transcript .md-list li').length >= 3`))
    check('code block: язык, нумерация строк, копирование', await evaluate(`document.querySelector('.transcript .code-lang')?.textContent === 'json' && document.querySelectorAll('.transcript .code-line').length === 6 && document.querySelector('.transcript .line-no')?.textContent === '1' && Boolean(document.querySelector('.transcript .copy-btn'))`))
    check('история не содержит чужих сообщений', await evaluate(`!document.querySelector('.transcript').textContent.includes('ses_review') && !document.querySelector('.transcript').textContent.includes('другая установка')`))

    // Explicit single-shot task submit on the granted session.
    check('composer заблокирован без текста', await evaluate(`document.querySelector('#composer-input').disabled === false && document.querySelector('.send-btn').disabled === true`))
    await fillComposer('Проверка отправки из R9')
    check('composer разрешает явную отправку', await waitFor(`!document.querySelector('.send-btn').disabled`))
    await clickSelector('.send-btn')
    check('задача completed подтверждена API', await waitFor(`!document.querySelector('.task-status').hidden && document.querySelector('.task-status')?.textContent.includes('completed')`, 20000))
    check('поле ввода очищено после completed', await evaluate(`document.querySelector('#composer-input').value === '' && document.querySelector('.send-btn').disabled === true`))

    // Same native id, other installation: session switches exactly; read-only.
    await clickRow('ses_review · pi-fixture')
    check('переключение на duplicate pi-сессию меняет адрес', await waitFor(`document.querySelector('.chat-title')?.textContent === 'ses_review' && document.querySelector('.chat-subtitle')?.textContent.includes('proj-pi · pi · pi-fixture')`))
    check('старый transcript очищен при переключении', await waitFor(`document.querySelector('.transcript')?.textContent.includes('другая установка') && !document.querySelector('.transcript').textContent.includes('Проверил нормализацию')`))
    check('read-only: capability session.send не подтверждён', await evaluate(`document.querySelector('#composer-input').disabled === true && document.querySelector('.send-btn').disabled === true && document.querySelector('#permission-pill')?.textContent.includes('Только чтение')`))

    // XSS text is rendered as text while switching to a supported-history session.
    await clickRow('ses_review · dsh-fixture')
    check('XSS-payload показан текстом без исполнения', await waitFor(`document.querySelector('.transcript')?.textContent.includes('Небезопасный текст')`))
    check('XSS: нет созданных img/script/b в истории', await evaluate(`document.querySelectorAll('.transcript img, .transcript script, .transcript b').length === 0 && document.querySelector('.transcript').textContent.includes('<img src=x onerror=alert(1)>') && document.querySelector('.transcript').textContent.includes('<script>alert(2)</script>')`))

    // Explicit submit without a scoped grant: Core returns a bare 403 (no TaskRecord).
    // A bare status is not proof of non-dispatch, so only this exact payload is blocked.
    await fillComposer('denied without grant')
    check('review: отправка доступна до проверки Core', await waitFor(`!document.querySelector('.send-btn').disabled`))
    await clickSelector('.send-btn')
    check('403: UI показывает отказ, блокирует только точный payload и оставляет composer доступным для другого текста', await waitFor(`document.querySelector('#permission-pill')?.textContent.includes('Повтор заблокирован') && document.querySelector('#composer-input').disabled === false && document.querySelector('.send-btn').disabled === true`, 15000))
    check('403: показана причина и неподтверждённый исход без automatic retry', await evaluate(`document.querySelector('.task-status')?.textContent.includes('Отправка отклонена Core') && document.querySelector('.task-status')?.textContent.includes('Исход не подтверждён')`))
    await fillComposer('different payload after 403')
    check('403: genuinely different payload remains allowed', await waitFor(`!document.querySelector('.send-btn').disabled`))
    await fillComposer('denied without grant')
    check('403: exact payload is blocked again', await waitFor(`document.querySelector('.send-btn').disabled === true && document.querySelector('#permission-pill')?.textContent.includes('Повтор заблокирован')`))
    const tasksAfterDenied = await api(origin, token, 'GET', '/v1/tasks?limit=20')
    check('403 fixture: no TaskRecord persisted (UI still keeps exact payload fail-closed)', tasksAfterDenied.status === 200 && tasksAfterDenied.json.items.length === 1 && tasksAfterDenied.json.items[0].state === 'completed', `tasks=${tasksAfterDenied.status}/${tasksAfterDenied.json?.items?.length}`)

    // Read-only session with supported history.
    await clickRow('ses_pi · pi-fixture')
    check('read-only сессия показывает свою историю', await waitFor(`document.querySelector('.chat-title')?.textContent === 'ses_pi' && document.querySelector('.transcript')?.textContent.includes('Интерфейс остаётся полезным только для чтения')`))
    check('read-only сессия: composer disabled', await evaluate(`document.querySelector('#composer-input').disabled === true && document.querySelector('.send-btn').disabled === true`))

    // DSH mixed/web unsupported history: explicit reason, not an empty chat.
    await clickRow('ses_web · pi-fixture')
    check('unsupported history: причина показана', await waitFor(`document.querySelector('.chat-title')?.textContent === 'ses_web' && document.querySelector('.transcript')?.textContent.includes('История недоступна для этой сессии')`))
    check('unsupported history: не пустой чат', await evaluate(`document.querySelector('.transcript')?.textContent.includes('history.read') && document.querySelector('.transcript')?.textContent.includes('не подменяется метаданными') && document.querySelectorAll('.transcript .message').length === 0`))

    // accepted:false / HTTP 502 unknown must never auto-retry same request.
    await clickRow('ses_unknown · codex-fixture')
    check('unknown-сессия загрузила историю', await waitFor(`document.querySelector('.chat-title')?.textContent === 'ses_unknown' && document.querySelector('.transcript')?.textContent.includes('accepted:false')`))
    await fillComposer('unknown outcome request')
    await waitFor(`!document.querySelector('.send-btn').disabled`)
    await clickSelector('.send-btn')
    check('accepted:false показан как unknown (не success)', await waitFor(`!document.querySelector('.task-status').hidden && document.querySelector('.task-status')?.textContent.includes('Исход неизвестен')`, 15000))
    check('unknown: повтор заблокирован, поле можно исправить', await evaluate(`document.querySelector('#permission-pill')?.textContent.includes('Повтор заблокирован') && document.querySelector('.send-btn').disabled === true && document.querySelector('#composer-input').disabled === false`))
    await fillComposer('другой текст после unknown')
    check('unknown: другой текст разрешён без снятия блокировки исходного', await waitFor(`!document.querySelector('.send-btn').disabled && !document.querySelector('#permission-pill')?.textContent.includes('Повтор заблокирован')`))
    await fillComposer('unknown outcome request')
    check('unknown: возврат к тому же тексту снова заблокирован', await waitFor(`document.querySelector('.send-btn').disabled === true && document.querySelector('#permission-pill')?.textContent.includes('Повтор заблокирован')`))
    const tasksAfterUnknown = await api(origin, token, 'GET', '/v1/tasks?limit=20')
    const unknownTasks = tasksAfterUnknown.json.items.filter(item => item.task.session_ref.native_session_id === 'ses_unknown')
    check('unknown: задача сохранена один раз', tasksAfterUnknown.status === 200 && unknownTasks.length === 1 && unknownTasks[0].state === 'unknown', `unknown=${unknownTasks.length}`)
    await sleep(700)

    // Inspector: fixture approvals exact-identity filter.
    await clickRow('ses_audit · dsh-fixture')
    check('возврат на ses_audit', await waitFor(`document.querySelector('.chat-title')?.textContent === 'ses_audit'`))
    const closedChatWidth = await evaluate(`document.querySelector('.chat-pane').getBoundingClientRect().width`)
    await clickSelector('.chat-header-actions [data-action="toggle-inspector"]')
    check('inspector открыт по запросу', await waitFor(`document.querySelector('.inspector')?.hidden === false`))
    const desktopGeometry = await evaluate(`(() => {
      const rect = selector => {
        const r = document.querySelector(selector).getBoundingClientRect()
        return { left: r.left, right: r.right, top: r.top, bottom: r.bottom, width: r.width, height: r.height }
      }
      const chat = rect('.chat-pane')
      const transcript = rect('.transcript')
      const composer = rect('.composer-wrap')
      const inspector = rect('.inspector')
      const close = rect('.inspector-head button')
      return {
        chat, transcript, composer, inspector, close,
        innerWidth, innerHeight,
        chatClientWidth: document.querySelector('.chat-pane').clientWidth,
        chatScrollWidth: document.querySelector('.chat-pane').scrollWidth,
        inspectorPosition: getComputedStyle(document.querySelector('.inspector')).position,
      }
    })()`)
    check('desktop: inspector в отдельной колонке и не перекрывает чат', desktopGeometry.inspector.left >= desktopGeometry.chat.right - 1 && desktopGeometry.inspector.right <= desktopGeometry.innerWidth + 1 && desktopGeometry.inspector.height > 200 && desktopGeometry.inspectorPosition === 'relative', JSON.stringify(desktopGeometry))
    check('desktop: открытие inspector сужает чат и резервирует ширину', desktopGeometry.chat.width < closedChatWidth - 120 && desktopGeometry.chat.width > 250, `closed=${closedChatWidth} open=${desktopGeometry.chat.width}`)
    check('desktop: transcript/composer не обрезаны и не заходят под inspector', desktopGeometry.transcript.right <= desktopGeometry.chat.right + 1 && desktopGeometry.composer.right <= desktopGeometry.chat.right + 1 && desktopGeometry.transcript.left >= desktopGeometry.chat.left - 1 && desktopGeometry.composer.bottom <= desktopGeometry.innerHeight + 1 && desktopGeometry.chatScrollWidth <= desktopGeometry.chatClientWidth + 1, JSON.stringify({ transcript: desktopGeometry.transcript, composer: desktopGeometry.composer, chat: desktopGeometry.chat, scroll: [desktopGeometry.chatScrollWidth, desktopGeometry.chatClientWidth] }))
    check('desktop: кнопка закрытия inspector видна внутри карточки', desktopGeometry.close.left >= desktopGeometry.inspector.left && desktopGeometry.close.right <= desktopGeometry.inspector.right + 1 && desktopGeometry.close.top >= desktopGeometry.inspector.top)
    await clickTab('Разрешения и события')
    check('fixture approvals/questions загружены', await waitFor(`document.querySelector('.inspector-body')?.textContent.includes('fixture approval: проверить контракт истории') && document.querySelector('.inspector-body')?.textContent.includes('fixture question: какой объём проверки?')`, 10000))
    check('approvals помечены fixture и native NOT VERIFIED', await evaluate(`document.querySelector('.inspector-body')?.textContent.includes('Native approvals NOT VERIFIED') && document.querySelector('.inspector-body')?.textContent.includes('native_applied: false')`))
    check('audit inspector не показывает approval другой сессии', await evaluate(`!document.querySelector('.inspector-body').textContent.includes('отправка задачи в dsh-сессию')`))
    await clickTab('Модели')
    check('models UNSUPPORTED без выдуманного picker', await waitFor(`document.querySelector('.inspector-body')?.textContent.includes('Выбор модели не поддерживается') && document.querySelector('.inspector-body')?.textContent.includes('UNSUPPORTED')`))
    check('models: нет select и ложных опций', await evaluate(`document.querySelectorAll('.inspector-body select').length === 0 && document.querySelectorAll('.inspector-body option').length === 0`))
    await clickTab('Отмена задачи')
    check('cancel UNSUPPORTED без ложной кнопки', await waitFor(`document.querySelector('.inspector-body')?.textContent.includes('Отмена задачи не поддерживается')`))
    check('cancel: кнопки отмены нет', await evaluate(`[...document.querySelectorAll('.inspector-body button')].every(button => !button.textContent.includes('Отменить'))`))

    // Exact full SessionRef filtering: Core returns same native_id approvals,
    // UI must drop the other installation's record.
    await clickRow('ses_review · pi-fixture')
    await clickTab('Разрешения и события')
    check('pi duplicate: permissions не содержат dsh approval', await waitFor(`document.querySelector('.chat-title')?.textContent === 'ses_review' && document.querySelector('.inspector-body') && !document.querySelector('.inspector-body').textContent.includes('отправка задачи в dsh-сессию')`, 10000))
    check('pi duplicate: approvals пусты после exact-фильтра', await evaluate(`document.querySelector('.inspector-body')?.textContent.includes('Fixture approvals для этой сессии отсутствуют')`))

    // Observer attach/poll shows events; detach releases only our HTTP handle.
    await clickRow('ses_audit · dsh-fixture')
    check('снова audit для наблюдателя', await waitFor(`document.querySelector('.chat-title')?.textContent === 'ses_audit'`))
    await clickTab('Активность')
    check('вкладка активности открылась', await waitFor(`document.querySelector('.inspector-body')?.textContent.includes('Только observe')`))
    await clickButtonText('.inspector-body', 'Наблюдать (observe)')
    check('наблюдение получило событие и закрылось', await waitFor(`document.querySelector('.inspector-body')?.textContent.includes('События наблюдения (1)') && document.querySelector('.inspector-body')?.textContent.includes('att-') && document.querySelector('.inspector-body')?.textContent.includes('closed')`, 15000))
    check('наблюдение показывает event kind=session', await evaluate(`[...document.querySelectorAll('.inspector-body .event-row')].some(row => row.textContent.includes('session'))`))
    check('наблюдение: нет управления внешним агентом', await evaluate(`document.querySelector('.inspector-body')?.textContent.includes('не управляет внешним агентом')`))
    await clickButtonText('.inspector-body', 'Отсоединить')
    check('detach переводит наблюдение в idle', await waitFor(`document.querySelector('.inspector-body')?.textContent.includes('idle')`, 10000))

    // Keyboard, theme, density and responsive layout.
    await evaluate(`window.dispatchEvent(new KeyboardEvent('keydown', { key: 'k', ctrlKey: true, bubbles: true }))`)
    check('Ctrl+K фокусирует поиск', await waitFor(`document.activeElement === document.querySelector('.search-input')`))
    await evaluate(`document.activeElement.blur()`)
    await evaluate(`window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }))`)
    check('Escape закрывает inspector и возвращает фокус на триггер', await waitFor(`document.querySelector('.inspector')?.hidden === true && document.activeElement?.dataset?.action === 'toggle-inspector'`))
    check('тема переключается на light и обратно', await (async () => {
      await clickSelector('[data-action="toggle-theme"]')
      if (!await waitFor(`document.querySelector('.r9-shell')?.dataset.theme === 'light'`)) return false
      await clickSelector('[data-action="toggle-theme"]')
      return waitFor(`document.querySelector('.r9-shell')?.dataset.theme === 'dark'`)
    })())
    check('плотность переключается на compact и обратно', await (async () => {
      await clickSelector('[data-action="toggle-density"]')
      if (!await waitFor(`document.querySelector('.r9-shell')?.dataset.density === 'compact'`)) return false
      await clickSelector('[data-action="toggle-density"]')
      return waitFor(`document.querySelector('.r9-shell')?.dataset.density === 'comfortable'`)
    })())
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: 800, height: 700, deviceScaleFactor: 1, mobile: false })
    await sleep(200)
    const narrow = await evaluate(`({
      innerWidth: window.innerWidth,
      media900: matchMedia('(max-width: 900px)').matches,
      mobileDisplay: getComputedStyle(document.querySelector('.mobile-only')).display,
      sidebarPosition: getComputedStyle(document.querySelector('.sidebar')).position,
      sidebarDisplay: getComputedStyle(document.querySelector('.sidebar')).display,
      mobileCount: document.querySelectorAll('.mobile-only').length,
    })`)
    check('узкий экран включает мобильную навигацию', (narrow.mobileDisplay === 'inline-grid' || narrow.mobileDisplay === 'grid') && narrow.sidebarPosition === 'absolute', JSON.stringify(narrow))
    await clickSelector('.chat-header-actions [data-action="toggle-inspector"]')
    await waitFor(`document.querySelector('.inspector')?.hidden === false`)
    const mobileGeometry = await evaluate(`(() => {
      const el = document.querySelector('.inspector')
      const r = el.getBoundingClientRect()
      return {
        left: r.left, right: r.right, top: r.top, bottom: r.bottom, width: r.width, height: r.height,
        innerWidth, innerHeight,
        position: getComputedStyle(el).position,
        role: el.getAttribute('role'),
        modal: el.getAttribute('aria-modal'),
        activeIsClose: document.activeElement === el.querySelector('.inspector-head button'),
        inInspector: el.contains(document.activeElement),
      }
    })()`)
    check('mobile: inspector показан оверлеем в пределах вьюпорта', mobileGeometry.position === 'absolute' && mobileGeometry.left >= 0 && mobileGeometry.right <= mobileGeometry.innerWidth + 1 && mobileGeometry.top >= 0 && mobileGeometry.bottom <= mobileGeometry.innerHeight + 1 && mobileGeometry.width > 200 && mobileGeometry.height > 200, JSON.stringify(mobileGeometry))
    check('mobile: inspector имеет role=dialog/aria-modal и получает фокус', mobileGeometry.role === 'dialog' && mobileGeometry.modal === 'true' && mobileGeometry.activeIsClose && mobileGeometry.inInspector, JSON.stringify(mobileGeometry))
    const trapped = await evaluate(`(() => {
      const inspector = document.querySelector('.inspector')
      const before = document.activeElement
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', bubbles: true, cancelable: true }))
      const after = document.activeElement
      return { moved: after !== before, inside: inspector.contains(after), tag: after?.tagName ?? '', text: after?.textContent?.slice(0, 30) ?? '' }
    })()`)
    check('mobile: Tab удерживается внутри inspector', trapped.moved && trapped.inside, JSON.stringify(trapped))
    const escaped = await evaluate(`(() => {
      window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }))
      const inspector = document.querySelector('.inspector')
      return {
        hidden: inspector.hidden,
        role: inspector.getAttribute('role'),
        modal: inspector.getAttribute('aria-modal'),
        action: document.activeElement?.dataset?.action ?? '',
      }
    })()`)
    check('mobile: Escape закрывает inspector и возвращает фокус на триггер', escaped.hidden === true && escaped.role === null && escaped.modal === null && escaped.action === 'toggle-inspector', JSON.stringify(escaped))
    await cdp.send('Emulation.setDeviceMetricsOverride', { width: VIEWPORT.width, height: VIEWPORT.height, deviceScaleFactor: 1, mobile: false })
    check('широкий экран возвращает layout', await waitFor(`getComputedStyle(document.querySelector('.sidebar')).position !== 'absolute'`))

    // Visual snapshots: dark with inspector open, light with inspector closed,
    // plus the honest unsupported-history state (synthetic fixture data only).
    await clickRow('ses_audit · dsh-fixture')
    await waitFor(`document.querySelector('.chat-title')?.textContent === 'ses_audit'`)
    if (await evaluate(`document.querySelector('.r9-shell')?.dataset.theme !== 'dark'`)) await clickSelector('[data-action="toggle-theme"]')
    if (await evaluate(`document.querySelector('.inspector')?.hidden !== false`)) await clickSelector('.chat-header-actions [data-action="toggle-inspector"]')
    await clickTab('Сессия')
    await waitFor(`document.querySelector('.inspector')?.hidden === false`)
    const darkPath = await screenshot('r9-dark-inspector.png')
    check('снимок dark+inspector сохранён', existsSync(darkPath), darkPath)

    await clickSelector('[data-action="toggle-theme"]')
    await waitFor(`document.querySelector('.r9-shell')?.dataset.theme === 'light'`)
    if (await evaluate(`document.querySelector('.inspector')?.hidden === false`)) await clickSelector('[data-action="close-inspector"]')
    await waitFor(`document.querySelector('.inspector')?.hidden === true`)
    const lightPath = await screenshot('r9-light-closed.png')
    check('снимок light+closed сохранён', existsSync(lightPath), lightPath)

    await clickRow('ses_web · pi-fixture')
    check('unsupported-состояние для снимка', await waitFor(`document.querySelector('.chat-title')?.textContent === 'ses_web' && document.querySelector('.transcript')?.textContent.includes('История недоступна для этой сессии')`))
    const unsupportedPath = await screenshot('r9-unsupported-history.png')
    check('снимок unsupported сохранён', existsSync(unsupportedPath), unsupportedPath)

    // Logout clears token and all selected-session data from the page.
    await clickSelector('[data-action="logout"]')
    check('logout возвращает экран входа', await waitFor(`document.querySelector('.r9-shell')?.dataset.phase === 'login' && document.querySelector('.login-card')`))
    check('logout очищает сессии и историю из DOM', await evaluate(`document.querySelectorAll('.session-row').length === 0 && !document.querySelector('.transcript').textContent.includes('fixture')`))
    await checkNoSecretsInPageStorage('после logout')

    // Network and exception audit for the whole browser run.
    const networkEvents = cdp.events.filter(event => event.method === 'Network.requestWillBeSent')
    const urls = networkEvents.map(event => event.params.request.url)
    const external = urls.filter(url => !url.startsWith(`${origin}/`) && url !== `${origin}` && url !== 'about:blank')
    check('страница не делала внешних сетевых запросов', external.length === 0, external.slice(0, 3).join(', '))
    check('токен не попадал в URL запросов', urls.every(url => !url.includes(token) && !url.includes('token=')))
    const taskPosts = networkEvents.filter(event => event.params.request.method === 'POST' && new URL(event.params.request.url).pathname === '/v1/tasks')
    check('ровно три явных POST /v1/tasks (без автоповтора)', taskPosts.length === 3, `count=${taskPosts.length}`)
    const exceptions = cdp.events.filter(event => event.method === 'Runtime.exceptionThrown')
    check('в браузере нет необработанных JS-исключений', exceptions.length === 0, exceptions.map(event => event.params.exceptionDetails.text).join(' | '))

    const finalTasks = await api(origin, token, 'GET', '/v1/tasks?limit=20')
    check('итоговый список задач: completed + unknown', finalTasks.status === 200 && finalTasks.json.items.length === 2 && finalTasks.json.items.some(item => item.state === 'completed') && finalTasks.json.items.some(item => item.state === 'unknown'), `items=${finalTasks.json?.items?.length}`)
  } finally {
    try { if (cdp) cdp.socket.close() } catch { /* ignore */ }
    try { if (target?.id) await httpRequest(`http://127.0.0.1:${CDP_PORT}/json/close/${target.id}`, 'GET') } catch { /* ignore */ }
    try { chrome.kill('SIGTERM') } catch { /* ignore */ }
    try { daemon.kill('SIGTERM') } catch { /* ignore */ }
    await sleep(300)
    try { chrome.kill('SIGKILL') } catch { /* ignore */ }
    try { daemon.kill('SIGKILL') } catch { /* ignore */ }
  }
}

let failure = null
try {
  await main()
} catch (error) {
  failure = error
  check('браузерный прогон завершился без инфраструктурного исключения', false, error.message)
}

const passed = failure === null && results.every(Boolean)
console.log(`\n${passed ? 'R9 BROWSER OK' : 'R9 BROWSER FAILED'} (${results.filter(Boolean).length}/${results.length})`)
if (!passed && failure) console.log(failure.stack ?? String(failure))
process.exit(passed ? 0 : 1)
