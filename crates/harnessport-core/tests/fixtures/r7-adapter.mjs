#!/usr/bin/env node
// Isolated R7 fixture adapter: JSON-RPC over stdio, no native agent/config.
import { createInterface } from 'node:readline'
import { appendFileSync, closeSync, openSync } from 'node:fs'

const SEND = process.env.R7_FIXTURE_SEND !== '0'
const ACCEPTED_ONLY = process.env.R7_FIXTURE_ACCEPTED_ONLY === '1'
const SEND_MODE = process.env.R7_FIXTURE_SEND_MODE || ''
const DETECT_MODE = process.env.R7_FIXTURE_DETECT_MODE || ''
const BAD_SESSION = process.env.R7_FIXTURE_BAD_SESSION || ''
const INSTALLATION = process.env.R7_FIXTURE_INSTALLATION || 'r7-install'
const ENGINE = process.env.R7_FIXTURE_ENGINE || 'r7-fixture'
const SESSION = process.env.R7_FIXTURE_SESSION || 'ses_r7'
const DELAY = Number(process.env.R7_FIXTURE_DELAY_MS || 0)
const INIT_DELAY = Number(process.env.R7_FIXTURE_INIT_DELAY_MS || 0)
const DETECT_DELAY = Number(process.env.R7_FIXTURE_DETECT_DELAY_MS || 0)
const DETECT_FAIL_AFTER_FIRST = process.env.R7_FIXTURE_DETECT_FAIL_AFTER_FIRST === '1'
const DETECT_MARKER = process.env.R7_FIXTURE_DETECT_MARKER || ''
const LAUNCH_TRACE = process.env.R7_FIXTURE_LAUNCH_TRACE || ''
const TRANSPORTS = process.env.R7_FIXTURE_TRANSPORTS || ''
const LIST_DELAY = Number(process.env.R7_FIXTURE_LIST_DELAY_MS || 0)
const LIST_TRUNCATED = process.env.R7_FIXTURE_LIST_TRUNCATED === '1'
const LIST_REASON = process.env.R7_FIXTURE_LIST_REASON || ''
const HISTORY_DELAY = Number(process.env.R7_FIXTURE_HISTORY_DELAY_MS || 0)
const HISTORY_MODE = process.env.R7_FIXTURE_HISTORY_MODE || 'canonical'
const HISTORY_COUNT = Number(process.env.R7_FIXTURE_HISTORY_COUNT || 0)
const HISTORY_TEXT_LEN = Number(process.env.R7_FIXTURE_HISTORY_TEXT_LEN || 0)
const ACCEPTED_FALSE = process.env.R7_FIXTURE_ACCEPTED_FALSE === '1'
const COUNTER = process.env.R7_SEND_COUNTER
const HISTORY_TRACE = process.env.R7_FIXTURE_HISTORY_TRACE || ''
const trace = label => {
  if (HISTORY_TRACE) appendFileSync(HISTORY_TRACE, `${label}:${HISTORY_MODE}\n`)
}
trace('start')
if (LAUNCH_TRACE) appendFileSync(LAUNCH_TRACE, `${process.pid}\n`)
let sendCount = 0
let attachmentCount = 0
const attachments = new Map()
const respond = (id, payload) => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id, ...payload }) + '\n')
const error = (id, code, message) => respond(id, { error: { code, message } })
const sessionRef = () => ({
  installation: { environment_id: 'env-r7', engine_id: ENGINE, installation_id: INSTALLATION },
  native_session_id: SESSION,
  project_id: 'proj-r7',
})

const rl = createInterface({ input: process.stdin })
rl.on('line', (line) => {
  if (!line.trim()) return
  const request = JSON.parse(line)
  const { id, method, params, scope } = request
  if (method === 'initialize') {
    const result = { sdkApi: '1', pluginId: 'harnessport-r7-fixture' }
    if (INIT_DELAY > 0) return setTimeout(() => respond(id, { result }), INIT_DELAY)
    return respond(id, { result })
  }
  if (method === 'detect') {
    // Test hook: first adapter process (discovery) detects normally; later
    // processes (task-owned worker) see the configured detect failure.
    let failDetect = DETECT_MODE === 'malformed'
    if (failDetect && DETECT_FAIL_AFTER_FIRST && DETECT_MARKER) {
      try {
        closeSync(openSync(DETECT_MARKER, 'wx'))
        failDetect = false
      } catch (error) {
        if (error?.code !== 'EEXIST') throw error
      }
    }
    const detectResult = () => respond(id, { result: [
      { name: 'session.read', supported: true, reason: null, limits: null },
      { name: 'history.read', supported: HISTORY_MODE !== 'unsupported', reason: HISTORY_MODE === 'unsupported' ? 'fixture history disabled' : null, limits: null },
      { name: 'session.send', supported: SEND, reason: SEND ? null : 'fixture send disabled', limits: null },
      { name: 'session.attach', supported: true, reason: null, limits: { modes: ['observe'] } },
      { name: 'session.watch', supported: false, reason: 'fixture uses attach', limits: null },
    ] })
    if (DETECT_DELAY > 0) {
      if (failDetect) return setTimeout(() => { process.stdout.write('{broken-json\n') }, DETECT_DELAY)
      return setTimeout(detectResult, DETECT_DELAY)
    }
    if (failDetect) {
      process.stdout.write('{broken-json\n')
      return
    }
    if (DETECT_MODE === 'nested') {
      // Synthetic bounded nested response (well under frame limit) must become
      // a typed error without crashing Core.
      process.stdout.write(
        '{"jsonrpc":"2.0","id":' + id + ',"result":' + '['.repeat(200) + '0' + ']'.repeat(200) + '}\n',
      )
      return
    }
    return detectResult()
  }
  if (method === 'listSessions') {
    const session = sessionRef()
    if (TRANSPORTS) {
      const parsed = JSON.parse(TRANSPORTS)
      session.transports = parsed
    }
    const result = { sessions: [session] }
    if (LIST_TRUNCATED) {
      result.truncated = true
      if (LIST_REASON) result.reason = LIST_REASON
    }
    if (LIST_DELAY > 0) return setTimeout(() => respond(id, { result }), LIST_DELAY)
    return respond(id, { result })
  }
  if (method === 'getHistory') {
    trace('getHistory')
    if (HISTORY_MODE === 'unsupported') return error(id, 'UNSUPPORTED', 'fixture history disabled')
    let messages
    if (HISTORY_COUNT > 0) {
      messages = Array.from({ length: HISTORY_COUNT }, (_, index) => ({
        id: `m${index + 1}`,
        role: index % 2 === 0 ? 'user' : 'assistant',
        blocks: [{ type: 'text', text: HISTORY_TEXT_LEN > 0 ? String(index + 1).padEnd(HISTORY_TEXT_LEN, 'x') : `history-${index + 1}` }],
      }))
    } else {
      messages = [
        { id: 'm1', role: 'user', blocks: [{ type: 'text', text: 'fixture question' }] },
        { id: 'm2', role: 'assistant', blocks: [{ type: 'text', text: 'fixture answer' }] },
      ]
    }
    const result = {
      schema: 'harnessport.history.v1',
      session_ref: sessionRef(), source: 'r7-fixture',
      messages,
    }
    if (HISTORY_MODE === 'legacy') {
      delete result.schema
      result.messages = [
        { id: 'm1', role: 'user', text: 'fixture question' },
        { id: 'm2', role: 'assistant', text: 'fixture answer' },
      ]
    } else if (HISTORY_MODE === 'foreign') {
      result.session_ref = { ...sessionRef(), native_session_id: 'ses_foreign' }
    } else if (HISTORY_MODE === 'malformed') {
      result.messages = [{ id: 'm1', role: 'user' }]
    }
    if (HISTORY_DELAY > 0) return setTimeout(() => respond(id, { result }), HISTORY_DELAY)
    return respond(id, { result })
  }
  if (method === 'sendMessage') {
    if (!SEND) return error(id, 'UNSUPPORTED', 'fixture send disabled')
    if (!scope?.environment_id || scope.environment_id !== 'env-r7') {
      return error(id, 'PERMISSION_REQUIRED', 'send scope mismatch')
    }
    sendCount += 1
    if (COUNTER) appendFileSync(COUNTER, 'send\n')
    // Post-dispatch transport failure fixtures: счётчик уже увеличен.
    if (SEND_MODE === 'disconnect') process.exit(0)
    if (SEND_MODE === 'malformed') {
      process.stdout.write('{malformed-json\n')
      return
    }
    const result = { accepted: !ACCEPTED_FALSE, requestId: params?.requestId ?? null, sendCount }
    if (BAD_SESSION !== 'missing') {
      result.session_ref = { ...sessionRef(), native_session_id: BAD_SESSION === 'foreign' ? 'ses_foreign' : sessionRef().native_session_id }
    }
    if (!ACCEPTED_ONLY) result.status = 'completed'
    if (DELAY > 0) return setTimeout(() => respond(id, { result }), DELAY)
    return respond(id, { result })
  }
  if (method === 'attachSession') {
    if (params?.mode === 'control') return error(id, 'UNSUPPORTED', 'controller unsupported')
    attachmentCount += 1
    const attachmentId = `att-${attachmentCount}`
    attachments.set(attachmentId, { closed: false })
    return respond(id, { result: { attachment_id: attachmentId, mode: 'observe', session_ref: sessionRef() } })
  }
  if (method === 'nextAttachEvents') {
    const att = attachments.get(params?.attachmentId)
    if (!att) return error(id, 'UNSUPPORTED', 'attachment not found')
    if (!att.closed) {
      att.closed = true
      return respond(id, { result: { events: [{ session_ref: sessionRef(), kind: 'session' }], closed: false } })
    }
    return respond(id, { result: { events: [], closed: true } })
  }
  if (method === 'detachAttachment') {
    if (!attachments.has(params?.attachmentId)) return error(id, 'UNSUPPORTED', 'attachment not found')
    attachments.delete(params?.attachmentId)
    return respond(id, { result: { detached: true } })
  }
  if (method === 'shutdown') {
    respond(id, { result: { stopped: true } })
    rl.close()
    return
  }
  return error(id, 'UNSUPPORTED', `unknown method ${method}`)
})
