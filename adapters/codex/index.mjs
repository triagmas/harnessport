#!/usr/bin/env node
import { createInterface } from 'node:readline'
import { createAdapter } from './adapter.mjs'

const adapter = createAdapter()
const lines = createInterface({ input: process.stdin, crlfDelay: Infinity })
const MAX_FRAME_BYTES = 1048576
function write(value) {
  const line = JSON.stringify(value)
  if (Buffer.byteLength(line, 'utf8') + 1 > MAX_FRAME_BYTES) {
    const error = { jsonrpc: '2.0', id: value.id ?? null, error: { code: 'UNSUPPORTED', message: 'IPC frame превышает 1 MiB' } }
    process.stdout.write(`${JSON.stringify(error)}\n`)
    return
  }
  process.stdout.write(`${line}\n`)
}

lines.on('line', async line => {
  if (!line.trim()) return
  let request
  try { request = JSON.parse(line) } catch {
    write({ jsonrpc: '2.0', id: null, error: { code: 'ENGINE_ERROR', message: 'невалидный JSON' } })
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
    write({ jsonrpc: '2.0', id: request.id, error: { code: error.code ?? 'ENGINE_ERROR', message: error.message } })
  }
})
for (const signal of ['SIGTERM', 'SIGINT']) process.on(signal, () => process.exit(0))
