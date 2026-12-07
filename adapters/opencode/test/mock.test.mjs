import test from 'node:test'
import assert from 'node:assert/strict'
import { createServer } from 'node:http'
import { mkdtempSync, writeFileSync, chmodSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createAdapter } from '../adapter.mjs'

const ENV = 'env-opencode'
const sessions = [
  { id: 'ses_1', projectID: 'prj_1', title: 'One', time: { created: 1, updated: 2 }, parentID: null },
]
const messages = [
  { id: 'msg_1', type: 'user', text: 'hello', time: { created: 3 } },
  { id: 'msg_2', type: 'assistant', agent: 'build', model: { providerID: 'p', modelID: 'm' }, time: { created: 4 }, content: [{ type: 'text', text: 'hi' }, { type: 'tool', id: 'call_1', name: 'bash', state: { status: 'completed' }, time: { created: 5 } }] },
]

async function mockServer({ auth = null } = {}) {
  const seen = []
  const server = createServer((req, res) => {
    seen.push({ url: req.url, auth: req.headers.authorization ?? null })
    if (auth && req.headers.authorization !== `Bearer ${auth}`) { res.writeHead(401); res.end('{}'); return }
    if (req.url === '/api/project') { res.writeHead(200, { 'content-type': 'application/json' }); res.end(JSON.stringify([{ id: 'prj_1', canonical: '/work', name: 'work' }])); return }
    if (req.url.startsWith('/api/session?')) { res.writeHead(200, { 'content-type': 'application/json' }); res.end(JSON.stringify({ data: sessions, cursor: { next: null, previous: null } })); return }
    if (req.url === '/api/session/ses_1') { res.writeHead(200, { 'content-type': 'application/json' }); res.end(JSON.stringify(sessions[0])); return }
    if (req.url.startsWith('/api/session/ses_1/message')) { res.writeHead(200, { 'content-type': 'application/json' }); res.end(JSON.stringify({ data: messages, cursor: { next: null, previous: null } })); return }
    res.writeHead(404); res.end('{}')
  })
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
  const endpoint = `http://127.0.0.1:${server.address().port}`
  return { server, endpoint, seen }
}

test('OpenCode documented HTTP read path with mock server', async () => {
  const { server, endpoint, seen } = await mockServer({ auth: 'secret-token' })
  const adapter = createAdapter({ environmentId: ENV, installationId: 'oc', endpoint, auth: 'secret-token', cliPaths: [] })
  const detect = await adapter.detect({ environment_id: ENV })
  assert.equal(detect.find(c => c.name === 'session.read').supported, true)
  assert.equal(detect.find(c => c.name === 'session.watch').supported, false)
  const listed = await adapter.listSessions({}, { environment_id: ENV })
  assert.equal(listed.sessions.length, 1)
  assert.deepEqual(listed.projects, [{ id: 'prj_1', path: '/work', name: 'work' }])
  const history = await adapter.getHistory({ sessionRef: listed.sessions[0] }, { environment_id: ENV })
  assert.deepEqual(history.messages.map(m => m.role), ['user', 'assistant'])
  assert.equal(history.messages[1].blocks[1].type, 'tool')
  assert.ok(seen.every(item => item.auth === 'Bearer secret-token'))
  await adapter.shutdown()
  assert.equal(server.listening, true, 'external mock server не должен останавливаться adapter-ом')
  await new Promise(resolve => server.close(resolve))
})

test('OpenCode rejects remote endpoint, redirects and auth errors', async () => {
  assert.throws(() => createAdapter({ environmentId: ENV, endpoint: 'http://example.com', cliPaths: [] }), e => e.code === 'PERMISSION_REQUIRED')
  const redirect = createServer((req, res) => { res.writeHead(302, { location: 'http://example.com' }); res.end() })
  await new Promise(resolve => redirect.listen(0, '127.0.0.1', resolve))
  const endpoint = `http://127.0.0.1:${redirect.address().port}`
  const adapter = createAdapter({ environmentId: ENV, endpoint, cliPaths: [] })
  await assert.rejects(() => adapter.listSessions({}, { environment_id: ENV }), e => e.code === 'NOT_INSTALLED')
  await new Promise(resolve => redirect.close(resolve))
  const { server, endpoint: authEndpoint } = await mockServer({ auth: 'required' })
  const denied = createAdapter({ environmentId: ENV, endpoint: authEndpoint, cliPaths: [] })
  await assert.rejects(() => denied.listSessions({}, { environment_id: ENV }), e => e.code === 'PERMISSION_REQUIRED')
  await new Promise(resolve => server.close(resolve))
})

test('OpenCode executable discovery counts files, not directories', async () => {
  const root = mkdtempSync(join(tmpdir(), 'hp-oc-bin-'))
  const dir = join(root, 'opencode-dir'); writeFileSync(dir, 'x'); // directory later
  const file = join(root, 'opencode'); writeFileSync(file, '#!/bin/sh\nexit 0\n')
  try { chmodSync(file, 0o755) } catch {}
  const adapter = createAdapter({ environmentId: ENV, endpoint: null, cliPaths: [root, file] })
  const detect = await adapter.detect({ environment_id: ENV })
  assert.match(detect.find(c => c.name === 'session.read').reason, /endpoint не сконфигурирован/)
  const missing = createAdapter({ environmentId: ENV, endpoint: null, cliPaths: [root] })
  const missingDetect = await missing.detect({ environment_id: ENV })
  assert.match(missingDetect.find(c => c.name === 'session.read').reason, /не установлен/)
  rmSync(root, { recursive: true, force: true })
})
