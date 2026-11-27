// E2E смены модели: история сессии должна пережить перезапуск dsh.
// Первый ход даёт ответ, затем модель меняется, второй запрос к апстриму
// обязан содержать первый ход в messages.
import { spawn } from 'node:child_process'
import { createServer } from 'node:http'
import { mkdtempSync, mkdirSync, readFileSync, readdirSync, writeFileSync, chmodSync, cpSync, rmSync, symlinkSync, existsSync } from 'node:fs'
import { join, dirname } from 'node:path'
import { tmpdir, homedir } from 'node:os'
import { fileURLToPath } from 'node:url'
import { resolveWs } from '../src/web.mjs'

const here = dirname(fileURLToPath(import.meta.url))
const PORT = Number(process.env.MS_PORT ?? (42300 + (process.pid % 300)))
const MOCK_PORT = Number(process.env.MS_MOCK_PORT ?? (PORT + 1))
const ROOT = mkdtempSync(join(tmpdir(), 'dsh-wsl-ms-'))
const STATE = join(ROOT, 'state')
const REAL_HOME = join(homedir(), '.dsh')
const TEST_HOME = join(ROOT, 'home')
const results = []
const check = (name, ok, detail = '') => {
  results.push(ok)
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${detail ? ' — ' + detail : ''}`)
}
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms))

const sse = chunk => 'data: ' + JSON.stringify(chunk) + '\n\n'
const bodies = []
const mock = createServer((req, res) => {
  let body = ''
  req.on('data', chunk => { body += chunk })
  req.on('end', () => {
    let parsed = {}
    try { parsed = JSON.parse(body) } catch {}
    bodies.push(parsed)
    res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' })
    const base = { id: `ms-${bodies.length}`, object: 'chat.completion.chunk', created: bodies.length, model: 'mock' }
    const text = bodies.length === 1 ? 'запомнил 42' : 'проверка'
    res.write(sse({ ...base, choices: [{ index: 0, delta: { role: 'assistant', content: text }, finish_reason: null }] }))
    res.write(sse({ ...base, choices: [{ index: 0, delta: {}, finish_reason: 'stop' }] }))
    res.end('data: [DONE]\n\n')
  })
})
await new Promise(resolve => mock.listen(MOCK_PORT, '127.0.0.1', resolve))

mkdirSync(TEST_HOME, { recursive: true })
// Профиль копируем и добавляем вторую модель: смена модели должна быть реальной.
cpSync(join(REAL_HOME, 'profiles', 'dsh-wsl'), join(TEST_HOME, 'profiles', 'dsh-wsl'), { recursive: true, verbatimSymlinks: true })
const patchFile = join(TEST_HOME, 'profiles', 'dsh-wsl', 'cordis.patch.yml')
const patch = readFileSync(patchFile, 'utf8')
writeFileSync(patchFile, patch
  .replace('baseURL: http://127.0.0.1:41800/v1', `baseURL: http://127.0.0.1:${PORT}/v1`)
  .replace('          - id: dsh-wsl-test', '          - id: dsh-wsl-test\n          - id: dsh-wsl-test-2'))
for (const file of ['AGENTS.md', '.credentials.yaml']) {
  if (existsSync(join(REAL_HOME, file))) symlinkSync(join(REAL_HOME, file), join(TEST_HOME, file))
}

const daemon = spawn(process.execPath, [join(here, '..', 'src', 'server.mjs')], {
  env: {
    ...process.env, HARNESSPORT_PORT: String(PORT), HARNESSPORT_HOME: STATE, DSH_HOME: TEST_HOME,
    HARNESSPORT_UPSTREAM_BASE: `http://127.0.0.1:${MOCK_PORT}/v1`,
    HARNESSPORT_UPSTREAM_KEY: 'mock-real-key',
    HARNESSPORT_PROVIDER: 'dsh-wsl-gw',
    HARNESSPORT_MODEL: 'dsh-wsl-test',
    HARNESSPORT_MODELS: 'dsh-wsl-test,dsh-wsl-test-2',
  },
  stdio: ['ignore', 'pipe', 'pipe'],
})
let logs = ''
daemon.stdout.on('data', chunk => { logs += chunk })
daemon.stderr.on('data', chunk => { logs += chunk })

const { WebSocket } = resolveWs()
const messages = []
const waitFor = async (predicate, timeoutMs = 30000) => {
  const deadline = Date.now() + timeoutMs
  while (Date.now() < deadline) {
    if (predicate()) return true
    await sleep(100)
  }
  return false
}

try {
  for (let i = 0; i < 100 && !logs.includes('listening'); i++) await sleep(100)
  check('демон поднялся', logs.includes('listening'))
  const token = readFileSync(join(STATE, 'token'), 'utf8').trim()
  const socket = new WebSocket(`ws://127.0.0.1:${PORT}/`, {
    headers: { Origin: `http://127.0.0.1:${PORT}`, Cookie: `harnessport_token=${token}` },
  })
  socket.on('message', data => { try { messages.push(JSON.parse(String(data))) } catch {} })
  await waitFor(() => messages.some(message => message.type === 'ready'))
  check('ready получен', messages.some(message => message.type === 'ready'))

  socket.send(JSON.stringify({ type: 'prompt', text: 'запомни число 42' }))
  check('первый ход завершён', await waitFor(() => messages.some(message => message.type === 'final'), 60000))
  const firstBody = bodies[0]
  check('первый запрос ушёл в апстрим', Boolean(firstBody), String(bodies.length))

  socket.send(JSON.stringify({ type: 'model', model: 'dsh-wsl-test-2' }))
  check('модель переключена', await waitFor(() => messages.filter(message => message.type === 'ready').length >= 2, 60000))
  check('resume сессии в логе', logs.includes('сессия возобновлена'))

  // Сбой resume (не «сессии нет») обязан дойти до клиента, а не потеряться.
  const sessionId = messages.find(message => message.type === 'session')?.sessionId
  const stored = join(TEST_HOME, 'sessions')
  const broken = existsSync(stored)
    ? readdirSync(stored, { recursive: true })
      .map(entry => join(stored, String(entry)))
      .find(path => path.includes(sessionId) && path.endsWith('.jsonl.zstd'))
    : undefined
  // Права снимаем с каталога сессии: resume упадёт не «not found», а EACCES.
  const sessionDir = broken ? dirname(broken) : undefined
  if (sessionDir) chmodSync(sessionDir, 0o000)
  check('данные сессии повреждены для теста', Boolean(broken), String(broken))
  // Текущая модель — test-2, поэтому переключаем на test: иначе switch не выполнится.
  socket.send(JSON.stringify({ type: 'model', model: 'dsh-wsl-test' }))
  const surfaced = await waitFor(() => messages.some(message => message.type === 'error' && /resume|session|json|parse|EACCES|permission/i.test(message.message ?? '')), 60000)
  check('сбой resume показан клиенту', surfaced, messages.filter(message => message.type === 'error').map(message => message.message).join(' | ').slice(0, 160))
  if (sessionDir) chmodSync(sessionDir, 0o755)
  socket.send(JSON.stringify({ type: 'model', model: 'dsh-wsl-test-2' }))
  await waitFor(() => messages.filter(message => message.type === 'ready').length >= 3, 60000)

  socket.send(JSON.stringify({ type: 'prompt', text: 'что я просил запомнить?' }))
  check('второй ход завершён', await waitFor(() => messages.filter(message => message.type === 'final').length >= 2, 60000))
  const secondBody = bodies[1] ?? {}
  const serialized = JSON.stringify(secondBody.messages ?? [])
  check('история первого хода в новом запросе', serialized.includes('запомни число 42'), serialized.slice(0, 120))
  check('ответ первого хода тоже в истории', serialized.includes('запомнил 42'))
  socket.close()
} catch (error) {
  console.log('MS ERROR:', error.message)
  results.push(false)
} finally {
  daemon.kill('SIGTERM')
  mock.close()
  await sleep(500)
  rmSync(ROOT, { recursive: true, force: true })
}

const passed = results.every(Boolean)
console.log(`\n${passed ? 'MODEL-SWITCH OK' : 'MODEL-SWITCH FAILED'} (${results.filter(Boolean).length}/${results.length})`)
if (!passed) console.log('\n--- daemon ---\n' + logs.split('\n').slice(-20).join('\n'))
process.exit(passed ? 0 : 1)
