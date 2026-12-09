#!/usr/bin/env node
import { createInterface } from 'node:readline'

const SEND = process.env.R7_FIXTURE_SEND !== '0'
let sendCount = 0
const respond = (id, payload) => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id, ...payload }) + '\n')
const error = (id, code, message) => respond(id, { error: { code, message } })

const rl = createInterface({ input: process.stdin })
rl.on('line', (line) => {
  if (!line.trim()) return
  const request = JSON.parse(line)
  const { id, method, params, scope } = request
  if (method === 'initialize') return respond(id, { result: { sdkApi: '1', pluginId: 'harnessport-r7-fixture' } })
  if (method === 'detect') {
    return respond(id, { result: [
      { name: 'session.read', supported: true, reason: null, limits: null },
      { name: 'session.send', supported: SEND, reason: SEND ? null : 'fixture send disabled', limits: null },
      { name: 'session.watch', supported: false, reason: 'fixture observer only', limits: null },
    ] })
  }
  if (method === 'listSessions') {
    return respond(id, { result: { sessions: [{
      installation: { environment_id: 'env-r7', engine_id: 'r7-fixture', installation_id: 'r7-install' },
      native_session_id: 'ses_r7', project_id: 'proj-r7',
    }] } })
  }
  if (method === 'getHistory') return respond(id, { result: { messages: [], source: 'r7-fixture' } })
  if (method === 'sendMessage') {
    if (!SEND) return error(id, 'UNSUPPORTED', 'fixture send disabled')
    if (!scope?.environment_id || scope.environment_id !== 'env-r7') {
      return error(id, 'PERMISSION_REQUIRED', 'send scope mismatch')
    }
    sendCount += 1
    return respond(id, { result: { accepted: true, requestId: params?.requestId ?? null, sendCount } })
  }
  if (method === 'shutdown') {
    respond(id, { result: { stopped: true } })
    rl.close()
    return
  }
  return error(id, 'UNSUPPORTED', `unknown method ${method}`)
})
