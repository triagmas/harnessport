#!/usr/bin/env node
// Автономный DSH Engine Adapter: line JSON-RPC как node-mock, но с двумя
// реальными транспортами (SDK stdio, Web mux), переиспользующими legacy daemon.

import { createInterface } from 'node:readline'
import { createAdapter, handleRequest } from './adapter.mjs'
import { DshSdkTransport } from './transports/sdk.mjs'
import { DshWebTransport } from './transports/web.mjs'

const logger = (...parts) => process.stderr.write(parts.join(' ') + '\n')

function buildTransports() {
  const sdk = new DshSdkTransport({
    bin: process.env.HARNESSPORT_DSH_BIN ?? 'dsh',
    profile: process.env.HARNESSPORT_DSH_PROFILE ?? 'harnessport',
    cwd: process.env.HARNESSPORT_DSH_CWD ?? process.cwd(),
    gatewayKey: process.env.HARNESSPORT_GW_KEY ?? 'adapter',
  })
  const webBase = process.env.HARNESSPORT_DSH_WEB_BASE
  const web = webBase ? new DshWebTransport({ base: webBase }) : null
  return { sdk, web }
}

const { sdk, web } = buildTransports()
const adapter = createAdapter({ sdk, web, logger })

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
