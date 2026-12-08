import test from 'node:test'
import assert from 'node:assert/strict'
import { createServer } from 'node:http'
import { spawn } from 'node:child_process'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const here = dirname(fileURLToPath(import.meta.url))
const index = join(here, '..', 'index.mjs')

test('OpenCode adapter child exits without stopping external mock server', async () => {
  const server = createServer((req, res) => {
    res.setHeader('content-type', 'application/json')
    if (req.url === '/api/project') return res.end(JSON.stringify([{ id: 'prj_life', canonical: '/life' }]))
    if (req.url.startsWith('/api/session?')) return res.end(JSON.stringify({ data: [{ id: 'ses_life', projectID: 'prj_life', time: { created: 1, updated: 2 } }], cursor: { next: null } }))
    res.statusCode = 404; res.end('{}')
  })
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
  const endpoint = `http://127.0.0.1:${server.address().port}`
  const child = spawn(process.execPath, [index], {
    env: { ...process.env, HARNESSPORT_OPENCODE_ENVIRONMENT: 'env-opencode', HARNESSPORT_OPENCODE_INSTALLATION: 'oc', HARNESSPORT_OPENCODE_ENDPOINT: endpoint, HARNESSPORT_OPENCODE_CLI_PATHS: '' },
    stdio: ['pipe', 'pipe', 'pipe'],
  })
  let output = ''
  child.stdout.setEncoding('utf8')
  child.stdout.on('data', chunk => { output += chunk })
  const requests = [
    { jsonrpc: '2.0', id: 1, method: 'detect', scope: { environment_id: 'env-opencode' }, params: {} },
    { jsonrpc: '2.0', id: 2, method: 'listSessions', scope: { environment_id: 'env-opencode' }, params: {} },
    { jsonrpc: '2.0', id: 3, method: 'shutdown', scope: { environment_id: 'env-opencode' }, params: {} },
  ]
  for (const request of requests) child.stdin.write(JSON.stringify(request) + '\n')
  child.stdin.end()
  await new Promise(resolve => child.on('exit', resolve))
  assert.match(output, /"id":1/)
  assert.match(output, /ses_life/)
  assert.equal(server.listening, true, 'adapter shutdown не должен останавливать внешний сервер')
  await new Promise(resolve => server.close(resolve))
})
