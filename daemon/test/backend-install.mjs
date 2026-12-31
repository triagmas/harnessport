// E2E установки backend-плагина из UI-API: изолированный DSH_HOME,
// локальный пакет-фикстура, реальный CLI dsh.
import { spawn } from 'node:child_process'
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { join, dirname } from 'node:path'
import { tmpdir } from 'node:os'
import { fileURLToPath } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))
const PORT = Number(process.env.BI_PORT ?? 41831)
const ROOT = mkdtempSync(join(tmpdir(), 'dsh-wsl-bi-'))
const HOME = join(ROOT, 'home')
const PROFILE = join(HOME, 'profiles', 'dsh-wsl')
const PKG = join(ROOT, 'pkg')
const STATE = join(ROOT, 'state')
const results = []
const check = (name, ok, detail = '') => {
  results.push(ok)
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${detail ? ' — ' + detail : ''}`)
}
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms))

mkdirSync(PROFILE, { recursive: true })
mkdirSync(PKG, { recursive: true })
writeFileSync(join(PROFILE, 'package.json'), JSON.stringify({ name: 'dsh-wsl', private: true }))
writeFileSync(join(PKG, 'package.json'), JSON.stringify({ name: 'pkg-host', version: '1.0.0' }))
const indexFile = join(ROOT, 'backend-index.json')
writeFileSync(indexFile, JSON.stringify({
  format: 1,
  plugins: [{ name: 'pkg-host', versions: [{ version: '1.0.0', source: PKG }] }],
}))

const daemon = spawn(process.execPath, [join(here, '..', 'src', 'server.mjs')], {
  env: {
    ...process.env, DSH_HOME: HOME, HARNESSPORT_BACKEND_INDEX: indexFile,
    HARNESSPORT_PORT: String(PORT), HARNESSPORT_HOME: STATE,
  },
  stdio: ['ignore', 'pipe', 'pipe'],
})
let logs = ''
daemon.stdout.on('data', chunk => { logs += chunk })
daemon.stderr.on('data', chunk => { logs += chunk })

const post = (path, body, token) => fetch(`http://127.0.0.1:${PORT}${path}`, {
  method: 'POST',
  headers: {
    'content-type': 'application/json',
    origin: `http://127.0.0.1:${PORT}`,
    cookie: `harnessport_token=${token}`,
  },
  body: JSON.stringify(body),
})

try {
  for (let i = 0; i < 100 && !logs.includes('listening'); i++) await sleep(100)
  check('демон поднялся', logs.includes('listening'))
  const token = readFileSync(join(STATE, 'token'), 'utf8').trim()

  const unknown = await post('/api/backend-install', { name: 'no-such-plugin' }, token)
  check('неизвестный плагин → 404', unknown.status === 404)

  const response = await post('/api/backend-install', { name: 'pkg-host' }, token)
  const result = await response.json()
  check('установка вернула ok', response.status === 200 && result.ok === true, String(result.code))
  const profile = JSON.parse(readFileSync(join(PROFILE, 'package.json'), 'utf8'))
  check('плагин в зависимостях профиля', Boolean(profile.dependencies?.['pkg-host']), JSON.stringify(profile.dependencies ?? {}))
} catch (error) {
  console.log('BI ERROR:', error.message)
  results.push(false)
} finally {
  daemon.kill('SIGTERM')
  await sleep(500)
  rmSync(ROOT, { recursive: true, force: true })
}

const passed = results.every(Boolean)
console.log(`\n${passed ? 'BACKEND-INSTALL OK' : 'BACKEND-INSTALL FAILED'} (${results.filter(Boolean).length}/${results.length})`)
if (!passed) console.log('\n--- daemon ---\n' + logs.split('\n').slice(-15).join('\n'))
process.exit(passed ? 0 : 1)
