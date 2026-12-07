// Line JSON-RPC loop Pi adapter-а. Discovery/history только read-only.
import { createInterface } from 'node:readline'
import { createAdapter, AdapterError } from './adapter.mjs'

const adapter = createAdapter()
const rl = createInterface({ input: process.stdin, crlfDelay: Infinity })

const write = message => process.stdout.write(`${JSON.stringify(message)}\n`)

rl.on('line', async line => {
  if (line.trim().length === 0) return
  let request
  try {
    request = JSON.parse(line)
  } catch (error) {
    write({ jsonrpc: '2.0', id: null, error: { code: 'ENGINE_ERROR', message: `malformed JSON: ${error.message}` } })
    return
  }
  if (request?.jsonrpc !== '2.0' || (typeof request.id !== 'string' && typeof request.id !== 'number')
    || typeof request.method !== 'string' || request.method.length === 0) {
    write({ jsonrpc: '2.0', id: typeof request?.id === 'string' || typeof request?.id === 'number' ? request.id : null, error: { code: 'ENGINE_ERROR', message: 'нарушен JSON-RPC 2.0 конверт' } })
    return
  }
  try {
    const result = await adapter.handleRequest(request.method, request.params ?? {}, request.scope ?? {})
    write({ jsonrpc: '2.0', id: request.id, result })
  } catch (error) {
    const code = error instanceof AdapterError ? error.code : 'ENGINE_ERROR'
    write({ jsonrpc: '2.0', id: request.id, error: { code, message: error.message ?? String(error) } })
  }
})

process.on('SIGTERM', () => process.exit(0))
process.on('SIGINT', () => process.exit(0))
