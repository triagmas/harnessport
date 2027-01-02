#!/usr/bin/env node
// Автономный DSH Engine Adapter: line JSON-RPC как node-mock, но с двумя
// реальными транспортами (SDK stdio, Web mux), переиспользующими legacy daemon.

import { appendFileSync, readFileSync } from 'node:fs'
import { createInterface } from 'node:readline'
import { createAdapter, handleRequest } from './adapter.mjs'
import { DshSdkTransport } from './transports/sdk.mjs'
import { DshWebTransport } from './transports/web.mjs'
import { FixtureWebTransport } from './transports/fixture.mjs'

const logger = (...parts) => process.stderr.write(parts.join(' ') + '\n')

// Test-only launch trace: доказывает, что discovery и task используют разные
// свежие процессы адаптера. Production allowlist env этот ключ не содержит.
const launchTrace = process.env.HARNESSPORT_DSH_FIXTURE_LAUNCH_TRACE
if (launchTrace) appendFileSync(launchTrace, `${process.pid}\n`)

function buildTransports() {
  const sdk = new DshSdkTransport({
    bin: process.env.HARNESSPORT_DSH_BIN ?? 'dsh',
    profile: process.env.HARNESSPORT_DSH_PROFILE ?? 'harnessport',
    cwd: process.env.HARNESSPORT_DSH_CWD ?? process.cwd(),
    gatewayKey: process.env.HARNESSPORT_GW_KEY ?? 'adapter',
  })
  // Test-only hook: детерминированный session/follow для Core contract test.
  const fixture = process.env.HARNESSPORT_DSH_FOLLOW_FIXTURE
  if (fixture) {
    const framesBySession = JSON.parse(readFileSync(fixture, 'utf8'))
    return {
      sdk,
      web: new FixtureWebTransport({
        framesBySession,
        promptCounter: process.env.HARNESSPORT_DSH_FIXTURE_PROMPT_COUNTER || null,
        promptMode: process.env.HARNESSPORT_DSH_FIXTURE_PROMPT_MODE || '',
      }),
    }
  }
  const webBase = process.env.HARNESSPORT_DSH_WEB_BASE
  const web = webBase ? new DshWebTransport({ base: webBase }) : null
  return { sdk, web }
}

const { sdk, web } = buildTransports()
const adapter = createAdapter({ sdk, web, logger })
// Test-only hook: явно испорченная transport metadata для negative E2E
// (Core обязан fail-closed на unknown/contradictory/ambiguous transport).
const transportsOverride = process.env.HARNESSPORT_DSH_FIXTURE_TRANSPORTS
if (transportsOverride) {
  const parsed = JSON.parse(transportsOverride)
  const originalListSessions = adapter.listSessions.bind(adapter)
  adapter.listSessions = async (params, scope) => {
    const result = await originalListSessions(params, scope)
    for (const session of result.sessions) session.transports = parsed
    return result
  }
}

const rl = createInterface({ input: process.stdin })
let shuttingDown = false
rl.on('line', async line => {
  if (shuttingDown || !line.trim()) return
  let request
  try {
    request = JSON.parse(line)
  } catch {
    process.stdout.write(JSON.stringify({
      jsonrpc: '2.0', id: 0, error: { code: 'ENGINE_ERROR', message: 'malformed JSON' },
    }) + '\n')
    return
  }
  const response = await handleRequest(adapter, request)
  process.stdout.write(JSON.stringify(response) + '\n')
  if (request.method === 'shutdown') {
    shuttingDown = true
    rl.close()
  }
})
