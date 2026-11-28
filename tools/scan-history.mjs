#!/usr/bin/env node
// Скан всех исторических версий файлов, доступных из опубликованных ссылок.
// `git log -p` показывает только текстовые diff'ы: содержимое удалённых
// бинарников (PNG) он не проверяет. Здесь перебираются все blob'ы из
// всех веток и тегов, текст сравнивается с токенами и шаблонами, а PNG
// распознаются OCR и проверяются тем же списком.
// Коды выхода: 0 — чисто, 1 — найдена утечка, 2 — проверка неполная.
import { execFileSync, spawnSync } from 'node:child_process'
import { mkdtempSync, rmSync, writeFileSync, readFileSync, existsSync } from 'node:fs'
import { join } from 'node:path'
import { tmpdir, homedir } from 'node:os'

const WITH_OCR = process.argv.includes('--ocr')
const MAX_BYTES = 8 * 1024 * 1024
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
  if (value.length >= 8) secrets.push(value)
}

const PATTERNS = [
  { name: 'ключ sk-…', re: /\bsk-[A-Za-z0-9]{20,}/g },
  { name: 'PEM-ключ', re: /-----BEGIN [A-Z ]*PRIVATE KEY-----/g },
  { name: 'присваивание *_KEY=', re: /\b[A-Z0-9_]*(?:API_KEY|TOKEN|SECRET)=[A-Za-z0-9_\-]{16,}/g },
]

function git(args, maxBuffer = 64 * 1024 * 1024) {
  return execFileSync('git', args, { maxBuffer })
}

// Явные OID из аргументов: pre-push передаёт туда коммиты из своего stdin,
// в том числе недостижимые из refs (пуш из detached HEAD в новую ветку).
const objectFormat = (() => {
  try { return git(['rev-parse', '--show-object-format']).toString().trim() } catch { return 'sha1' }
})()
const OID_RE = objectFormat === 'sha256' ? /^[0-9a-f]{64}$/i : /^[0-9a-f]{40}$/i
const rawArgs = process.argv.slice(2).filter(arg => arg !== '--ocr')
const BAD_ARGS = rawArgs.filter(arg => !OID_RE.test(arg))
if (BAD_ARGS.length > 0) {
  console.log(`неожиданные аргументы (формат объектов ${objectFormat}): ${BAD_ARGS.slice(0, 3).join(', ')}`)
  process.exit(2)
}
const EXPLICIT = rawArgs

// Все ссылки, которые реально опубликованы: ветки, теги, origin/*.
const refs = git(['for-each-ref', '--format=%(refname)', 'refs/heads', 'refs/tags', 'refs/remotes'])
  .toString().trim().split('\n').filter(ref => ref && !ref.endsWith('/HEAD'))
const revs = [...refs, ...EXPLICIT]
if (revs.length === 0) {
  console.log('нет ссылок для проверки')
  process.exit(2)
}

if (EXPLICIT.length > 0) console.log(`явных OID: ${EXPLICIT.length}`)
const lines = git(['rev-list', '--objects', ...revs]).toString().trim().split('\n').filter(Boolean)
const objects = lines.map(line => {
  const [sha, ...rest] = line.split(' ')
  return { sha, path: rest.join(' ') }
})
const blobs = new Map()
for (const object of objects) {
  if (!blobs.has(object.sha)) blobs.set(object.sha, object.path || '(без имени)')
}

// OCR путает похожие символы, поэтому сравниваем окно префикса с допуском
// в одну-две замены: случайный текст таких совпадений не даёт.
function ocrMatch(text, secret) {
  const norm = text.replace(/\s+/g, '')
  if (norm.includes(secret) || text.includes(secret)) return true
  const pool = [...norm].join('')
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

const hits = []
const incomplete = []
let textCount = 0
let pngCount = 0
let otherCount = 0
let ocrCount = 0

const tmp = mkdtempSync(join(tmpdir(), 'harnessport-history-'))
try {
  for (const [sha, path] of blobs) {
    const type = git(['cat-file', '-t', sha]).toString().trim()
    if (type !== 'blob') continue
    let size = 0
    try { size = Number(git(['cat-file', '-s', sha]).toString().trim()) } catch { size = 0 }
    if (!Number.isFinite(size) || size > MAX_BYTES) {
      incomplete.push(`пропущен ${sha.slice(0, 8)} ${path}: размер ${size}`)
      continue
    }
    let buffer
    try { buffer = git(['cat-file', 'blob', sha]) } catch (error) {
      incomplete.push(`не прочитать ${sha.slice(0, 8)} ${path}: ${error.code ?? error.message}`)
      continue
    }
    const isPng = buffer.length > 8 && buffer[0] === 0x89 && buffer[1] === 0x50 && buffer[2] === 0x4e && buffer[3] === 0x47
    if (isPng) {
      pngCount++
      if (!WITH_OCR) {
        incomplete.push(`PNG не проверен ${sha.slice(0, 8)} ${path}: нужен --ocr`)
        continue
      }
      const file = join(tmp, `${ocrCount}.png`)
      writeFileSync(file, buffer)
      const out = join(tmp, `${ocrCount}`)
      const ocr = spawnSync('tesseract', [file, out, '-l', 'rus+eng'], { stdio: 'ignore' })
      if (ocr.status !== 0) {
        incomplete.push(`tesseract не смог прочитать ${sha.slice(0, 8)} ${path}`)
        continue
      }
      let text = ''
      try { text = readFileSync(`${out}.txt`, 'utf8') } catch {
        incomplete.push(`нет текста после OCR ${sha.slice(0, 8)} ${path}`)
        continue
      }
      ocrCount++
      for (const secret of secrets) {
        if (ocrMatch(text, secret)) hits.push({ sha, path, kind: 'OCR' })
      }
      for (const pattern of PATTERNS) {
        if ([...text.matchAll(pattern.re)].length > 0) hits.push({ sha, path, kind: `OCR: ${pattern.name}` })
      }
      continue
    }
    if (buffer.includes(0)) { otherCount++; continue }
    textCount++
    const text = buffer.toString('utf8')
    for (const secret of secrets) {
      if (text.includes(secret) || text.includes(secret.slice(0, 8))) hits.push({ sha, path, kind: 'текст' })
    }
    for (const pattern of PATTERNS) {
      if ([...text.matchAll(pattern.re)].length > 0) hits.push({ sha, path, kind: pattern.name })
    }
  }
} finally {
  rmSync(tmp, { recursive: true, force: true })
}

console.log(`ссылок: ${refs.length}; явных OID: ${EXPLICIT.length}; коммитов: ${git(['rev-list', '--count', ...revs]).toString().trim()}`)
console.log(`объектов: ${objects.length}; уникальных blob'ов: ${blobs.size}`)
console.log(`текст: ${textCount}; PNG: ${pngCount} (OCR: ${ocrCount}); бинарных прочих: ${otherCount}`)
if (hits.length === 0) console.log('совпадений с токенами и шаблонами нет')
for (const hit of hits) console.log(`УТЕЧКА ${hit.sha.slice(0, 8)} ${hit.path} — ${hit.kind}`)
if (incomplete.length > 0) {
  console.log('ПРОВЕРКА НЕПОЛНАЯ:')
  for (const line of incomplete.slice(0, 10)) console.log(`  ${line}`)
}
if (incomplete.length > 0) process.exit(2)
process.exit(hits.length === 0 ? 0 : 1)
