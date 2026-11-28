// Тест исторического скана: файл с синтетическим токеном добавлен в старом
// коммите и удалён в новом. Скан обязан найти его в истории — и в тексте,
// и в PNG через OCR. Настоящие токены не используются.
import { spawnSync } from 'node:child_process'
import { mkdtempSync, mkdirSync, writeFileSync, rmSync, existsSync } from 'node:fs'
import { join, dirname } from 'node:path'
import { tmpdir } from 'node:os'
import { fileURLToPath } from 'node:url'
import { randomBytes } from 'node:crypto'

const here = dirname(fileURLToPath(import.meta.url))
const SCAN = join(here, '..', '..', 'tools', 'scan-history.mjs')
const ROOT = mkdtempSync(join(tmpdir(), 'harnessport-history-test-'))
const results = []
const check = (name, ok, extra) => {
  results.push(Boolean(ok))
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${extra ? ' — ' + extra : ''}`)
}

const ALPHABET = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789'
const TOKEN = [...randomBytes(43)].map(byte => ALPHABET[byte % ALPHABET.length]).join('')
const secretFile = join(ROOT, 'synthetic-token')
writeFileSync(secretFile, TOKEN, { mode: 0o600 })

function git(args) {
  return spawnSync('git', args, { cwd: ROOT, encoding: 'utf8' })
}

function scan(args) {
  const result = spawnSync(process.execPath, [SCAN, ...args], {
    cwd: ROOT,
    env: { ...process.env, SCAN_SECRET_FILES: secretFile },
    encoding: 'utf8',
  })
  return { code: result.status, out: `${result.stdout ?? ''}${result.stderr ?? ''}` }
}

function drawImage(path, text) {
  const script = `
import sys
from PIL import Image, ImageDraw, ImageFont
text, path = sys.argv[1], sys.argv[2]
img = Image.new('RGB', (1400, 90), (32, 34, 40))
draw = ImageDraw.Draw(img)
font = ImageFont.truetype('/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf', 26)
draw.text((12, 30), text, fill=(235, 235, 235), font=font)
img.save(path)
`
  const result = spawnSync('python3', ['-c', script, text, path], { encoding: 'utf8' })
  return result.status === 0 && existsSync(path)
}

try {
  git(['init', '-q', '-b', 'main'])
  git(['config', 'user.email', 'test@example.invalid'])
  git(['config', 'user.name', 'history test'])

  // Старый коммит: текстовый ключ и картинка с тем же синтетическим токеном.
  mkdirSync(join(ROOT, 'docs'), { recursive: true })
  writeFileSync(join(ROOT, 'leak.txt'), `token=${TOKEN}\n`)
  const imageDrawn = drawImage(join(ROOT, 'docs', 'leak.png'), `token=${TOKEN}`)
  check('картинка для истории создана', imageDrawn, imageDrawn ? '' : 'python3 + PIL недоступны')
  git(['add', '-A'])
  git(['commit', '-q', '-m', 'добавить ключ и картинку'])

  // Новый коммит: удаляем оба файла, чтобы они остались только в истории.
  git(['rm', '-q', 'leak.txt'])
  if (imageDrawn) git(['rm', '-q', 'docs/leak.png'])
  git(['commit', '-q', '-m', 'удалить файлы'])
  check('в рабочем дереве файлов нет',
    !existsSync(join(ROOT, 'leak.txt')) && !existsSync(join(ROOT, 'docs', 'leak.png')))

  // 1. Полный исторический скан с OCR находит текстовый файл и PNG.
  const found = scan(['--ocr'])
  check('история: текст найден в удалённом файле', found.out.includes('leak.txt'), `код ${found.code}`)
  check('история: PNG проверен через OCR', found.out.includes('(OCR: ') || /PNG: \d+ \(OCR: [1-9]/.test(found.out), found.out.split('\n').find(line => line.includes('PNG:')) ?? '')
  check('история: скан вернул 1', found.code === 1, `код ${found.code}`)
  check('история: значение токена в вывод не попало', !found.out.includes(TOKEN))

  // 2. Без --ocr PNG считается непроверенным: код 2, а не «чисто».
  const noOcr = scan([])
  check('история без OCR: код 2', noOcr.code === 2, `код ${noOcr.code}`)
  check('история без OCR: причина названа', noOcr.out.includes('нужен --ocr'))

} finally {
  rmSync(ROOT, { recursive: true, force: true })
}

const passed = results.every(Boolean)
console.log(`\n${passed ? 'HISTORY-SCAN OK' : 'HISTORY-SCAN FAILED'} (${results.filter(Boolean).length}/${results.length})`)
process.exit(passed ? 0 : 1)
