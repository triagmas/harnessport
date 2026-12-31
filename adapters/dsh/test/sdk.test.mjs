import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, writeFileSync, chmodSync, rmSync, mkdirSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { delimiter, join } from 'node:path'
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
    writeFileSync(join(dirNoExec, 'dsh'), '')
    chmodSync(join(dirNoExec, 'dsh'), 0o644)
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
