import test from 'node:test'
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { createHash } from 'node:crypto'
import { mkdtempSync, mkdirSync, writeFileSync, readFileSync, statSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))
const index = join(here, '..', 'index.mjs')

test('Codex adapter child leaves native JSONL unchanged and native fake alive', async () => {
  const root = mkdtempSync(join(tmpdir(), 'hp-codex-standalone-'))
  const dir = join(root, '2026', '03', '01'); mkdirSync(dir, { recursive: true })
  const file = join(dir, 'rollout-2026-03-01T00-00-00-codex-standalone.jsonl')
  const records = [
    { type: 'session_meta', ordinal: 0, timestamp: '2026-03-01T00:00:00.000Z', payload: { id: 'codex-standalone', cwd: '/s', cli_version: '0.172.0' } },
    { type: 'response_item', ordinal: 1, payload: { type: 'message', role: 'user', content: [{ type: 'input_text', text: 'hello' }] } },
  ]
  writeFileSync(file, records.map(r => JSON.stringify(r)).join('\n') + '\n')
  const before = { hash: createHash('sha256').update(readFileSync(file)).digest('hex'), mtime: statSync(file).mtimeMs }
  const native = spawn(process.execPath, ['-e', 'setInterval(() => {}, 1000)'], { stdio: 'ignore' })
  const alive = () => { try { process.kill(native.pid, 0); return true } catch { return false } }
  const child = spawn(process.execPath, [index], {
    env: { ...process.env, HARNESSPORT_CODEX_ENVIRONMENT: 'env-codex', HARNESSPORT_CODEX_INSTALLATION: 'codex-install', HARNESSPORT_CODEX_SESSIONS: root },
    stdio: ['pipe', 'pipe', 'pipe'],
  })
  let output = ''
  child.stdout.setEncoding('utf8')
  child.stdout.on('data', chunk => { output += chunk })
  const requests = [
    { jsonrpc: '2.0', id: 1, method: 'detect', scope: { environment_id: 'env-codex' }, params: {} },
    { jsonrpc: '2.0', id: 2, method: 'listSessions', scope: { environment_id: 'env-codex' }, params: {} },
    { jsonrpc: '2.0', id: 3, method: 'getHistory', scope: { environment_id: 'env-codex' }, params: { sessionRef: { installation: { environment_id: 'env-codex', engine_id: 'codex', installation_id: 'codex-install' }, native_session_id: 'codex-standalone' } } },
    { jsonrpc: '2.0', id: 4, method: 'shutdown', scope: { environment_id: 'env-codex' }, params: {} },
  ]
  for (const request of requests) child.stdin.write(JSON.stringify(request) + '\n')
  child.stdin.end()
  await new Promise(resolve => child.on('exit', resolve))
  assert.equal(alive(), true, 'независимый native процесс не должен быть затронут')
  assert.equal(createHash('sha256').update(readFileSync(file)).digest('hex'), before.hash)
  assert.equal(statSync(file).mtimeMs, before.mtime)
  assert.match(output, /"id":1/)
  assert.match(output, /codex-standalone/)
  native.kill()
  rmSync(root, { recursive: true, force: true })
})
