// Тест OCR-ветки скана секретов на синтетическом токене.
// Настоящие токены не используются: значение генерируется здесь же,
// печатается только результат сравнения.
import { spawnSync } from 'node:child_process'
import { mkdtempSync, mkdirSync, writeFileSync, rmSync, existsSync } from 'node:fs'
import { join, dirname } from 'node:path'
import { tmpdir } from 'node:os'
import { fileURLToPath } from 'node:url'
import { randomBytes } from 'node:crypto'

const here = dirname(fileURLToPath(import.meta.url))
const SCAN = join(here, '..', '..', 'tools', 'scan-secrets.mjs')
const ROOT = mkdtempSync(join(tmpdir(), 'harnessport-ocr-'))
const results = []
const check = (name, ok, extra) => {
  results.push(Boolean(ok))
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${extra ? ' — ' + extra : ''}`)
}

// Синтетический токен: 43 символа base62, как у настоящего, но вымышленный.
const ALPHABET = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789'
const TOKEN = [...randomBytes(43)].map(byte => ALPHABET[byte % ALPHABET.length]).join('')

const secretFile = join(ROOT, 'synthetic-token')
writeFileSync(secretFile, TOKEN, { mode: 0o600 })

function runScan(args, extraEnv = {}) {
  const result = spawnSync(process.execPath, [SCAN, ...args], {
    env: { ...process.env, SCAN_SECRET_FILES: secretFile, ...extraEnv },
    encoding: 'utf8',
  })
  return { code: result.status, out: result.stdout ?? '' }
}

// Картинки рисуем через Python/PIL: крупный шрифт — читаемо для tesseract,
// мелкий — как строка в интерфейсе.
function drawImage(path, text, size) {
  const script = `
import sys
from PIL import Image, ImageDraw, ImageFont
text, path, size = sys.argv[1], sys.argv[2], int(sys.argv[3])
img = Image.new('RGB', (1400, 90), (32, 34, 40))
draw = ImageDraw.Draw(img)
font = ImageFont.truetype('/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf', size)
draw.text((12, 30), text, fill=(235, 235, 235), font=font)
img.save(path)
`
  const result = spawnSync('python3', ['-c', script, text, path, String(size)], { encoding: 'utf8' })
  if (result.status !== 0) return false
  return existsSync(path)
}

try {
  const leakDir = join(ROOT, 'leak')
  mkdirSync(leakDir)
  const leakPng = join(leakDir, 'screen.png')
  const drawn = drawImage(leakPng, `сессия token=${TOKEN}`, 12)
  // Вторая картинка крупнее: если мелкий шрифт OCR не разобрал, крупный
  // даст детекцию, и тест не будет зависеть от одного размера.
  const drawnLarge = drawn && drawImage(join(leakDir, 'screen-large.png'), `token=${TOKEN}`, 26)
  check('синтетическая картинка создана', drawn && drawnLarge, drawn ? '' : 'python3 + PIL недоступны')

  if (drawn) {
    // 1. OCR находит синтетический токен в PNG.
    const found = runScan(['--ocr', leakDir])
    const foundLeak = found.code === 1 && found.out.includes('УТЕЧКА')
    check('OCR находит синтетический токен', foundLeak, `код ${found.code}, утечек ${(found.out.match(/УТЕЧКА/g) ?? []).length}`)
    check('в выводе нет значения токена', !found.out.includes(TOKEN), found.out.includes(TOKEN) ? 'значение попало в вывод' : '')
    check('в выводе есть вид совпадения', found.out.includes('OCR'), foundLeak ? '' : found.out.split('\n').slice(-2).join(' | '))

    // 2. PNG без --ocr — неполная проверка: код 2, а не 0.
    const noOcr = runScan([leakDir])
    check('PNG без --ocr валит скан', noOcr.code === 2, `код ${noOcr.code}`)
    check('причина названа', noOcr.out.includes('PNG не проверены'))

    // 3. Нет tesseract — тоже код 2, а не «чисто».
    const noTesseract = runScan(['--ocr', leakDir], { PATH: '/nonexistent' })
    check('без tesseract скан не притворяется чистым', noTesseract.code === 2, `код ${noTesseract.code}`)
    check('ошибка OCR названа', noTesseract.out.includes('tesseract не смог'))

    // 4. PNG больше лимита обхода — непроверенный файл, код 2, а не «чисто».
    const bigDir = join(ROOT, 'big')
    mkdirSync(bigDir)
    const bigPng = join(bigDir, 'huge.png')
    if (drawn) {
      const { appendFileSync } = await import('node:fs')
      const { readFileSync } = await import('node:fs')
      appendFileSync(bigPng, readFileSync(leakPng))
      // Дописываем валидный PNG до размера больше лимита (9 МиБ).
      appendFileSync(bigPng, Buffer.alloc(9 * 1024 * 1024, 0x41))
      const big = runScan(['--ocr', bigDir])
      check('PNG больше лимита валит скан', big.code === 2, `код ${big.code}, размер ${Math.round(readFileSync(bigPng).length / 1024 / 1024)} МиБ`)
      check('причина про лимит названа', big.out.includes('больше 8 МиБ') || big.out.includes('не проверено'), big.out.split('\n').filter(line => line.includes('не проверено')).join(' | ').slice(0, 120))
    }

    // 5. Чистая картинка: код 0 — ложных срабатываний нет.
    const cleanDir = join(ROOT, 'clean')
    mkdirSync(cleanDir)
    const cleanPng = join(cleanDir, 'screen.png')
    if (drawImage(cleanPng, 'сессия 9a2b9b25, модель dsh-wsl-test', 12)) {
      const clean = runScan(['--ocr', cleanDir])
      check('чистая картинка даёт код 0', clean.code === 0, `код ${clean.code}`)
      check('нет ложной утечки', !clean.out.includes('УТЕЧКА'))
    }
  }
} finally {
  rmSync(ROOT, { recursive: true, force: true })
}

const passed = results.every(Boolean)
console.log(`\n${passed ? 'OCR-SCAN OK' : 'OCR-SCAN FAILED'} (${results.filter(Boolean).length}/${results.length})`)
process.exit(passed ? 0 : 1)
