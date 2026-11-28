// Интеграционный тест гейта сборки: build-artifact.sh собирает архив во
// временном каталоге и публикует его только после скана секретов с кодом 0.
// Сканер подменяется заглушкой — настоящих токенов тест не читает и не ищет.
import { spawnSync } from 'node:child_process'
import { cpSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, rmSync, writeFileSync, existsSync, chmodSync } from 'node:fs'
import { join, dirname } from 'node:path'
import { tmpdir } from 'node:os'
import { fileURLToPath } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))
const REPO = join(here, '..', '..')
const results = []
const check = (name, ok, extra) => {
  results.push(Boolean(ok))
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${extra ? ' — ' + extra : ''}`)
}

const ITEMS = ['VERSION', 'run.sh', 'daemon', 'frontend', 'docs', 'packaging', 'profiles', 'tools', 'SPEC.md', 'ROADMAP.md']

// Копия репозитория без dist/.git/node_modules: сборка должна работать в ней.
function makeRepo(scanCode) {
  const root = mkdtempSync(join(tmpdir(), 'harnessport-build-'))
  for (const item of ITEMS) {
    if (!existsSync(join(REPO, item))) continue
    cpSync(join(REPO, item), join(root, item), {
      recursive: true,
      filter: source => !source.includes('node_modules') && !source.includes('/.git'),
    })
  }
  // Заглушка сканера: пишет, какие пути получила, и возвращает заданный код.
  const stub = `import { writeFileSync } from 'node:fs'
const target = process.argv.at(-1)
writeFileSync(process.env.STUB_MARKER ?? '/tmp/stub-marker.txt', String(target ?? 'none'))
const code = Number(process.env.STUB_CODE ?? '0')
console.log('stub scanner: код ' + code)
process.exit(code)
`
  writeFileSync(join(root, 'tools', 'scan-secrets.mjs'), stub)
  return root
}

function build(root, code) {
  const marker = join(root, 'stub-marker.txt')
  const result = spawnSync('bash', [join(root, 'tools', 'build-artifact.sh')], {
    env: { ...process.env, STUB_CODE: String(code), STUB_MARKER: marker },
    encoding: 'utf8',
  })
  const dist = join(root, 'dist')
  const entries = existsSync(dist) ? readdirSync(dist) : []
  const version = readFileSync(join(root, 'VERSION'), 'utf8').trim()
  return {
    status: result.status,
    out: `${result.stdout ?? ''}${result.stderr ?? ''}`,
    entries,
    archive: entries.filter(name => name.endsWith('.tar.gz')),
    sums: entries.filter(name => name.endsWith('.sha256')),
    leftovers: entries.filter(name => name.startsWith('.build-')),
    marker: existsSync(marker) ? readFileSync(marker, 'utf8').trim() : '',
    version,
  }
}

const roots = []
try {
  // 1. Код 0: архив и .sha256 публикуются, временный каталог убран.
  const okRoot = makeRepo(0)
  roots.push(okRoot)
  const ok = build(okRoot, 0)
  check('код 0: сборка успешна', ok.status === 0, `код ${ok.status}`)
  check('код 0: архив опубликован', ok.archive.length === 1, ok.entries.join(', '))
  check('код 0: контрольная сумма опубликована', ok.sums.length === 1, ok.entries.join(', '))
  check('код 0: временного каталога не осталось', ok.leftovers.length === 0, ok.leftovers.join(', '))
  check('код 0: сканер получил распакованный архив', /unpacked$/.test(ok.marker), ok.marker)
  check('код 0: имя архива релизное', ok.archive[0] === `dsh-wsl-${ok.version}.tar.gz`, ok.archive[0])
  if (ok.sums.length === 1) {
    const line = readFileSync(join(okRoot, 'dist', ok.sums[0]), 'utf8').trim()
    check('код 0: сумма считает опубликованный архив', line.includes(`dsh-wsl-${ok.version}.tar.gz`), line.slice(0, 60))
  }

  // 2. Код 1 (утечка): ни архива, ни суммы, ни временного каталога.
  const leakRoot = makeRepo(1)
  roots.push(leakRoot)
  const leak = build(leakRoot, 1)
  check('код 1: сборка провалена', leak.status !== 0, `код ${leak.status}`)
  check('код 1: архива нет', leak.archive.length === 0, leak.entries.join(', '))
  check('код 1: суммы нет', leak.sums.length === 0, leak.entries.join(', '))
  check('код 1: временного каталога не осталось', leak.leftovers.length === 0, leak.leftovers.join(', '))
  check('код 1: причина названа', leak.out.includes('скан секретов вернул 1'), leak.out.split('\n').filter(line => line.includes('ОШИБКА')).join(' | ').slice(0, 100))

  // 3. Код 2 (проверено не всё): то же самое.
  const partialRoot = makeRepo(2)
  roots.push(partialRoot)
  const partial = build(partialRoot, 2)
  check('код 2: сборка провалена', partial.status !== 0, `код ${partial.status}`)
  check('код 2: архива нет', partial.archive.length === 0, partial.entries.join(', '))
  check('код 2: суммы нет', partial.sums.length === 0, partial.entries.join(', '))
  check('код 2: временного каталога не осталось', partial.leftovers.length === 0, partial.leftovers.join(', '))
  check('код 2: причина названа', partial.out.includes('скан секретов вернул 2'), partial.out.split('\n').filter(line => line.includes('ОШИБКА')).join(' | ').slice(0, 100))

  // 4. Отказ при уже опубликованных файлах: в dist не остаётся ни архива,
  // ни суммы — иначе рядом с провалом лежит непроверенная поставка.
  for (const code of [1, 2]) {
    const staleRoot = makeRepo(0)
    roots.push(staleRoot)
    const first = build(staleRoot, 0)
    check(`код ${code}: перед отказом архив опубликован`, first.status === 0 && first.archive.length === 1 && first.sums.length === 1)
    const after = build(staleRoot, code)
    check(`код ${code} в заполненном dist: сборка провалена`, after.status !== 0, `код ${after.status}`)
    check(`код ${code} в заполненном dist: архива не осталось`, after.archive.length === 0, after.entries.join(', '))
    check(`код ${code} в заполненном dist: суммы не осталось`, after.sums.length === 0, after.entries.join(', '))
    check(`код ${code} в заполненном dist: нет временных каталогов`, after.leftovers.length === 0, after.leftovers.join(', '))
  }

  // 5. Сбой sha256sum после успешной проверки: архив не остаётся без суммы,
  // из dist убирается и текущая версия.
  const sumRoot = makeRepo(0)
  roots.push(sumRoot)
  const published = build(sumRoot, 0)
  check('сбой суммы: до сбоя архив и сумма на месте',
    published.status === 0 && published.archive.length === 1 && published.sums.length === 1)
  const fakeBin = join(sumRoot, 'fakebin')
  mkdirSync(fakeBin)
  writeFileSync(join(fakeBin, 'sha256sum'), '#!/bin/sh\nexit 1\n')
  chmodSync(join(fakeBin, 'sha256sum'), 0o755)
  const broken = spawnSync('bash', [join(sumRoot, 'tools', 'build-artifact.sh')], {
    env: { ...process.env, STUB_CODE: '0', PATH: `${fakeBin}:${process.env.PATH}` },
    encoding: 'utf8',
  })
  const sumEntries = existsSync(join(sumRoot, 'dist')) ? readdirSync(join(sumRoot, 'dist')) : []
  check('сбой суммы: сборка провалена', broken.status !== 0, `код ${broken.status}`)
  check('сбой суммы: архива не осталось', !sumEntries.some(name => name.endsWith('.tar.gz')), sumEntries.join(', '))
  check('сбой суммы: суммы не осталось', !sumEntries.some(name => name.endsWith('.sha256')), sumEntries.join(', '))
  check('сбой суммы: причина названа', `${broken.stdout}${broken.stderr}`.includes('контрольную сумму'))
} finally {
  for (const root of roots) rmSync(root, { recursive: true, force: true })
}

const passed = results.every(Boolean)
console.log(`\n${passed ? 'BUILD-GATE OK' : 'BUILD-GATE FAILED'} (${results.filter(Boolean).length}/${results.length})`)
process.exit(passed ? 0 : 1)
