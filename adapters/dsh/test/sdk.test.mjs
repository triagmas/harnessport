import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, writeFileSync, readFileSync, existsSync, chmodSync, statSync, rmSync, mkdirSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { delimiter, join } from 'node:path'
import { spawnSync } from 'node:child_process'
import { DshSdkTransport, resolveSdkBin, validateSdkBin } from '../transports/sdk.mjs'

const FAKE = `#!/usr/bin/env node
import { createInterface } from 'node:readline'
const rl = createInterface({ input: process.stdin })
rl.on('line', line => {
  const request = JSON.parse(line)
  const reply = value => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: request.id, result: value }) + '\\n')
  if (request.method === 'initialize') reply({ sessionId: 'native-1', model: 'test' })
  else if (request.method === 'session/resume') reply({ resumed: true })
  else if (request.method === 'session/prompt') { reply({ sessionId: 'native-1', accepted: true }); process.stdout.write(JSON.stringify({ jsonrpc: '2.0', method: 'session/event', params: { sessionId: 'native-1', text: 'reply' } }) + '\\n') }
  else reply({})
})
`

test('SDK transport initializes and prompts without real dsh', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'hp-dsh-sdk-'))
  const script = join(dir, 'fake-dsh.mjs')
  writeFileSync(script, FAKE)
  chmodSync(script, 0o755)
  // Универсально: запускаем Node с fixture-скриптом как первым argv.
  const transport = new DshSdkTransport({ bin: process.execPath, binArgs: [script], cwd: dir })
  try {
    const result = await transport.prompt({ native_session_id: 'native-1' }, 'hi')
    assert.equal(result.sessionId, 'native-1')
    assert.equal(transport.available(), true)
  } finally {
    await transport.stop()
    try {
      rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 })
    } catch {
      // Windows: дочерний процесс может ещё держать каталог; профиль теста
      // одноразовый, поэтому EPERM на очистке не должен валить тест.
    }
  }
})

test('Windows .cmd/.bat shim is rejected before spawn', () => {
  assert.throws(() => validateSdkBin('C:\\tools\\dsh.cmd', 'win32'), /native dsh\.exe/)
  assert.throws(() => validateSdkBin('dsh.bat', 'win32'), /native dsh\.exe/)
  assert.equal(validateSdkBin('C:\\tools\\dsh.exe', 'win32'), 'C:\\tools\\dsh.exe')
  assert.equal(validateSdkBin('/usr/bin/dsh', 'linux'), '/usr/bin/dsh')
})

test('transport with shim reports unavailable instead of EINVAL', async () => {
  const transport = new DshSdkTransport({ bin: 'C:\\tools\\dsh.cmd' })
  if (process.platform === 'win32') {
    assert.equal(transport.available(), false)
    assert.match(transport.unavailableReason(), /native dsh\.exe/)
    await assert.rejects(() => transport.prompt({ native_session_id: 'x' }, 'hi'), /native dsh\.exe/)
  }
})

test('resolveSdkBin: PATH без dsh даёт typed UNSUPPORTED', () => {
  assert.throws(() => resolveSdkBin('dsh', 'linux', { PATH: '/nonexistent' }), /HARNESSPORT_DSH_BIN/)
  const dir = mkdtempSync(join(tmpdir(), 'hp-dsh-path-'))
  try {
    writeFileSync(join(dir, 'dsh'), '#!/bin/sh\n')
    chmodSync(join(dir, 'dsh'), 0o755)
    assert.equal(resolveSdkBin('dsh', 'linux', { PATH: dir }), join(dir, 'dsh'))
    const winDir = mkdtempSync(join(tmpdir(), 'hp-dsh-win-'))
    try {
      writeFileSync(join(winDir, 'dsh.cmd'), '@echo off\n')
      assert.throws(() => resolveSdkBin('dsh', 'win32', { PATH: winDir }), /native dsh\.exe/)
    } finally {
      rmSync(winDir, { recursive: true, force: true })
    }
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

test('PATH resolver skips directory and non-executable entries', () => {
  const dirWithDir = mkdtempSync(join(tmpdir(), 'hp-dsh-dir-'))
  const dirNoExec = mkdtempSync(join(tmpdir(), 'hp-dsh-noexec-'))
  const dirExec = mkdtempSync(join(tmpdir(), 'hp-dsh-exec-'))
  try {
    mkdirSync(join(dirWithDir, 'dsh')) // каталог с именем dsh
    // drvfs (/mnt/f) маскирует mode bits под 0777 и игнорирует chmod; там
    // проверяем пропуск каталога, а non-executable — только на POSIX FS.
    const noExecFile = join(dirNoExec, 'dsh')
    writeFileSync(noExecFile, '')
    chmodSync(noExecFile, 0o644)
    const modeHonored = (statSync(noExecFile).mode & 0o777) === 0o644
    if (!modeHonored) rmSync(noExecFile)
    writeFileSync(join(dirExec, 'dsh'), '#!/bin/sh\n')
    chmodSync(join(dirExec, 'dsh'), 0o755)
    if (process.platform === 'win32') {
      // Windows: executable-бита нет, каталог всё равно пропускается.
      assert.equal(
        resolveSdkBin('dsh', 'win32', { PATH: [dirWithDir, dirExec].join(delimiter) }),
        join(dirExec, 'dsh'),
      )
    } else {
      const path = [dirWithDir, dirNoExec, dirExec].join(delimiter)
      assert.equal(resolveSdkBin('dsh', 'linux', { PATH: path }), join(dirExec, 'dsh'))
    }
  } finally {
    rmSync(dirWithDir, { recursive: true, force: true })
    rmSync(dirNoExec, { recursive: true, force: true })
    rmSync(dirExec, { recursive: true, force: true })
  }
})

test('Windows .cmd/.bat shim is rejected before spawn', () => {
  assert.throws(() => validateSdkBin('C:\\tools\\dsh.cmd', 'win32'), /native dsh\.exe/)
  assert.throws(() => validateSdkBin('dsh.bat', 'win32'), /native dsh\.exe/)
  assert.equal(validateSdkBin('C:\\tools\\dsh.exe', 'win32'), 'C:\\tools\\dsh.exe')
  assert.equal(validateSdkBin('/usr/bin/dsh', 'linux'), '/usr/bin/dsh')
})

test('transport with shim reports unavailable instead of EINVAL', async () => {
  const transport = new DshSdkTransport({ bin: 'C:\\tools\\dsh.cmd' })
  if (process.platform === 'win32') {
    assert.equal(transport.available(), false)
    assert.match(transport.unavailableReason(), /native dsh\.exe/)
    await assert.rejects(() => transport.prompt({ native_session_id: 'x' }, 'hi'), /native dsh\.exe/)
  }
})

test('resolveSdkBin: PATH без dsh даёт typed UNSUPPORTED', () => {
  assert.throws(() => resolveSdkBin('dsh', 'linux', { PATH: '/nonexistent' }), /HARNESSPORT_DSH_BIN/)
  const dir = mkdtempSync(join(tmpdir(), 'hp-dsh-path-'))
  try {
    writeFileSync(join(dir, 'dsh'), '#!/bin/sh\n')
    chmodSync(join(dir, 'dsh'), 0o755)
    assert.equal(resolveSdkBin('dsh', 'linux', { PATH: dir }), join(dir, 'dsh'))
    const winDir = mkdtempSync(join(tmpdir(), 'hp-dsh-win-'))
    try {
      writeFileSync(join(winDir, 'dsh.cmd'), '@echo off\n')
      assert.throws(() => resolveSdkBin('dsh', 'win32', { PATH: winDir }), /native dsh\.exe/)
    } finally {
      rmSync(winDir, { recursive: true, force: true })
    }
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})


function tempDir(prefix) {
  return mkdtempSync(join(tmpdir(), prefix))
}

function cleanup(dir) {
  try {
    rmSync(dir, { recursive: true, force: true, maxRetries: 10, retryDelay: 100 })
  } catch {
    // Одноразовый каталог; Windows может ещё держать дескриптор.
  }
}

test('adapter SDK transport defaults to stderr and never pollutes stdout JSON-RPC', () => {
  const dir = tempDir('hp-dsh-log-')
  try {
    const fake = join(dir, 'fake-dsh.mjs')
    writeFileSync(fake, FAKE)
    chmodSync(fake, 0o755)
    const sdkUrl = new URL('../transports/sdk.mjs', import.meta.url).href
    const driver = join(dir, 'driver.mjs')
    writeFileSync(driver, `import { DshSdkTransport } from ${JSON.stringify(sdkUrl)}
const transport = new DshSdkTransport({ bin: process.execPath, binArgs: [${JSON.stringify(fake)}], cwd: ${JSON.stringify(dir)} })
const result = await transport.prompt({ native_session_id: 'native-1' }, 'hi')
await transport.stop()
process.stdout.write(JSON.stringify({ accepted: result.accepted, sessionId: result.sessionId }))
`)
    const run = spawnSync(process.execPath, [driver], { cwd: dir, encoding: 'utf8', timeout: 15000 })
    assert.equal(run.status, 0, `driver failed: ${run.stderr}`)
    const stdout = JSON.parse(run.stdout)
    assert.equal(stdout.sessionId, 'native-1')
    assert.match(run.stderr, /\[dsh\] spawned pid=/)
    assert.equal(run.stdout.trim().startsWith('{'), true)
  } finally {
    cleanup(dir)
  }
})

test('SDK transport restarts a dead dsh process and keeps the new transport alive', async () => {
  const dir = tempDir('hp-dsh-restart-')
  try {
    const starts = join(dir, 'starts.log')
    const script = join(dir, 'flaky-dsh.mjs')
    writeFileSync(script, `import { appendFileSync } from 'node:fs'
import { createInterface } from 'node:readline'
appendFileSync(${JSON.stringify(starts)}, 'start\\n')
process.on('exit', () => appendFileSync(${JSON.stringify(starts)}, 'exit\\n'))
const rl = createInterface({ input: process.stdin })
rl.on('line', line => {
  const request = JSON.parse(line)
  const reply = value => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: request.id, result: value }) + '\\n')
  if (request.method === 'initialize') reply({ sessionId: 'native-1', model: 'test' })
  else if (request.method === 'session/resume') reply({ resumed: true })
  else if (request.method === 'session/prompt') {
    const text = request.params?.contentBlocks?.[0]?.text ?? ''
    const payload = JSON.stringify({ jsonrpc: '2.0', id: request.id, result: { sessionId: 'native-1', accepted: true } }) + '\\n'
    if (text === 'exit') process.stdout.write(payload, () => process.exit(0))
    else process.stdout.write(payload)
  } else reply({})
})
`)
    chmodSync(script, 0o755)
    const transport = new DshSdkTransport({ bin: process.execPath, binArgs: [script], cwd: dir })
    try {
      const firstProcess = await transport.ensure()
      const first = await transport.prompt({ native_session_id: 'native-1' }, 'exit')
      assert.equal(first.accepted, true)
      const deadline = Date.now() + 5000
      while (Date.now() < deadline && firstProcess.isAlive()) {
        await new Promise(resolve => setTimeout(resolve, 25))
      }
      assert.equal(firstProcess.isAlive(), false, 'first process exited')
      assert.equal((readFileSync(starts, 'utf8').match(/^exit$/gm) ?? []).length, 1)
      const second = await transport.prompt({ native_session_id: 'native-1' }, 'again')
      assert.equal(second.accepted, true)
      // Старый exit не закрыл новый транспорт: третий prompt идёт в тот же процесс.
      const third = await transport.prompt({ native_session_id: 'native-1' }, 'third')
      assert.equal(third.accepted, true)
      assert.equal((readFileSync(starts, 'utf8').match(/^start$/gm) ?? []).length, 2)
    } finally {
      await transport.stop()
    }
  } finally {
    cleanup(dir)
  }
})

test('session.event nested assistant shape is recorded; non-assistant events are ignored', async () => {
  const dir = tempDir('hp-dsh-event-')
  try {
    const script = join(dir, 'event-dsh.mjs')
    writeFileSync(script, `import { createInterface } from 'node:readline'
const rl = createInterface({ input: process.stdin })
rl.on('line', line => {
  const request = JSON.parse(line)
  const reply = value => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: request.id, result: value }) + '\\n')
  if (request.method === 'initialize') reply({ sessionId: 'native-1' })
  else if (request.method === 'session/resume') reply({ resumed: true })
  else if (request.method === 'session/prompt') {
    reply({ messageId: 'm-1' })
    process.stdout.write(JSON.stringify({
      jsonrpc: '2.0', method: 'session.event',
      params: { sessionId: 'native-1', event: { type: 'assistant/message', message: { role: 'assistant', blocks: [{ type: 'text', text: 'pong' }] } } },
    }) + '\\n')
    process.stdout.write(JSON.stringify({
      jsonrpc: '2.0', method: 'session.event',
      params: { sessionId: 'native-1', event: { type: 'user/message', message: { role: 'user', blocks: [{ type: 'text', text: 'echo-user' }] } } },
    }) + '\\n')
  } else reply({})
})
`)
    chmodSync(script, 0o755)
    const transport = new DshSdkTransport({ bin: process.execPath, binArgs: [script], cwd: dir })
    try {
      const result = await transport.prompt({ native_session_id: 'native-1' }, 'hi')
      assert.equal(result.accepted, true)
      const deadline = Date.now() + 3000
      let history = []
      while (Date.now() < deadline) {
        history = await transport.getHistory({ native_session_id: 'native-1' })
        if (history.some(message => message.blocks.some(block => block.text === 'pong'))) break
        await new Promise(resolve => setTimeout(resolve, 25))
      }
      assert.equal(history.some(message => message.blocks.some(block => block.text === 'pong')), true)
      assert.equal(history.some(message => message.blocks.some(block => block.text === 'echo-user')), false)
    } finally {
      await transport.stop()
    }
  } finally {
    cleanup(dir)
  }
})
