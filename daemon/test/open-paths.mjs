// Проверка обоих путей запуска без утечки токена:
// 1) run.sh с опенером (HARNESSPORT_OPENER) — опенер получает путь к файлу;
// 2) run.sh без опенера (ветка системных открывашек) — в argv уходит ярлык .url;
// 3) tools/demo-mock.mjs --open — открывает ярлык, а не адрес с токеном.
// Тест подменяет открывашку своим скриптом, который только записывает argv.
import { spawn } from 'node:child_process'
import { mkdtempSync, mkdirSync, writeFileSync, readFileSync, readdirSync, rmSync, existsSync, chmodSync } from 'node:fs'
import { join, dirname } from 'node:path'
import { tmpdir } from 'node:os'
import { fileURLToPath } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))
const REPO = join(here, '..', '..')
const ROOT = mkdtempSync(join(tmpdir(), 'harnessport-open-'))
const results = []
const check = (name, ok, extra) => {
  results.push(Boolean(ok))
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${extra ? ' — ' + extra : ''}`)
}
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms))
const TOKEN = 'a'.repeat(64)

// Поддельные открывашки: пишут argv в файл и сразу выходят.
const captureOpener = join(ROOT, 'capture.sh')
writeFileSync(captureOpener, `#!/usr/bin/env bash\nprintf '%s' "$*" > "$CAPTURE_FILE"\n`, { mode: 0o755 })
chmodSync(captureOpener, 0o755)

function prepareBin() {
  const bin = join(ROOT, 'bin')
  mkdirSync(bin, { recursive: true })
  // explorer.exe/wslview/xdg-open в PATH — перехватываем ветку системных открывашек.
  for (const name of ['explorer.exe', 'wslview', 'xdg-open']) {
    writeFileSync(join(bin, name), `#!/usr/bin/env bash\nprintf '%s' "$*" > "$CAPTURE_FILE"\n`, { mode: 0o755 })
    chmodSync(join(bin, name), 0o755)
  }
  return bin
}

async function waitFile(path, timeout = 15000) {
  for (let i = 0; i < timeout / 100; i++) {
    if (existsSync(path)) return true
    await sleep(100)
  }
  return false
}

async function runCase({ name, env, expectedKind }) {
  const state = join(ROOT, name)
  mkdirSync(state, { recursive: true })
  writeFileSync(join(state, 'web-token'), TOKEN, { mode: 0o600 })
  chmodSync(join(state, 'web-token'), 0o600)
  const capture = join(state, 'argv.txt')
  const port = 43000 + Math.floor(Math.random() * 900)
  const runner = spawn(join(REPO, 'run.sh'), [], {
    cwd: REPO,
    detached: true,
    env: {
      ...process.env,
      HARNESSPORT_PORT: String(port),
      HARNESSPORT_HOME: state,
      HARNESSPORT_PID_FILE: join(state, 'daemon.pid'),
      CAPTURE_FILE: capture,
      ...env,
    },
    stdio: ['ignore', 'pipe', 'pipe'],
  })
  let logs = ''
  runner.stdout.on('data', chunk => { logs += chunk })
  runner.stderr.on('data', chunk => { logs += chunk })

  const captured = await waitFile(capture)
  // Гасим только свой запуск и его группу.
  const pids = ['daemon.pid']
    .map(file => { try { return Number(readFileSync(join(state, file), 'utf8').trim()) } catch { return 0 } })
    .filter(pid => pid > 0)
  try { process.kill(-runner.pid, 'SIGTERM') } catch {}
  for (const pid of pids) { try { process.kill(pid, 'SIGTERM') } catch {} }
  await sleep(300)
  try { process.kill(-runner.pid, 'SIGKILL') } catch {}
  for (const pid of pids) { try { process.kill(pid, 'SIGKILL') } catch {} }

  check(`${name}: открывашка вызвана`, captured, captured ? '' : logs.split('\n').slice(-3).join(' | '))
  if (!captured) return
  const argv = readFileSync(capture, 'utf8').trim()
  check(`${name}: в argv открывашки нет токена`, !/token=[A-Za-z0-9]{16,}/.test(argv), argv.slice(0, 90))
  check(`${name}: открывашка получила ${expectedKind}`, expectedKind === 'file'
    ? argv.endsWith(`/ui-url`) || argv.includes('/ui-url')
    : argv.endsWith('.url') || argv.includes('/ui.url'), argv.slice(0, 90))
  // Демон-лог не должен светить токен: он читается из ui-url.
  const daemonLog = join(state, 'daemon.log')
  const daemonText = existsSync(daemonLog) ? readFileSync(daemonLog, 'utf8') : ''
  check(`${name}: в логе демона нет токена`, !/token=[A-Za-z0-9]{16,}/.test(daemonText))
  // Сам файл содержит адрес: открывашка реально может открыть UI.
  const urlFile = expectedKind === 'file' ? join(state, 'ui-url') : join(state, 'ui.url')
  const contents = existsSync(urlFile) ? readFileSync(urlFile, 'utf8') : ''
  check(`${name}: ${expectedKind} содержит адрес UI`, contents.includes(`127.0.0.1:${port}/?token=`))
  const mode = (await import('node:fs')).statSync(urlFile).mode & 0o777
  check(`${name}: файл с адресом 0600`, mode === 0o600, mode.toString(8))
}

try {
  const bin = prepareBin()
  await runCase({
    name: 'opener',
    env: { HARNESSPORT_OPENER: captureOpener, PATH: `${bin}:${process.env.PATH}` },
    expectedKind: 'file',
  })
  await runCase({
    name: 'system',
    env: { PATH: `${bin}:${process.env.PATH}` },
    expectedKind: 'shortcut',
  })

  // Третий путь: демо с --open не должно класть адрес в argv.
  const demoPort = 43400 + Math.floor(Math.random() * 400)
  const demoRoot = join(ROOT, 'demo')
  mkdirSync(demoRoot, { recursive: true })
  const demoCapture = join(demoRoot, 'argv.txt')
  const demo = spawn(process.execPath, [join(REPO, 'tools', 'demo-mock.mjs'), '--port', String(demoPort), '--open'], {
    cwd: REPO,
    detached: true,
    env: { ...process.env, PATH: `${bin}:${process.env.PATH}`, CAPTURE_FILE: demoCapture, HARNESSPORT_EXPLORER: join(bin, 'explorer.exe') },
    stdio: ['ignore', 'pipe', 'pipe'],
  })
  let demoLogs = ''
  demo.stdout.on('data', chunk => { demoLogs += chunk })
  demo.stderr.on('data', chunk => { demoLogs += chunk })
  const demoCaptured = await waitFile(demoCapture, 25000)
  check('demo --open: открывашка вызвана', demoCaptured, demoCaptured ? '' : demoLogs.split('\n').slice(-3).join(' | '))
  if (demoCaptured) {
    const argv = readFileSync(demoCapture, 'utf8').trim()
    check('demo --open: в argv нет токена', !/token=[A-Za-z0-9]{16,}/.test(argv), argv.slice(0, 90))
    check('demo --open: передан ярлык .url', argv.includes('ui.url'), argv.slice(0, 90))
  }
  check('demo: в логе нет токена', !/token=[A-Za-z0-9]{16,}/.test(demoLogs))
  try { process.kill(-demo.pid, 'SIGKILL') } catch {}
  try { process.kill(demo.pid, 'SIGKILL') } catch {}
  await sleep(300)
} finally {
  rmSync(ROOT, { recursive: true, force: true })
}

const passed = results.every(Boolean)
console.log(`\n${passed ? 'OPEN-PATHS OK' : 'OPEN-PATHS FAILED'} (${results.filter(Boolean).length}/${results.length})`)
process.exit(passed ? 0 : 1)
