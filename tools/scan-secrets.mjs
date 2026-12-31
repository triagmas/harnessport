#!/usr/bin/env node
// Поиск утечек токенов без вывода их значений.
// Сравнивает содержимое файлов с настоящими токенами по точному совпадению
// и по префиксу, печатает только путь, строку и вид совпадения.
// Запуск: node tools/scan-secrets.mjs [каталог ...]
import { readFileSync, readdirSync, statSync, existsSync } from 'node:fs'
import { join, relative } from 'node:path'
import { homedir } from 'node:os'

const REPO = process.cwd()
// SCAN_SECRET_FILES — список через ':', чтобы тест подставлял синтетические
// значения и скан не смешивал их с настоящими токенами.
const SECRET_FILES = process.env.SCAN_SECRET_FILES
  ? process.env.SCAN_SECRET_FILES.split(':').filter(Boolean)
  : [
      join(homedir(), '.dsh', 'harnessport', 'web-token'),
      join(homedir(), '.dsh', 'dsh-wsl', 'web-token'),
      join(homedir(), '.dsh', 'harnessport', 'token'),
      join(homedir(), '.dsh', 'dsh-wsl', 'token'),
    ]

const secrets = []
for (const file of SECRET_FILES) {
  if (!existsSync(file)) continue
  const value = readFileSync(file, 'utf8').trim()
  if (value.length >= 8) secrets.push({ file: process.env.SCAN_SECRET_FILES ? 'SCAN_SECRET_FILES' : relative(homedir(), file), value })
}

// Демо-токены лежат во временных каталогах: их тоже проверяем, если каталог жив.
// При явном SCAN_SECRET_FILES используются только заданные файлы (например
// синтетический токен), без чтения каких-либо других/реальных источников.
if (!process.env.SCAN_SECRET_FILES) {
  for (const dir of readdirSync('/tmp').filter(name => name.startsWith('dsh-wsl-demo-'))) {
    const file = join('/tmp', dir, 'state', 'token')
    if (existsSync(file)) {
      const value = readFileSync(file, 'utf8').trim()
      if (value.length >= 8) secrets.push({ file: `demo:${dir}`, value })
    }
  }
}

// По умолчанию — репозиторий и известные логи, а не весь /tmp:
// там браузерные профили и гигабайты кеша. Другие пути можно передать аргументами.
const DEFAULT_ROOTS = [REPO]
const ARGS = process.argv.slice(2).filter(arg => arg !== '--ocr')
const WITH_OCR = process.argv.includes('--ocr')
const roots = ARGS.length > 0 ? ARGS : DEFAULT_ROOTS
const SKIP_DIRS = new Set(['node_modules', '.git', 'dist', '.dsh', 'chrome', 'chrome-linux64'])
const MAX_BYTES = 8 * 1024 * 1024

// Файлы, которые обход не взял: они остаются непроверенными, и скан обязан
// сказать об этом, а не отчитаться «чисто».
const uncheckedFiles = []

function walk(dir, out = []) {
  let entries
  try { entries = readdirSync(dir, { withFileTypes: true }) } catch (error) {
    uncheckedFiles.push({ path: dir, reason: `каталог не читается: ${error.code ?? error.message}` })
    return out
  }
  for (const entry of entries) {
    if (entry.isDirectory()) {
      // Исключение target/ — только build-каталог корня репозитория. Вложенный
      // target (например, fixture) обязан сканироваться.
      if (SKIP_DIRS.has(entry.name)) continue
      if (entry.name === 'target' && dir === REPO) continue
      walk(join(dir, entry.name), out)
      continue
    }
    if (!entry.isFile()) continue
    const path = join(dir, entry.name)
    // Собираем всё, а текстовое/PNG делим позже: иначе PNG не попадут в OCR.
    let size
    try { size = statSync(path).size } catch (error) {
      uncheckedFiles.push({ path, reason: `stat: ${error.code ?? error.message}` })
      continue
    }
    if (size > MAX_BYTES) {
      uncheckedFiles.push({ path, reason: `больше ${Math.round(MAX_BYTES / 1024 / 1024)} МиБ` })
      continue
    }
    out.push(path)
  }
  return out
}

// Явный список логов: перебираем каталоги только верхнего уровня и без обхода.
const LOG_GLOBS = ['/mnt/f/_tmp/demo.log', '/tmp/harnessport-check-*.log']
const files = []
// Логи добавляем только к обходу по умолчанию: при явных путях считаем ровно их.
for (const pattern of ARGS.length > 0 ? [] : LOG_GLOBS) {
  const dir = join(pattern, '..')
  const base = pattern.split('/').pop()
  const star = base.indexOf('*')
  if (star < 0) {
    // Без звёздочки — ровно этот файл, если он есть.
    if (existsSync(pattern)) files.push(pattern)
    continue
  }
  const prefix = base.slice(0, star)
  let entries = []
  try { entries = readdirSync(dir) } catch { continue }
  for (const name of entries) if (name.startsWith(prefix)) files.push(join(dir, name))
}
for (const root of roots) {
  if (!existsSync(root)) continue
  const stat = statSync(root)
  if (stat.isDirectory()) walk(root, files)
  else files.push(root)
}

// Уникальные пути: один файл не должен считаться дважды.
const TEXT_EXT = /\.(mjs|js|json|md|sh|yml|yaml|log|txt|service|html|css|in|ps1|c|h|license|gitignore)$/i
const uniqueFiles = [...new Set(files)]
const textFiles = uniqueFiles.filter(file => TEXT_EXT.test(file) || !file.split('/').pop().includes('.'))
const pngFiles = uniqueFiles.filter(file => file.toLowerCase().endsWith('.png'))
const skipped = uniqueFiles.filter(file => !textFiles.includes(file) && !pngFiles.includes(file))
const hits = []
for (const file of textFiles) {
  let text
  try { text = readFileSync(file, 'utf8') } catch { skipped.push(file); continue }
  if (text.includes('\0')) { skipped.push(file); continue }
  for (const secret of secrets) {
    if (text.includes(secret.value)) {
      const line = text.slice(0, text.indexOf(secret.value)).split('\n').length
      hits.push({ file: relative(REPO, file), line, source: secret.file, kind: 'полное совпадение' })
      continue
    }
    // Усечённые копии (первые 8 символов) тоже считаем утечкой.
    const prefix = secret.value.slice(0, 8)
    if (prefix.length === 8 && text.includes(prefix)) {
      const line = text.slice(0, text.indexOf(prefix)).split('\n').length
      hits.push({ file: relative(REPO, file), line, source: secret.file, kind: 'префикс' })
    }
  }
}

// Классические шаблоны ключей: печатаем только путь и вид, без значения.
const PATTERNS = [
  { name: 'ключ sk-…', re: /\bsk-[A-Za-z0-9]{20,}/g },
  { name: 'PEM-ключ', re: /-----BEGIN [A-Z ]*PRIVATE KEY-----/g },
  { name: 'присваивание *_KEY=', re: /\b[A-Z0-9_]*(?:API_KEY|TOKEN|SECRET)=[A-Za-z0-9_\-]{16,}/g },
]
const patternHits = []
for (const file of files) {
  let text
  try { text = readFileSync(file, 'utf8') } catch { continue }
  if (text.includes('\0')) continue
  for (const pattern of PATTERNS) {
    const matches = [...text.matchAll(pattern.re)]
    if (matches.length === 0) continue
    for (const match of matches) {
      const line = text.slice(0, match.index).split('\n').length
      patternHits.push({ file: relative(REPO, file), line, name: pattern.name })
    }
  }
}

// OCR путает похожие символы (l/I/1, O/0, rn/m), поэтому сравниваем окно
// префикса с допуском в одну замену: случайный текст так не совпадёт.
function ocrMatch(text, secret) {
  const norm = text.replace(/\s+/g, '')
  if (norm.includes(secret) || text.includes(secret)) return true
  const pool = [...norm].join('')
  // Два прохода: длинное окно с одной ошибкой, короткое — с двумя.
  // Случайный текст таких совпадений не даёт, а OCR-опечатки переживает.
  for (const [length, allowed] of [[12, 1], [10, 2]]) {
    if (secret.length < length) continue
    for (let start = 0; start + length <= secret.length; start++) {
      const window = secret.slice(start, start + length)
      for (let i = 0; i + length <= pool.length; i++) {
        let diff = 0
        for (let j = 0; j < length && diff <= allowed; j++) {
          if (pool[i + j] !== window[j]) diff++
        }
        if (diff <= allowed) return true
      }
    }
  }
  return false
}

// OCR скриншотов: PNG не читаются как текст, поэтому распознаём и ищем строки.
let ocrCount = 0
const ocrErrors = []

// Пропущенные обходом файлы — тоже непроверенные: PNG в них мог остаться нечитанным.
for (const item of uncheckedFiles) {
  ocrErrors.push(`не проверено (${item.reason}): ${relative(REPO, item.path)}`)
}
// PNG без OCR — это непроверенный файл: молча пропускать нельзя.
if (!WITH_OCR && pngFiles.length > 0) {
  ocrErrors.push(`PNG не проверены (${pngFiles.length}): запусти с --ocr`)
}
if (WITH_OCR) {
  const { execFileSync } = await import('node:child_process')
  const { mkdtempSync, rmSync } = await import('node:fs')
  const { tmpdir } = await import('node:os')
  const pngs = pngFiles
  const tmp = mkdtempSync(join(tmpdir(), 'scan-ocr-'))
  try {
    for (const png of pngs) {
      const out = join(tmp, `${ocrCount}.txt`)
      try {
        execFileSync('tesseract', [png, out.replace(/\.txt$/, ''), '-l', 'rus+eng'], { stdio: 'ignore' })
      } catch (error) {
        ocrErrors.push(`tesseract не смог прочитать ${relative(REPO, png)}: ${error.code ?? error.message}`)
        continue
      }
      let text = ''
      try { text = readFileSync(`${out.replace(/\.txt$/, '')}.txt`, 'utf8') } catch {
        ocrErrors.push(`нет текста после OCR для ${relative(REPO, png)}`)
        continue
      }
      ocrCount++
      for (const secret of secrets) {
        if (ocrMatch(text, secret.value)) {
          hits.push({ file: png, line: 1, source: secret.file, kind: 'OCR' })
        }
      }
      for (const pattern of PATTERNS) {
        if ([...text.matchAll(pattern.re)].length > 0) patternHits.push({ file: png, line: 1, name: `OCR: ${pattern.name}` })
      }
    }
  } finally {
    rmSync(tmp, { recursive: true, force: true })
  }
}

console.log(`токенов в сравнении: ${secrets.length}`)
console.log(`файлов всего: ${uniqueFiles.length}; текст: ${textFiles.length}; PNG: ${pngFiles.length}; прочее: ${skipped.length}`)
if (skipped.length > 0) {
  console.log(`прочее: ${skipped.map(file => relative(REPO, file)).slice(0, 6).join(', ')}${skipped.length > 6 ? ' …' : ''}`)
}
if (WITH_OCR) console.log(`OCR скриншотов: ${ocrCount}`)
if (hits.length === 0) console.log('совпадений с настоящими токенами нет')
for (const hit of hits) console.log(`УТЕЧКА ${hit.file}:${hit.line} (${hit.source}, ${hit.kind})`)
if (patternHits.length === 0) console.log('шаблонов ключей не найдено')
for (const hit of patternHits.slice(0, 20)) console.log(`ШАБЛОН ${hit.file}:${hit.line} — ${hit.name}`)
if (uncheckedFiles.length > 0) {
  console.log(`пропущено обходом: ${uncheckedFiles.length}`)
}
if (ocrErrors.length > 0) {
  console.log('ПРОВЕРКА НЕПОЛНАЯ:')
  for (const error of ocrErrors) console.log(`  ${error}`)
}
// 0 — чисто, 1 — найдена утечка, 2 — проверить не удалось.
if (ocrErrors.length > 0) process.exit(2)
process.exit(hits.length === 0 ? 0 : 1)
