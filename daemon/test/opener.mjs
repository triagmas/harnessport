// Опенер для e2e: получает от run.sh путь к файлу с адресом (не сам адрес),
// читает его и открывает Chrome. Адрес передаётся странице через CDP,
// поэтому токен не попадает в argv браузера.
import { spawn } from 'node:child_process'
import { readFileSync, writeFileSync } from 'node:fs'

const file = process.argv[2]
if (!file) {
  console.error('opener: нет пути к файлу с адресом')
  process.exit(1)
}
const url = readFileSync(file, 'utf8').trim()
if (!url) {
  console.error('opener: файл с адресом пуст')
  process.exit(1)
}
writeFileSync(process.env.OPENED_URL_FILE ?? '/tmp/harnessport-opened-url', url, { mode: 0o600 })

const cdpPort = process.env.OPENED_CDP_PORT ?? 9447
let chrome = null
// Обработчики ставим до запуска браузера: SIGTERM может прийти в любой момент,
// и тогда Chrome остался бы висеть.
const stop = () => { try { chrome?.kill('SIGKILL') } catch {} process.exit(0) }
process.on('SIGTERM', stop)
process.on('SIGINT', stop)
chrome = spawn(process.env.CHROME_BIN ?? 'google-chrome', [
  '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
  '--hide-scrollbars', '--window-size=1100,900',
  `--remote-debugging-port=${cdpPort}`,
  `--user-data-dir=${process.env.OPENED_PROFILE ?? '/tmp/harnessport-opened-chrome'}`,
  'about:blank',
], { stdio: 'ignore' })

// Ждём CDP и открываем адрес уже внутри браузера.
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms))
for (let i = 0; i < 100; i++) {
  try {
    const list = await fetch(`http://127.0.0.1:${cdpPort}/json/list`).then(r => r.json())
    const page = list.find(entry => entry.type === 'page')
    if (page) {
      const ws = new WebSocket(page.webSocketDebuggerUrl)
      await new Promise((resolve, reject) => { ws.onopen = resolve; ws.onerror = reject })
      ws.send(JSON.stringify({ id: 1, method: 'Page.navigate', params: { url } }))
      await sleep(500)
      ws.close()
      break
    }
  } catch {}
  await sleep(100)
}

setInterval(() => {}, 1 << 30)
