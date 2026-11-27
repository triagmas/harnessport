// Алиасы обратной совместимости: старые DSH_WSL_* и профиль dsh-wsl должны
// работать, а новые HARNESSPORT_*/harnessport — иметь приоритет.
import { mkdtempSync, mkdirSync, rmSync, writeFileSync, chmodSync } from 'node:fs'
import { join, dirname } from 'node:path'
import { tmpdir } from 'node:os'
import { fileURLToPath } from 'node:url'
import { spawn } from 'node:child_process'

const here = dirname(fileURLToPath(import.meta.url))
const REPO = join(here, '..', '..')
const results = []
const check = (name, ok, extra) => {
  results.push(Boolean(ok))
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${extra ? ' — ' + extra : ''}`)
}
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms))

const ROOT = mkdtempSync(join(tmpdir(), 'harnessport-alias-'))

// Скрипт-проба печатает разбор окружения через env.mjs.
const probe = join(ROOT, 'probe.mjs')
writeFileSync(probe, `
import { env, PROFILE, stateDir } from ${JSON.stringify(join(REPO, 'daemon', 'src', 'env.mjs'))}
import { homedir } from 'node:os'
console.log(JSON.stringify({ port: env('PORT'), profile: PROFILE, state: stateDir(homedir()) }))
`)

async function probeEnv(extra) {
  const child = spawn(process.execPath, [probe], { env: { ...process.env, ...extra } })
  let out = ''
  child.stdout.on('data', chunk => { out += chunk })
  await new Promise(resolve => child.on('close', resolve))
  try { return JSON.parse(out.trim().split('\n').pop()) } catch { return {} }
}

try {
  // 1. Старое имя переменной работает.
  const legacy = await probeEnv({ DSH_WSL_PORT: '43101', HARNESSPORT_PORT: '', HARNESSPORT_HOME: '' })
  check('старое DSH_WSL_PORT читается', legacy.port === '43101', JSON.stringify(legacy))

  // 2. Новое имя перебивает старое.
  const both = await probeEnv({ DSH_WSL_PORT: '43102', HARNESSPORT_PORT: '43103', HARNESSPORT_HOME: '' })
  check('HARNESSPORT_PORT приоритетнее', both.port === '43103', JSON.stringify(both))

  // 3. Профиль: нет harnessport, есть dsh-wsl → берём старый.
  const homeLegacy = join(ROOT, 'home-legacy')
  mkdirSync(join(homeLegacy, 'profiles', 'dsh-wsl'), { recursive: true })
  const legacyProfile = await probeEnv({ DSH_HOME: homeLegacy, HARNESSPORT_PROFILE: '' })
  check('профиль dsh-wsl подхватывается как алиас', legacyProfile.profile === 'dsh-wsl', JSON.stringify(legacyProfile))

  // 4. Профиль: есть harnessport → берём новый, даже если старый тоже есть.
  const homeBoth = join(ROOT, 'home-both')
  mkdirSync(join(homeBoth, 'profiles', 'harnessport'), { recursive: true })
  mkdirSync(join(homeBoth, 'profiles', 'dsh-wsl'), { recursive: true })
  const newProfile = await probeEnv({ DSH_HOME: homeBoth, HARNESSPORT_PROFILE: '' })
  check('профиль harnessport приоритетнее', newProfile.profile === 'harnessport', JSON.stringify(newProfile))

  // 5. Каталог состояния: только старый → берём старый.
  const homeState = join(ROOT, 'state-home')
  mkdirSync(join(homeState, '.dsh', 'dsh-wsl'), { recursive: true })
  const legacyState = await probeEnv({ HOME: homeState, HARNESSPORT_HOME: '' })
  check('старый ~/.dsh/dsh-wsl используется', legacyState.state === join(homeState, '.dsh', 'dsh-wsl'), JSON.stringify(legacyState))

  // 6. Каталог состояния: оба есть → новый.
  mkdirSync(join(homeState, '.dsh', 'harnessport'), { recursive: true })
  const newState = await probeEnv({ HOME: homeState, HARNESSPORT_HOME: '' })
  check('новый ~/.dsh/harnessport приоритетнее', newState.state === join(homeState, '.dsh', 'harnessport'), JSON.stringify(newState))

  // 7. Явная переменная HOME перебивает оба.
  const explicit = await probeEnv({ HOME: homeState, HARNESSPORT_HOME: join(ROOT, 'explicit'), DSH_WSL_HOME: '/tmp/ignored' })
  check('явный HARNESSPORT_HOME перебивает алиасы', explicit.state === join(ROOT, 'explicit'), explicit.state)

  // 8. Cookie: сервер принимает и старое имя, и новое.
  const state = join(ROOT, 'server-state')
  mkdirSync(state, { recursive: true })
  writeFileSync(join(state, 'web-token'), 'x', { mode: 0o600 })
  chmodSync(join(state, 'web-token'), 0o600)
  const port = 43600 + Math.floor(Math.random() * 300)
  const server = spawn(process.execPath, [join(REPO, 'daemon', 'src', 'server.mjs')], {
    env: { ...process.env, HARNESSPORT_PORT: String(port), HARNESSPORT_HOME: state },
    stdio: ['ignore', 'pipe', 'pipe'],
  })
  let logs = ''
  server.stdout.on('data', chunk => { logs += chunk })
  for (let i = 0; i < 100 && !logs.includes('listening'); i++) await sleep(50)
  const token = (await import('node:fs')).readFileSync(join(state, 'token'), 'utf8').trim()
  const status = async cookie => {
    const res = await fetch(`http://127.0.0.1:${port}/`, { headers: { cookie } })
    return res.status
  }
  check('новое имя cookie принимается', (await status(`harnessport_token=${token}`)) === 200)
  check('старое имя cookie принимается', (await status(`dsh_wsl_token=${token}`)) === 200)
  check('оба имени: верный токен находится', (await status(`dsh_wsl_token=wrong; harnessport_token=${token}`)) === 200)
  check('чужой токен отклонён', (await status('harnessport_token=wrong')) === 401)
  check('редирект ставит новое имя cookie', await (async () => {
    const res = await fetch(`http://127.0.0.1:${port}/?token=${token}`, { redirect: 'manual' })
    return /harnessport_token=/.test(res.headers.get('set-cookie') ?? '')
  })())
  server.kill('SIGTERM')
  await sleep(200)
} finally {
  rmSync(ROOT, { recursive: true, force: true })
}

const passed = results.every(Boolean)
console.log(`\n${passed ? 'ALIASES OK' : 'ALIASES FAILED'} (${results.filter(Boolean).length}/${results.length})`)
process.exit(passed ? 0 : 1)
