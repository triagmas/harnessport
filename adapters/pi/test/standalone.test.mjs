// Standalone: изолированный adapter-процесс с fixture SDK, без native Pi spawn.
import test from 'node:test'
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { mkdtempSync, mkdirSync, writeFileSync, readFileSync, statSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))

function runAdapter(env, requests) {
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [join(here, '..', 'index.mjs')], {
      env: { ...process.env, ...env },
      stdio: ['pipe', 'pipe', 'pipe'],
    })
    let stdout = ''
    let stderr = ''
    child.stdout.on('data', chunk => { stdout += chunk })
    child.stderr.on('data', chunk => { stderr += chunk })
    child.on('error', reject)
    child.on('close', code => resolve({ code, stdout, stderr }))
    const timer = setTimeout(() => { child.kill(); reject(new Error(`таймаут; stderr=${stderr}`)) }, 15000)
    child.on('close', () => clearTimeout(timer))
    for (const request of requests) child.stdin.write(`${JSON.stringify(request)}\n`)
    child.stdin.end()
  })
}

test('standalone Pi adapter: typed contract, read-only, denied send/resume', async () => {
  const root = mkdtempSync(join(tmpdir(), 'hp-pi-standalone-'))
  const project = join(root, '--proj--')
  mkdirSync(project)
  const file = join(project, 'session.jsonl')
  writeFileSync(file, [
    JSON.stringify({ type: 'session', version: 3, id: 'session-standalone', timestamp: '2026-01-01T00:00:00.000Z', cwd: '/work' }),
    JSON.stringify({ type: 'message', id: 'm1', parentId: null, timestamp: '2026-01-01T00:00:01.000Z', message: { role: 'user', content: [{ type: 'text', text: 'q' }] } }),
  ].join('\n') + '\n')
  const before = { hash: readFileSync(file, 'utf8'), mtime: statSync(file).mtimeMs }
  const env = {
    HARNESSPORT_PI_SDK: join(here, 'sdk-fixture.mjs'),
    HARNESSPORT_PI_SESSIONS: root,
    HARNESSPORT_PI_ENVIRONMENT: 'env-pi',
    HARNESSPORT_PI_INSTALLATION: 'pi-install',
  }
  const scope = { environment_id: 'env-pi' }
  const ref = {
    installation: { environment_id: 'env-pi', engine_id: 'pi', installation_id: 'pi-install' },
    native_session_id: 'session-standalone',
  }
  const { code, stdout, stderr } = await runAdapter(env, [
    { jsonrpc: '2.0', id: 1, method: 'initialize' },
    { jsonrpc: '2.0', id: 2, method: 'detect', scope, params: {} },
    { jsonrpc: '2.0', id: 3, method: 'listSessions', scope, params: {} },
    { jsonrpc: '2.0', id: 4, method: 'getHistory', scope, params: { sessionRef: ref } },
    { jsonrpc: '2.0', id: 5, method: 'sendMessage', scope, params: { sessionRef: ref, text: 'x', requestId: 'r1' } },
    { jsonrpc: '2.0', id: 6, method: 'resumeSession', scope, params: { sessionRef: ref } },
    { id: 7, method: 'initialize' },
    { jsonrpc: '2.0', id: 8, method: 'shutdown' },
  ])
  assert.equal(code, 0, stderr)
  const responses = stdout.trim().split('\n').map(line => JSON.parse(line))
  const byId = new Map(responses.map(item => [item.id, item]))
  assert.equal(byId.get(1).result.sdkApi, '1')
  assert.ok(Array.isArray(byId.get(2).result), 'detect должен быть массивом Capability')
  assert.equal(byId.get(2).result.find(c => c.name === 'session.read').supported, true)
  assert.equal(byId.get(3).result.sessions.length, 1)
  assert.equal(byId.get(4).result.messages.length, 1)
  assert.equal(byId.get(5).error.code, 'UNSUPPORTED')
  assert.equal(byId.get(6).error.code, 'UNSUPPORTED')
  assert.equal(byId.get(7).error.message.includes('JSON-RPC'), true)
  assert.equal(byId.get(8).result.ok, true)
  assert.equal(readFileSync(file, 'utf8'), before.hash, 'JSONL не изменён')
  assert.equal(statSync(file).mtimeMs, before.mtime, 'mtime не изменён')
  rmSync(root, { recursive: true, force: true })
})

test('independent native fake process remains alive after adapter work/denials', async () => {
  const native = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)'], { stdio: 'ignore' })
  const alive = () => { try { process.kill(native.pid, 0); return true } catch { return false } }
  try {
    assert.equal(alive(), true)
    const root = mkdtempSync(join(tmpdir(), 'hp-pi-native-'))
    mkdirSync(join(root, '--proj--'))
    writeFileSync(join(root, '--proj--', 'session.jsonl'), [
      JSON.stringify({ type: 'session', version: 3, id: 'session-native', timestamp: '2026-01-01T00:00:00.000Z', cwd: '/work' }),
    ].join('\n') + '\n')
    const { code, stdout } = await runAdapter({
      HARNESSPORT_PI_SDK: join(here, 'sdk-fixture.mjs'),
      HARNESSPORT_PI_SESSIONS: root,
      HARNESSPORT_PI_ENVIRONMENT: 'env-pi',
      HARNESSPORT_PI_INSTALLATION: 'pi-install',
    }, [
      { jsonrpc: '2.0', id: 1, method: 'detect', scope: { environment_id: 'env-pi' }, params: {} },
      { jsonrpc: '2.0', id: 2, method: 'sendMessage', scope: { environment_id: 'env-pi' }, params: { sessionRef: { installation: { environment_id: 'env-pi', engine_id: 'pi', installation_id: 'pi-install' }, native_session_id: 'session-native' }, text: 'x', requestId: 'r' } },
    ])
    assert.equal(code, 0)
    assert.ok(stdout.includes('UNSUPPORTED'))
    assert.equal(alive(), true, 'независимый native процесс не должен быть затронут')
    rmSync(root, { recursive: true, force: true })
  } finally {
    native.kill()
  }
})
