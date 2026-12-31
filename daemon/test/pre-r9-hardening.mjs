// P1-2/P2-1: изолированный E2E loopback-демона с фейковыми dsh/web/plugin.
// Проверяет Unicode-секреты, Origin/CSRF/MIME/лимиты/deadline до upstream,
// успешный CLI/browser путь и редакцию DEBUG-событий.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { chmodSync, mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { createServer as createHttpServer, request as httpRequest } from 'node:http'
import { createServer as createNetServer, connect as netConnect } from 'node:net'
import { join, dirname } from 'node:path'
import { tmpdir } from 'node:os'
import { fileURLToPath } from 'node:url'
import { randomBytes } from 'node:crypto'

const here = dirname(fileURLToPath(import.meta.url))
const SERVER = join(here, '..', 'src', 'server.mjs')
const ROOT = mkdtempSync(join(tmpdir(), 'harnessport-pre-r9-'))
const STATE = join(ROOT, 'state')
const DSH_HOME = join(ROOT, 'dsh-home')
const BIN = join(ROOT, 'bin')
const WEB_TOKEN = 'mock-web-token-for-pre-r9-test-0001'
const EVENT_SECRET = 'SECRET-EVENT-CANARY'
const DATA_SECRET = 'SECRET-DATA-CANARY'
const results = []
const check = (name, ok, detail = '') => {
  results.push(Boolean(ok))
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${detail ? ' — ' + detail : ''}`)
}
const checkAsync = async (name, fn) => {
  try {
    await fn()
    check(name, true)
  } catch (error) {
    check(name, false, error.message)
  }
}
const freePort = () => new Promise((resolve, reject) => {
  const server = createNetServer()
  server.once('error', reject)
  server.listen(0, '127.0.0.1', () => {
    const { port } = server.address()
    server.close(() => resolve(port))
  })
})

mkdirSync(STATE, { recursive: true })
mkdirSync(DSH_HOME, { recursive: true })
mkdirSync(BIN, { recursive: true })

const fakeDsh = join(BIN, 'dsh')
writeFileSync(fakeDsh, `#!/usr/bin/env node
if (process.argv.includes('--version')) { console.log('0.2.2-rc.3'); process.exit(0) }
const readline = require('node:readline')
const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity })
const send = obj => process.stdout.write(JSON.stringify(obj) + '\\n')
rl.on('line', line => {
  if (!line.trim()) return
  let req
  try { req = JSON.parse(line) } catch { return }
  if (req.method === 'initialize') {
    send({ jsonrpc: '2.0', id: req.id, result: { sdkApi: '1', ok: true } })
    setTimeout(() => send({
      jsonrpc: '2.0', method: 'session.event',
      params: {
        sessionId: 'native-unknown',
        event: {
          type: 'unknown/private-event',
          secret: ${JSON.stringify(EVENT_SECRET)},
          data: { text: ${JSON.stringify(DATA_SECRET)} },
        },
      },
    }), 150)
  } else if (req.method === 'session/prompt') {
    send({ jsonrpc: '2.0', id: req.id, result: { accepted: true } })
  } else if (req.id !== undefined) {
    send({ jsonrpc: '2.0', id: req.id, result: {} })
  }
})
process.stdin.on('end', () => process.exit(0))
`)
chmodSync(fakeDsh, 0o755)

const markerPath = join(ROOT, 'plugin-markers.log')
const fakePlugin = join(BIN, 'plugin')
writeFileSync(fakePlugin, `#!/bin/sh
printf '%s\\n' "$*" >> "$HARNESSPORT_PLUGIN_MARKER"
echo fake-plugin-ok
exit 0
`)
chmodSync(fakePlugin, 0o755)
const pluginInvocations = () => {
  try {
    return readFileSync(markerPath, 'utf8').trim().split('\n').filter(Boolean)
  } catch {
    return []
  }
}
const indexPath = join(ROOT, 'backend-index.json')
writeFileSync(indexPath, JSON.stringify({
  format: 1,
  plugins: [{ name: 'fake-plugin', versions: [{ version: '1.0.0', source: 'local' }] }],
}))

const webStats = { requests: 0, logins: 0, prompts: 0 }
const webServer = createHttpServer((req, res) => {
  webStats.requests += 1
  const url = new URL(req.url, 'http://127.0.0.1')
  if (req.method === 'GET' && url.pathname === '/') {
    webStats.logins += 1
    res.writeHead(303, { 'set-cookie': 'mock_web=ok; Path=/; HttpOnly' })
    res.end()
    return
  }
  let raw = ''
  req.on('data', chunk => { raw += chunk })
  req.on('end', () => {
    if (req.method === 'POST' && url.pathname === '/api/session/prompt') {
      webStats.prompts += 1
      let rpcId = 'x'
      try { rpcId = JSON.parse(raw).rpcId ?? 'x' } catch {}
      res.writeHead(200, { 'content-type': 'application/json' })
      res.end(JSON.stringify({
        type: 'server-response',
        rpcId,
        result: { ok: true, value: { accepted: true } },
      }))
      return
    }
    res.writeHead(404, { 'content-type': 'text/plain' })
    res.end('not found')
  })
})
await new Promise(resolve => webServer.listen(0, '127.0.0.1', resolve))
const webPort = webServer.address().port
const serverPort = await freePort()
const origin = `http://127.0.0.1:${serverPort}`
const foreignOrigin = 'http://evil.example'

const daemon = spawn(process.execPath, [SERVER], {
  env: {
    ...process.env,
    PATH: `${BIN}:${process.env.PATH}`,
    HARNESSPORT_HOME: STATE,
    HARNESSPORT_PROFILE: 'harnessport',
    HARNESSPORT_PORT: String(serverPort),
    HARNESSPORT_ORIGINS: `${origin},http://localhost:${serverPort}`,
    HARNESSPORT_BACKEND_INDEX: indexPath,
    HARNESSPORT_PLUGIN_BIN: fakePlugin,
    HARNESSPORT_PLUGIN_MARKER: markerPath,
    HARNESSPORT_UPSTREAM_KEY: 'dummy-upstream-key',
    HARNESSPORT_WRITE_BODY_LIMIT: '128',
    HARNESSPORT_WRITE_BODY_TIMEOUT_MS: '150',
    HARNESSPORT_DEBUG: '1',
    DSH_HOME,
    DSH_WEB_BASE: `http://127.0.0.1:${webPort}`,
    DSH_WEB_TOKEN: WEB_TOKEN,
  },
  stdio: ['ignore', 'pipe', 'pipe'],
})
let daemonLogs = ''
daemon.stdout.on('data', chunk => { daemonLogs += chunk })
daemon.stderr.on('data', chunk => { daemonLogs += chunk })
const daemonExited = new Promise(resolve => daemon.once('close', code => resolve(code)))

const sleep = ms => new Promise(resolve => setTimeout(resolve, ms))
async function waitFor(predicate, timeoutMs, label) {
  const deadline = Date.now() + timeoutMs
  while (Date.now() < deadline) {
    if (predicate()) return
    await sleep(25)
  }
  throw new Error(`timeout waiting for ${label}`)
}

function request({ method = 'GET', path = '/', headers = {}, body }) {
  return new Promise((resolve, reject) => {
    const req = httpRequest({
      host: '127.0.0.1',
      port: serverPort,
      method,
      path,
      headers: { connection: 'close', ...headers },
    }, res => {
      const chunks = []
      res.on('data', chunk => chunks.push(chunk))
      res.on('end', () => resolve({
        status: res.statusCode,
        headers: res.headers,
        body: Buffer.concat(chunks).toString('utf8'),
      }))
    })
    req.on('error', reject)
    if (body !== undefined) req.write(body)
    req.end()
  })
}

const jsonHeaders = headers => ({ 'content-type': 'application/json', ...headers })

function slowBodyRequest({ path, headers, partial = '{"name":' }) {
  return new Promise((resolve, reject) => {
    let settled = false
    const finish = (error, value) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      try { req.destroy() } catch {}
      if (error) reject(error)
      else resolve(value)
    }
    const req = httpRequest({
      host: '127.0.0.1',
      port: serverPort,
      method: 'POST',
      path,
      headers: { connection: 'close', 'content-length': '1000', ...headers },
    }, res => {
      const chunks = []
      res.on('data', chunk => chunks.push(chunk))
      res.on('end', () => finish(null, {
        status: res.statusCode,
        headers: res.headers,
        body: Buffer.concat(chunks).toString('utf8'),
      }))
    })
    req.on('error', error => finish(error))
    const timer = setTimeout(() => finish(new Error('slow body response timeout')), 4000)
    req.write(partial)
  })
}

// Минимальный raw WebSocket-клиент (только рукопожатие + чтение server frames).
function wsConnect({ headers }) {
  return new Promise((resolve, reject) => {
    const socket = netConnect({ host: '127.0.0.1', port: serverPort })
    let buffer = Buffer.alloc(0)
    let handshake = false
    let settled = false
    const messages = []
    const waiters = []
    const client = {
      statusLine: '',
      messages,
      close() { socket.destroy() },
      waitFor(predicate, timeoutMs = 5000) {
        const existing = messages.find(predicate)
        if (existing) return Promise.resolve(existing)
        return new Promise((res, rej) => {
          const waiter = { predicate, res, rej }
          waiters.push(waiter)
          setTimeout(() => {
            const index = waiters.indexOf(waiter)
            if (index >= 0) {
              waiters.splice(index, 1)
              rej(new Error(`timeout waiting ws message; got ${JSON.stringify(messages)}`))
            }
          }, timeoutMs)
        })
      },
    }
    const dispatch = message => {
      messages.push(message)
      for (let index = waiters.length - 1; index >= 0; index -= 1) {
        const waiter = waiters[index]
        if (!waiter.predicate(message)) continue
        waiters.splice(index, 1)
        waiter.res(message)
      }
    }
    const parseFrames = () => {
      while (buffer.length >= 2) {
        const opcode = buffer[0] & 0x0f
        const masked = (buffer[1] & 0x80) !== 0
        let length = buffer[1] & 0x7f
        let offset = 2
        if (length === 126) {
          if (buffer.length < 4) return
          length = buffer.readUInt16BE(2)
          offset = 4
        } else if (length === 127) {
          if (buffer.length < 10) return
          length = Number(buffer.readBigUInt64BE(2))
          offset = 10
        }
        const maskOffset = masked ? 4 : 0
        if (buffer.length < offset + maskOffset + length) return
        let payload = buffer.subarray(offset + maskOffset, offset + maskOffset + length)
        if (masked) {
          const mask = buffer.subarray(offset, offset + 4)
          payload = Buffer.from(payload.map((byte, i) => byte ^ mask[i % 4]))
        }
        buffer = buffer.subarray(offset + maskOffset + length)
        if (opcode === 0x1) {
          try { dispatch(JSON.parse(payload.toString('utf8'))) } catch {}
        }
      }
    }
    const settle = value => {
      if (settled) return
      settled = true
      resolve(value)
    }
    socket.on('connect', () => {
      const key = randomBytes(16).toString('base64')
      const lines = [
        'GET /ws HTTP/1.1',
        `Host: 127.0.0.1:${serverPort}`,
        'Upgrade: websocket',
        'Connection: Upgrade',
        `Sec-WebSocket-Key: ${key}`,
        'Sec-WebSocket-Version: 13',
        ...Object.entries(headers).map(([name, value]) => `${name}: ${value}`),
        '',
        '',
      ].join('\r\n')
      socket.write(Buffer.from(lines, 'latin1'))
    })
    socket.on('data', chunk => {
      buffer = Buffer.concat([buffer, chunk])
      if (!handshake) {
        const index = buffer.indexOf('\r\n\r\n')
        if (index < 0) return
        client.statusLine = buffer.subarray(0, index).toString('utf8').split('\r\n')[0]
        buffer = buffer.subarray(index + 4)
        handshake = true
        settle(client)
        if (!/ 101 /.test(client.statusLine)) return
      }
      parseFrames()
    })
    socket.on('error', error => { if (!handshake) reject(error) })
    socket.on('close', () => { if (!handshake) reject(new Error('ws closed before handshake')) })
  })
}

let wsClient = null
try {
  await waitFor(() => daemonLogs.includes('listening'), 15000, 'daemon listening')
  const token = readFileSync(join(STATE, 'token'), 'utf8').trim()
  assert.match(token, /^[0-9a-f]{64}$/)
  const cookie = `harnessport_token=${token}`
  const bearer = `Bearer ${token}`
  const unicodeToken = 'é'.repeat(token.length)
  assert.equal(unicodeToken.length, token.length)
  assert.notEqual(Buffer.byteLength(unicodeToken, 'utf8'), token.length)

  // --- P1-2: Unicode-секреты не роняют сервер ---
  await checkAsync('unicode query token rejected 401 without crash', async () => {
    const response = await request({ path: `/?token=${encodeURIComponent(unicodeToken)}` })
    assert.equal(response.status, 401, response.body)
  })
  await checkAsync('unicode cookie rejected 401 and server remains alive', async () => {
    const response = await request({ path: '/', headers: { cookie: `harnessport_token=${unicodeToken}` } })
    assert.equal(response.status, 401, response.body)
    const valid = await request({ path: `/?token=${token}` })
    assert.equal(valid.status, 302)
    assert.match(valid.headers['set-cookie']?.[0] ?? '', /harnessport_token=/)
    const page = await request({ path: '/', headers: { cookie } })
    assert.equal(page.status, 200, 'valid token still works after unicode probes')
  })
  await checkAsync('unicode WS cookie gets 401 and valid WS still upgrades', async () => {
    const bad = await wsConnect({ headers: { Origin: origin, Cookie: `harnessport_token=${unicodeToken}` } })
    assert.match(bad.statusLine, /^HTTP\/1\.1 401 /, bad.statusLine)
    bad.close()
    wsClient = await wsConnect({ headers: { Origin: origin, Cookie: cookie } })
    assert.match(wsClient.statusLine, /^HTTP\/1\.1 101 /, wsClient.statusLine)
    await wsClient.waitFor(message => message.type === 'session')
    await wsClient.waitFor(message => message.type === 'ready')
  })

  // --- P2-2 DEBUG: неизвестное событие редактируется ---
  await checkAsync('DEBUG unknown event logs structure only without secret values', async () => {
    await waitFor(() => daemonLogs.includes('[event]'), 5000, 'DEBUG [event] log')
    assert.match(daemonLogs, /redacted: true/)
    assert.match(daemonLogs, /unknown\/private-event/)
    assert.ok(!daemonLogs.includes(EVENT_SECRET), 'event secret leaked to log')
    assert.ok(!daemonLogs.includes(DATA_SECRET), 'event data leaked to log')
  })

  // --- P2-1: write-маршруты: auth/Origin/MIME/limit/deadline до side effects ---
  const endpoints = [
    {
      path: '/api/prompt',
      body: JSON.stringify({ sessionId: 'web-1', text: 'hello' }),
      slowHeaders: headers => jsonHeaders(headers),
      successViaBearer: async () => {
        const before = { web: webStats.requests, prompts: webStats.prompts, plugins: pluginInvocations().length }
        const response = await request({
          method: 'POST',
          path: '/api/prompt',
          headers: jsonHeaders({ authorization: bearer }),
          body: JSON.stringify({ sessionId: 'web-1', text: 'hello' }),
        })
        assert.equal(response.status, 200, response.body)
        assert.equal(JSON.parse(response.body).accepted, true)
        assert.equal(webStats.prompts, before.prompts + 1, 'upstream prompt reached once')
        assert.equal(pluginInvocations().length, before.plugins, 'plugin not involved')
      },
    },
    {
      path: '/api/backend-install',
      body: JSON.stringify({ name: 'fake-plugin' }),
      slowHeaders: headers => jsonHeaders(headers),
      successViaCookie: async () => {
        const before = { web: webStats.requests, plugins: pluginInvocations().length }
        const response = await request({
          method: 'POST',
          path: '/api/backend-install',
          headers: jsonHeaders({ origin, cookie }),
          body: JSON.stringify({ name: 'fake-plugin' }),
        })
        assert.equal(response.status, 200, response.body)
        assert.equal(JSON.parse(response.body).ok, true)
        assert.equal(webStats.requests, before.web, 'backend install not call web')
        const calls = pluginInvocations()
        assert.equal(calls.length, before.plugins + 1, 'plugin invoked once')
        assert.match(calls.at(-1), /plugin --profile harnessport add fake-plugin/)
      },
    },
  ]

  for (const endpoint of endpoints) {
    const cases = [
      {
        name: 'no auth',
        headers: {},
        expected: 401,
      },
      {
        name: 'query token only',
        path: `${endpoint.path}?token=${token}`,
        headers: {},
        expected: 401,
      },
      {
        name: 'wrong cookie',
        headers: { cookie: 'harnessport_token=wrong' },
        expected: 401,
      },
      {
        name: 'cookie without Origin',
        headers: { cookie },
        expected: 403,
      },
      {
        name: 'cookie with foreign Origin',
        headers: { cookie, origin: foreignOrigin },
        expected: 403,
      },
      {
        name: 'cookie with Origin suffix trick',
        headers: { cookie, origin: `${origin}.evil` },
        expected: 403,
      },
      {
        name: 'cookie with null Origin',
        headers: { cookie, origin: 'null' },
        expected: 403,
      },
      {
        name: 'cookie approved Origin without content-type',
        headers: { cookie, origin },
        expected: 415,
      },
      {
        name: 'cookie approved Origin with text/plain',
        headers: { cookie, origin, 'content-type': 'text/plain' },
        expected: 415,
      },
      {
        name: 'cookie approved Origin with oversized body',
        headers: jsonHeaders({ cookie, origin }),
        body: JSON.stringify({ x: 'a'.repeat(300) }),
        expected: 413,
      },
      {
        name: 'cookie approved Origin with malformed JSON',
        headers: jsonHeaders({ cookie, origin }),
        body: '{',
        expected: 400,
      },
      {
        name: 'cookie approved Origin missing required field',
        headers: jsonHeaders({ cookie, origin }),
        body: JSON.stringify({ foo: 1 }),
        expected: 400,
      },
      {
        name: 'cookie approved Origin cross-site fetch metadata',
        headers: jsonHeaders({ cookie, origin, 'sec-fetch-site': 'cross-site' }),
        expected: 403,
      },
      {
        name: 'bearer with foreign Origin',
        headers: jsonHeaders({ authorization: bearer, origin: foreignOrigin }),
        expected: 403,
      },
      {
        name: 'bearer with malformed scheme',
        headers: jsonHeaders({ authorization: `Basic ${token}` }),
        expected: 401,
      },
    ]
    for (const testCase of cases) {
      await checkAsync(`${endpoint.path}: ${testCase.name} → ${testCase.expected}`, async () => {
        const before = { web: webStats.requests, prompts: webStats.prompts, plugins: pluginInvocations().length }
        const response = await request({
          method: 'POST',
          path: testCase.path ?? endpoint.path,
          headers: testCase.headers,
          body: testCase.body ?? endpoint.body,
        })
        assert.equal(response.status, testCase.expected, response.body)
        assert.deepEqual(
          { web: webStats.requests, prompts: webStats.prompts, plugins: pluginInvocations().length },
          before,
          'rejected write must not reach upstream/plugin',
        )
      })
    }
    await checkAsync(`${endpoint.path}: slow body deadline → 408 without side effects`, async () => {
      const before = { web: webStats.requests, prompts: webStats.prompts, plugins: pluginInvocations().length }
      const response = await slowBodyRequest({
        path: endpoint.path,
        headers: endpoint.slowHeaders({ cookie, origin }),
      })
      assert.equal(response.status, 408, response.body)
      assert.deepEqual(
        { web: webStats.requests, prompts: webStats.prompts, plugins: pluginInvocations().length },
        before,
        'timeout must not reach upstream/plugin',
      )
    })
    if (endpoint.successViaBearer) {
      await checkAsync(`${endpoint.path}: valid bearer CLI success`, endpoint.successViaBearer)
    }
    if (endpoint.successViaCookie) {
      await checkAsync(`${endpoint.path}: valid cookie+origin success`, endpoint.successViaCookie)
    }
  }

  // --- unknown plugin после полной авторизации: 404 без установки ---
  await checkAsync('authenticated unknown plugin → 404 without plugin invocation', async () => {
    const before = { web: webStats.requests, plugins: pluginInvocations().length }
    const response = await request({
      method: 'POST',
      path: '/api/backend-install',
      headers: jsonHeaders({ cookie, origin }),
      body: JSON.stringify({ name: 'no-such-plugin' }),
    })
    assert.equal(response.status, 404, response.body)
    assert.equal(pluginInvocations().length, before.plugins, 'unknown plugin not installed')
    assert.equal(webStats.requests, before.web)
  })

  // Сервер жив после всех отказов и Unicode-проб.
  await checkAsync('server remains alive after rejection matrix', async () => {
    const response = await request({ path: `/?token=${token}` })
    assert.equal(response.status, 302)
  })
} catch (error) {
  check('fatal test error', false, error.message)
  if (process.env.PRE_R9_SHOW_LOGS === '1') console.log(daemonLogs)
} finally {
  wsClient?.close()
  daemon.kill('SIGTERM')
  await Promise.race([daemonExited, sleep(3000)])
  if (daemon.exitCode === null) daemon.kill('SIGKILL')
  await Promise.race([daemonExited, sleep(1000)])
  await new Promise(resolve => webServer.close(resolve))
  try { rmSync(ROOT, { recursive: true, force: true }) } catch {}
}

const failed = results.filter(ok => !ok).length
if (failed > 0) {
  console.log(`FAILED ${failed}/${results.length}`)
  process.exit(1)
}
console.log(`OK ${results.length}/${results.length}`)
