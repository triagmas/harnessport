// Интеграционный тест pre-push: хук обязан блокировать пуш, если в истории
// репозитория есть утечка (картинка с токеном) или проверка неполная.
// Работает на временных репозиториях с локальным bare-remote, без сети.
// Токен синтетический, настоящие файлы не читаются.
import { spawnSync } from 'node:child_process'
import { mkdtempSync, mkdirSync, writeFileSync, rmSync, copyFileSync, existsSync, readFileSync } from 'node:fs'
import { join, dirname } from 'node:path'
import { tmpdir } from 'node:os'
import { fileURLToPath } from 'node:url'
import { randomBytes } from 'node:crypto'

const here = dirname(fileURLToPath(import.meta.url))
const REPO = join(here, '..', '..')
const ROOT = mkdtempSync(join(tmpdir(), 'harnessport-prepush-'))
const results = []
const check = (name, ok, extra) => {
  results.push(Boolean(ok))
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${extra ? ' — ' + extra : ''}`)
}

const ALPHABET = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789'
const TOKEN = [...randomBytes(43)].map(byte => ALPHABET[byte % ALPHABET.length]).join('')
const secretFile = join(ROOT, 'synthetic-token')
writeFileSync(secretFile, TOKEN, { mode: 0o600 })

function run(command, args, cwd, extraEnv = {}) {
  const result = spawnSync(command, args, {
    cwd,
    env: { ...process.env, SCAN_SECRET_FILES: secretFile, ...extraEnv },
    encoding: 'utf8',
  })
  return { code: result.status, out: `${result.stdout ?? ''}${result.stderr ?? ''}` }
}

function drawImage(path) {
  const script = `
import sys
from PIL import Image, ImageDraw, ImageFont
path = sys.argv[1]
text = sys.argv[2]
img = Image.new('RGB', (1400, 90), (32, 34, 40))
draw = ImageDraw.Draw(img)
font = ImageFont.truetype('/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf', 40)
draw.text((12, 30), text, fill=(235, 235, 235), font=font)
img.save(path)
`
  return run('python3', ['-c', script, path, `token=${TOKEN}`], ROOT).code === 0 && existsSync(path)
}

// Готовит репозиторий с инструментами и хуком, возвращает корень и remote.
function makeRepo(name, objectFormat = 'sha1') {
  const root = join(ROOT, name)
  const remote = join(ROOT, `${name}.git`)
  mkdirSync(join(root, 'tools'), { recursive: true })
  for (const file of ['scan-secrets.mjs', 'scan-history.mjs', 'install-hooks.sh']) {
    copyFileSync(join(REPO, 'tools', file), join(root, 'tools', file))
  }
  const git = args => run('git', args, root)
  git(['init', '-q', '-b', 'main', ...(objectFormat === 'sha256' ? ['--object-format=sha256'] : [])])
  git(['config', 'user.email', 'test@example.invalid'])
  git(['config', 'user.name', 'pre-push test'])
  run('git', ['init', '-q', '--bare', remote, ...(objectFormat === 'sha256' ? ['--object-format=sha256'] : [])], ROOT)
  git(['remote', 'add', 'origin', remote])
  writeFileSync(join(root, 'README.md'), '# test\n')
  git(['add', 'README.md'])
  git(['commit', '-q', '-m', 'база'])
  const hook = run('bash', ['tools/install-hooks.sh'], root)
  return { root, remote, git, hook, installed: existsSync(join(root, '.git', 'hooks', 'pre-push')) }
}

try {
  // 1. Утечка в истории: картинка с токеном добавлена и удалена.
  const leaky = makeRepo('leaky')
  check('хук установлен в тестовом репозитории', leaky.installed, leaky.hook.out.trim().slice(0, 80))
  const leakPath = join(leaky.root, 'leak.png')
  const drawn = drawImage(leakPath)
  check('картинка с токеном создана', drawn, drawn ? '' : 'python3 + PIL недоступны')
  if (drawn) {
    leaky.git(['add', 'leak.png'])
    leaky.git(['commit', '-q', '-m', 'добавить картинку'])
    leaky.git(['rm', '-q', 'leak.png'])
    leaky.git(['commit', '-q', '-m', 'удалить картинку'])
    const push = leaky.git(['push', 'origin', 'main'])
    const hookOutput = push.out
    check('пуш с утечкой в истории заблокирован', push.code !== 0, `код ${push.code}`)
    check('хук сослался на утечку в PNG', /УТЕЧКА .*leak\.png — OCR/.test(hookOutput),
      hookOutput.split('\n').filter(line => line.includes('УТЕЧКА')).join(' | ').slice(0, 100))
    check('значение токена в вывод не попало', !hookOutput.includes(TOKEN))
    const remoteRefs = run('git', ['rev-parse', '--verify', 'main'], leaky.remote)
    check('на remote ничего не уехало', remoteRefs.code !== 0)
  }

  // 2. Пуш из detached HEAD в новую ветку: коммит с утечкой недостижим из
  // refs, поэтому проверка обязана взять OID из stdin хука.
  const detached = makeRepo('detached')
  const detachedLeak = join(detached.root, 'hidden.png')
  const drawnDetached = drawImage(detachedLeak)
  check('detached: картинка с токеном создана', drawnDetached)
  if (drawnDetached) {
    detached.git(['add', 'hidden.png'])
    detached.git(['commit', '-q', '-m', 'скрытый коммит с картинкой'])
    const leakSha = detached.git(['rev-parse', 'HEAD']).out.trim()
    // Возвращаем main на базовый коммит: теперь коммит с утечкой недостижим
    // ни из одной ветки/тега.
    detached.git(['reset', '-q', '--hard', 'HEAD~1'])
    const reachable = detached.git(['branch', '--contains', leakSha])
    check('detached: коммит недостижим из ветвей', reachable.out.trim() === '', reachable.out.trim() || 'нигде')
    detached.git(['checkout', '-q', '--detach', leakSha])
    // Убираем файл из рабочего дерева: скан рабочего каталога чист, найти
    // картинку можно только в коммите, OID которого пришёл из stdin.
    rmSync(join(detached.root, 'hidden.png'), { force: true })
    check('detached: рабочее дерево без файла', !existsSync(join(detached.root, 'hidden.png')))
    const push = detached.git(['push', 'origin', 'HEAD:refs/heads/newbranch'])
    const hookOut = push.out
    check('detached: пуш заблокирован', push.code !== 0, `код ${push.code}`)
    check('detached: утечка найдена по OID из stdin',
      hookOut.includes('явных OID: 1') && /УТЕЧКА .*hidden\.png — OCR/.test(hookOut),
      hookOut.split('\n').filter(line => line.includes('явных OID') || line.includes('УТЕЧКА')).join(' | ').slice(0, 120))
    const remoteBranch = run('git', ['rev-parse', '--verify', 'refs/heads/newbranch'], detached.remote)
    check('detached: новая ветка на remote не создана', remoteBranch.code !== 0)
  }

  // 3. Репозиторий с форматом объектов sha256: OID длиннее 40 символов,
  // нулевой маркер удаления тоже. Хук обязан понять формат и не потерять OID.
  const sha256Repo = makeRepo('sha256repo', 'sha256')
  const sha256Support = sha256Repo.git(['rev-parse', '--show-object-format']).out.trim() === 'sha256'
  check('sha256: репозиторий создан с нужным форматом', sha256Support,
    sha256Repo.git(['rev-parse', '--show-object-format']).out.trim() || 'не поддерживается')
  if (sha256Support) {
    const sha256Leak = join(sha256Repo.root, 'sha256.png')
    const drawnSha = drawImage(sha256Leak)
    check('sha256: картинка с токеном создана', drawnSha)
    if (drawnSha) {
      sha256Repo.git(['add', 'sha256.png'])
      sha256Repo.git(['commit', '-q', '-m', 'картинка в sha256-репозитории'])
      const shaLeakSha = sha256Repo.git(['rev-parse', 'HEAD']).out.trim()
      check('sha256: OID длиной 64', /^[0-9a-f]{64}$/.test(shaLeakSha), `${shaLeakSha.length} символов`)
      sha256Repo.git(['reset', '-q', '--hard', 'HEAD~1'])
      sha256Repo.git(['checkout', '-q', '--detach', shaLeakSha])
      rmSync(sha256Leak, { force: true })
      const shaPush = sha256Repo.git(['push', 'origin', 'HEAD:refs/heads/sha-branch'])
      check('sha256: пуш с утечкой заблокирован', shaPush.code !== 0, `код ${shaPush.code}`)
      check('sha256: OID из stdin дошёл до скана',
        shaPush.out.includes('явных OID: 1') && /УТЕЧКА .*sha256\.png — OCR/.test(shaPush.out),
        shaPush.out.split('\n').filter(line => line.includes('явных OID') || line.includes('УТЕЧКА')).join(' | ').slice(0, 120))
      const shaRemote = run('git', ['rev-parse', '--verify', 'refs/heads/sha-branch'], sha256Repo.remote)
      check('sha256: ветка на remote не создана', shaRemote.code !== 0)
    }
  }

  // 4. Неожиданный ввод в stdin: хук обязан упасть, а не пропустить коммит.
  const weird = makeRepo('weird')
  const weirdRun = spawnSync('bash', [join(weird.root, '.git', 'hooks', 'pre-push')], {
    cwd: weird.root,
    input: 'refs/heads/main not-an-oid refs/heads/main ' + '0'.repeat(40) + '\n',
    encoding: 'utf8',
    env: { ...process.env, SCAN_SECRET_FILES: secretFile },
  })
  check('неожиданный OID: хук падает', weirdRun.status !== 0, `код ${weirdRun.status}`)
  check('неожиданный OID: причина названа', (weirdRun.stderr ?? '').includes('неожиданный OID'), (weirdRun.stderr ?? '').trim().slice(0, 90))

  // 5. Чистый репозиторий: пуш проходит, хук не мешает.
  const clean = makeRepo('clean')
  writeFileSync(join(clean.root, 'notes.md'), 'обычный текст\n')
  clean.git(['add', 'notes.md'])
  clean.git(['commit', '-q', '-m', 'заметки'])
  const cleanPush = clean.git(['push', 'origin', 'main'])
  check('чистый пуш проходит', cleanPush.code === 0, `код ${cleanPush.code}`)
  check('хук напечатал итог', cleanPush.out.includes('pre-push: утечек нет'))

  // 6. Неполная проверка (нет tesseract) обязана блокировать пуш: код 2.
  const broken = makeRepo('broken')
  writeFileSync(join(broken.root, 'shot.png'), Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]))
  broken.git(['add', 'shot.png'])
  broken.git(['commit', '-q', '-m', 'битая картинка'])
  // Ломаем только tesseract: остальные утилиты (git, node) остаются на месте.
  const fakeBin = join(ROOT, 'fakebin')
  mkdirSync(fakeBin, { recursive: true })
  writeFileSync(join(fakeBin, 'tesseract'), '#!/bin/sh\nexit 1\n', { mode: 0o755 })
  const brokenPush = run('git', ['push', 'origin', 'main'], broken.root, { PATH: `${fakeBin}:${process.env.PATH}` })
  check('пуш при неполной проверке заблокирован', brokenPush.code !== 0, `код ${brokenPush.code}`)
  check('причина названа', /tesseract|не проверен|нужен --ocr/.test(brokenPush.out),
    brokenPush.out.split('\n').filter(line => line.includes('не проверен') || line.includes('tesseract')).join(' | ').slice(0, 120))
} finally {
  rmSync(ROOT, { recursive: true, force: true })
}

const passed = results.every(Boolean)
console.log(`\n${passed ? 'PRE-PUSH OK' : 'PRE-PUSH FAILED'} (${results.filter(Boolean).length}/${results.length})`)
process.exit(passed ? 0 : 1)
