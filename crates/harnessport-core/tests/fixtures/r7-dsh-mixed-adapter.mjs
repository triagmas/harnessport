#!/usr/bin/env node
// R7 fixture: actual DSH adapter with actual SDK+Web transports. Web RPC is
// injected so no native dsh or listening web server is started.
import { createInterface } from 'node:readline'
import { createAdapter, handleRequest } from '../../../../adapters/dsh/adapter.mjs'
import { DshSdkTransport } from '../../../../adapters/dsh/transports/sdk.mjs'
import { DshWebTransport } from '../../../../adapters/dsh/transports/web.mjs'

const sdk = new DshSdkTransport({ bin: process.execPath, binArgs: [] })
const web = new DshWebTransport({
  base: 'http://127.0.0.1:3080',
  deps: {
    loadToken: () => 'fixture-token',
    login: async () => 'cookie=fixture',
    rpc: async (_base, _cookie, method) => {
      if (method === 'session/list') return { items: [{ sessionId: 'web-1' }] }
      if (method === 'session/prompt') return { accepted: true }
      throw new Error(`unexpected fixture rpc ${method}`)
    },
  },
})
const adapter = createAdapter({ sdk, web })

const rl = createInterface({ input: process.stdin })
rl.on('line', async line => {
  if (!line.trim()) return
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
  if (request.method === 'shutdown') rl.close()
})
