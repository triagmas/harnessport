// Опенер для e2e: получает URL от run.sh, кладёт его в файл и открывает Chrome.
import { spawn } from 'node:child_process'
import { writeFileSync } from 'node:fs'

const url = process.argv[2]
if (!url) {
  console.error('opener: нет URL')
  process.exit(1)
}
writeFileSync(process.env.OPENED_URL_FILE ?? '/tmp/dsh-wsl-opened-url', url, { mode: 0o600 })
const chrome = spawn(process.env.CHROME_BIN ?? 'google-chrome', [
  '--headless=new', '--no-sandbox', '--disable-gpu', '--disable-dev-shm-usage',
  '--hide-scrollbars', '--window-size=1100,900',
  `--remote-debugging-port=${process.env.OPENED_CDP_PORT ?? 9447}`,
  `--user-data-dir=${process.env.OPENED_PROFILE ?? '/tmp/dsh-wsl-opened-chrome'}`,
  url,
], { stdio: 'ignore' })
const stop = () => { try { chrome.kill('SIGKILL') } catch {} process.exit(0) }
process.on('SIGTERM', stop)
process.on('SIGINT', stop)
setInterval(() => {}, 1 << 30)
