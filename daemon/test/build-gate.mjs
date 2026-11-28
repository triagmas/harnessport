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

  // 6. Заглушка печатает хеш, но завершается с кодом 1: `|| true` пропустил бы
  // такую публикацию, поэтому статус проверяется отдельно.
  const lyingRoot = makeRepo(0)
  roots.push(lyingRoot)
  const lyingBin = join(lyingRoot, 'liebin')
  mkdirSync(lyingBin)
  writeFileSync(join(lyingBin, 'sha256sum'), '#!/bin/sh\necho "deadbeef  $2"\nexit 1\n')
  chmodSync(join(lyingBin, 'sha256sum'), 0o755)
  const lying = spawnSync('bash', [join(lyingRoot, 'tools', 'build-artifact.sh')], {
    env: { ...process.env, STUB_CODE: '0', PATH: `${lyingBin}:${process.env.PATH}` },
    encoding: 'utf8',
  })
  const lieEntries = existsSync(join(lyingRoot, 'dist')) ? readdirSync(join(lyingRoot, 'dist')) : []
  check('хеш напечатан, код 1: сборка провалена', lying.status !== 0, `код ${lying.status}`)
  check('хеш напечатан, код 1: архива нет', !lieEntries.some(name => name.endsWith('.tar.gz')), lieEntries.join(', '))
  check('хеш напечатан, код 1: суммы нет', !lieEntries.some(name => name.endsWith('.sha256')), lieEntries.join(', '))
  check('хеш напечатан, код 1: назван код sha256sum', `${lying.stdout}${lying.stderr}`.includes('sha256sum код 1'))

  // Демонстрация, зачем байты: два разных невалидных байта дают одинаковую
  // строку после utf8-декодирования, но разные буферы.
  {
    const a = Buffer.from([0xff])
    const b = Buffer.from([0xfe])
    check('невалидный байт: строки совпадают', a.toString('utf8') === b.toString('utf8'))
    check('невалидный байт: буферы различаются', !a.equals(b))

    // Закрепляем саму функцию: на реальной фикстуре подменяем 0xFF на 0xFE
    // в отдельном файле и требуем, чтобы intactBytes это заметил. Если кто-то
    // вернёт внутри строковое сравнение, эти проверки упадут.
    const scratch = mkdtempSync(join(tmpdir(), 'harnessport-bytes-'))
    roots.push(scratch)
    const original = Buffer.concat([Buffer.from(`fixture\n`), Buffer.from([0xff])])
    const swapped = Buffer.from(original)
    swapped[swapped.length - 1] = 0xfe
    const originalPath = join(scratch, 'original.bin')
    const swappedPath = join(scratch, 'swapped.bin')
    writeFileSync(originalPath, original)
    writeFileSync(swappedPath, swapped)
    check('фикстура: UTF-8 строки равны',
      readFileSync(originalPath, 'utf8') === readFileSync(swappedPath, 'utf8'))
    check('intactBytes: подмена 0xFF→0xFE замечена', intactBytes(swappedPath, original) === false)
    check('intactBytes: целый файл принят', intactBytes(originalPath, original) === true)
  }

  // Подготовка к двум тестам на mv: в dist заранее лежат файлы текущей версии
  // (архив и сумма) и файлы другой версии — их откат трогать не должен.
  // Байтовое сравнение: и для проверки, и для диагностики одно и то же.
  function intactBytes(path, expected) {
    try { return readFileSync(path).equals(expected) } catch { return false }
  }

  function prepareDist(root) {
    const version = readFileSync(join(root, 'VERSION'), 'utf8').trim()
    const dist = join(root, 'dist')
    mkdirSync(dist, { recursive: true })
    const current = [`dsh-wsl-${version}.tar.gz`, `dsh-wsl-${version}.sha256`]
    const other = ['dsh-wsl-9.9.9.tar.gz', 'dsh-wsl-9.9.9.sha256']
    // У каждого файла своё содержимое: так незамеченная перезапись «другой
    // версии» не пройдёт проверку на одно лишь существование.
    // Храним именно байты: сравнение строк через utf8 могло бы «простить»
    // невалидные последовательности или различия, скрытые trim в отчёте.
    // Фикстура бинарная: в конце невалидный UTF-8 байт 0xFF. При сравнении
    // через toString('utf8') такие байты схлопываются в U+FFFD, и подмена
    // 0xFF→0xFE выглядела бы как равенство — Buffer.equals её видит.
    const bytes = new Map()
    for (const name of [...current, ...other]) {
      const content = Buffer.concat([Buffer.from(`stale:${name}\n`), Buffer.from([0xff])])
      writeFileSync(join(dist, name), content)
      bytes.set(name, content)
    }
    return { dist, current, other, bytes }
  }

  // Заглушка mv: пишет, что пытались переместить, и падает на заданном шаблоне.
  function makeMvStub(root, failPattern) {
    const bin = join(root, 'mvbin')
    mkdirSync(bin)
    writeFileSync(join(bin, 'mv'), `#!/bin/sh
printf '%s\\n' "$2" >> "$MV_LOG"
case "$2" in
  ${failPattern}) exit 1 ;;
esac
exec /bin/mv "$@"
`)
    chmodSync(join(bin, 'mv'), 0o755)
    return bin
  }

  // 7. Сбой второго mv: архив уже переехал, сумма — нет.
  // В dist заранее лежат оба файла текущей версии, поэтому откат обязан
  // убрать и старую сумму: иначе проверка прошла бы и без этой строки.
  const mvRoot = makeRepo(0)
  roots.push(mvRoot)
  const prepared = prepareDist(mvRoot)
  const mvBin = makeMvStub(mvRoot, '*.sha256')
  const mvLog = join(mvRoot, 'mv.log')
  const mvFail = spawnSync('bash', [join(mvRoot, 'tools', 'build-artifact.sh')], {
    env: { ...process.env, STUB_CODE: '0', PATH: `${mvBin}:${process.env.PATH}`, MV_LOG: mvLog },
    encoding: 'utf8',
  })
  const mvAttempts = existsSync(mvLog) ? readFileSync(mvLog, 'utf8').trim().split('\n') : []
  const mvOut = `${mvFail.stdout}${mvFail.stderr}`
  check('сбой mv суммы: первый mv архива был', mvAttempts.some(line => line.endsWith('.tar.gz')), mvAttempts.join(' | '))
  check('сбой mv суммы: второй mv суммы был', mvAttempts.some(line => line.endsWith('.sha256')), mvAttempts.join(' | '))
  check('сбой mv суммы: сборка провалена', mvFail.status !== 0, `код ${mvFail.status}`)
  check('сбой mv суммы: архива текущей версии нет', !existsSync(join(prepared.dist, prepared.current[0])), prepared.current[0])
  check('сбой mv суммы: суммы текущей версии нет', !existsSync(join(prepared.dist, prepared.current[1])), prepared.current[1])
  // Результат считается один раз на файл: вердикт и отчёт берут одно и то же.
  const sumIntact = prepared.other.map(name => ({ name, ok: intactBytes(join(prepared.dist, name), prepared.bytes.get(name)) }))
  check('сбой mv суммы: другая версия не изменилась',
    sumIntact.every(entry => entry.ok),
    sumIntact.map(entry => `${entry.name}:${entry.ok}`).join(' '))
  check('сбой mv суммы: нет временных каталогов', !readdirSync(prepared.dist).some(name => name.startsWith('.build-')), readdirSync(prepared.dist).join(', '))
  check('сбой mv суммы: причина названа', mvOut.includes('mv контрольной суммы'), mvOut.split('\n').filter(line => line.includes('ОШИБКА')).join(' | ').slice(0, 90))

  // 8. Сбой первого mv: архив ещё не переехал, но старые файлы текущей версии
  // уже в dist — откат убирает оба, другую версию не трогает.
  const firstRoot = makeRepo(0)
  roots.push(firstRoot)
  const preparedFirst = prepareDist(firstRoot)
  const firstBin = makeMvStub(firstRoot, '*.tar.gz')
  const firstLog = join(firstRoot, 'mv.log')
  const firstFail = spawnSync('bash', [join(firstRoot, 'tools', 'build-artifact.sh')], {
    env: { ...process.env, STUB_CODE: '0', PATH: `${firstBin}:${process.env.PATH}`, MV_LOG: firstLog },
    encoding: 'utf8',
  })
  const firstAttempts = existsSync(firstLog) ? readFileSync(firstLog, 'utf8').trim().split('\n') : []
  const firstOut = `${firstFail.stdout}${firstFail.stderr}`
  check('сбой mv архива: попытка была одна — на архив', firstAttempts.length === 1 && firstAttempts[0].endsWith('.tar.gz'), firstAttempts.join(' | '))
  check('сбой mv архива: сборка провалена', firstFail.status !== 0, `код ${firstFail.status}`)
  check('сбой mv архива: архива текущей версии нет', !existsSync(join(preparedFirst.dist, preparedFirst.current[0])), preparedFirst.current[0])
  check('сбой mv архива: суммы текущей версии нет', !existsSync(join(preparedFirst.dist, preparedFirst.current[1])), preparedFirst.current[1])
  const firstIntact = preparedFirst.other.map(name => ({ name, ok: intactBytes(join(preparedFirst.dist, name), preparedFirst.bytes.get(name)) }))
  check('сбой mv архива: другая версия не изменилась',
    firstIntact.every(entry => entry.ok),
    firstIntact.map(entry => `${entry.name}:${entry.ok}`).join(' '))
  check('сбой mv архива: нет временных каталогов', !readdirSync(preparedFirst.dist).some(name => name.startsWith('.build-')), readdirSync(preparedFirst.dist).join(', '))
  check('сбой mv архива: причина названа', firstOut.includes('mv архива'), firstOut.split('\n').filter(line => line.includes('ОШИБКА')).join(' | ').slice(0, 90))
} finally {
  for (const root of roots) rmSync(root, { recursive: true, force: true })
}

const passed = results.every(Boolean)
console.log(`\n${passed ? 'BUILD-GATE OK' : 'BUILD-GATE FAILED'} (${results.filter(Boolean).length}/${results.length})`)
process.exit(passed ? 0 : 1)
