// Локальная подача ключа апстрима: env, файл 0600, отказ на чужих правах.
import { spawn } from 'node:child_process'
import { mkdtempSync, mkdirSync, writeFileSync, chmodSync, rmSync } from 'node:fs'
import { join, dirname } from 'node:path'
import { tmpdir } from 'node:os'
import { fileURLToPath } from 'node:url'
import { loadUpstreamKey } from '../src/upstream.mjs'

const here = dirname(fileURLToPath(import.meta.url))
const ROOT = mkdtempSync(join(tmpdir(), 'dsh-wsl-key-'))
const STATE = join(ROOT, 'state')
mkdirSync(STATE, { recursive: true })
const results = []
const check = (name, ok, detail = '') => {
  results.push(ok)
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${detail ? ' — ' + detail : ''}`)
}
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms))
const children = []
process.on('exit', () => {
  for (const child of children) { try { child.kill('SIGTERM') } catch {} }
  try { rmSync(ROOT, { recursive: true, force: true }) } catch {}
})

const envKey = process.env.HARNESSPORT_UPSTREAM_KEY
const envFile = process.env.HARNESSPORT_UPSTREAM_KEY_FILE
delete process.env.HARNESSPORT_UPSTREAM_KEY
delete process.env.HARNESSPORT_UPSTREAM_KEY_FILE

const keyFile = join(STATE, 'upstream.key')
check('пусто без env и файла', loadUpstreamKey(STATE) === '')

writeFileSync(keyFile, 'file-secret\n', { mode: 0o600 })
check('файл 0600 читается', loadUpstreamKey(STATE) === 'file-secret')

chmodSync(keyFile, 0o644)
let refused = false
try { loadUpstreamKey(STATE) } catch (error) { refused = /0600/.test(error.message) }
check('права 0644 → отказ', refused)

process.env.HARNESSPORT_UPSTREAM_KEY = 'env-secret'
check('env важнее файла', loadUpstreamKey(STATE) === 'env-secret')
delete process.env.HARNESSPORT_UPSTREAM_KEY

function spawnServer(port, home, keyPath) {
  const child = spawn(process.execPath, [join(here, '..', 'src', 'server.mjs')], {
    env: {
      ...process.env, HARNESSPORT_PORT: String(port), HARNESSPORT_HOME: home,
      HARNESSPORT_UPSTREAM_KEY_FILE: keyPath,
    },
    stdio: ['ignore', 'pipe', 'pipe'],
  })
  children.push(child)
  let logs = ''
  child.stdout.on('data', chunk => { logs += chunk })
  child.stderr.on('data', chunk => { logs += chunk })
  return { child, get logs() { return logs } }
}

// Плохие права: демон обязан отказаться до listen.
const bad = spawnServer(41831, join(ROOT, 'bad-state'), keyFile)
const badCode = await Promise.race([
  new Promise(resolve => bad.child.on('exit', resolve)),
  sleep(5000).then(() => 'timeout'),
])
check('старт с 0644 → exit 1 + FATAL', badCode === 1 && /FATAL/.test(bad.logs), bad.logs.trim().split('\n').at(-1))

// Хороший файл: демон поднимается.
const goodFile = join(ROOT, 'good.key')
writeFileSync(goodFile, 'good-secret\n', { mode: 0o600 })
const good = spawnServer(41832, join(ROOT, 'good-state'), goodFile)
for (let i = 0; i < 100 && !good.logs.includes('listening'); i++) await sleep(50)
check('старт с 0600 → listening', good.logs.includes('listening'))
check('ключ не логируется', !good.logs.includes('good-secret'))
good.child.kill('SIGTERM')
await sleep(300)

if (envKey !== undefined) process.env.HARNESSPORT_UPSTREAM_KEY = envKey
if (envFile !== undefined) process.env.HARNESSPORT_UPSTREAM_KEY_FILE = envFile

const passed = results.every(Boolean)
console.log(`\n${passed ? 'UPSTREAM-KEY OK' : 'UPSTREAM-KEY FAILED'} (${results.filter(Boolean).length}/${results.length})`)
process.exit(passed ? 0 : 1)
