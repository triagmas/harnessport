import test from 'node:test'
import assert from 'node:assert/strict'
import { createServer } from 'node:http'
import { createAdapter } from '../adapter.mjs'

const ENV = 'env-opencode'
const INSTALL = 'opencode-install'
const SESSION = 'ses_live'

function event(id, type, data, created, sessionID = SESSION) {
  return { id, type, created, data: { sessionID, ...data } }
}
function sse(res, raw, id) {
  res.write(`id: ${id}\nevent: ${raw.type}\ndata: ${JSON.stringify(raw)}\n\n`)
}
function ref() {
  return { installation: { environment_id: ENV, engine_id: 'opencode', installation_id: INSTALL }, native_session_id: SESSION }
}
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms))

test('OpenCode SSE attach: two observers, reconnect/replay/dedup, foreign filter, detach', async () => {
  let connection = 0
  const server = createServer((req, res) => {
    if (req.url === '/api/project') { res.setHeader('content-type', 'application/json'); res.end('[]'); return }
    if (req.url.startsWith('/api/event')) {
      connection += 1
      res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' })
      const last = req.headers['last-event-id']
      if (last) {
        sse(res, event('evt_2', 'session.tool.called', { id: 'call_1', input: {}, executed: true }, 2), 'evt_2')
        sse(res, event('evt_3', 'permission.asked', { id: 'perm_1', action: 'bash', resources: ['x'] }, 4), 'evt_3')
        sse(res, event('evt_4', 'session.execution.succeeded', {}, 5), 'evt_4')
        return
      }
      sse(res, event('evt_1', 'session.text.delta', { assistantMessageID: 'm1', ordinal: 0, delta: 'a' }, 1), 'evt_1')
      sse(res, event('evt_2', 'session.tool.called', { id: 'call_1', input: {}, executed: true }, 2), 'evt_2')
      sse(res, event('evt_foreign', 'session.text.delta', { assistantMessageID: 'm2', ordinal: 0, delta: 'x' }, 3, 'ses_other'), 'evt_foreign')
      res.end()
      return
    }
    res.statusCode = 404; res.end('{}')
  })
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
  const endpoint = `http://127.0.0.1:${server.address().port}`
  const adapter = createAdapter({ environmentId: ENV, installationId: INSTALL, endpoint, cliPaths: [] })
  await assert.rejects(() => adapter.attachSession({ sessionRef: ref(), mode: 'control' }, { environment_id: ENV }), e => e.code === 'UNSUPPORTED')
  const a = await adapter.attachSession({ sessionRef: ref(), mode: 'observe' }, { environment_id: ENV })
  assert.equal(a.mode, 'observe')
  assert.equal(a.transport, 'sse')
  const b = await adapter.attachSession({ sessionRef: ref(), mode: 'observe' }, { environment_id: ENV })
  const collect = async (attachment) => {
    const seen = new Map()
    let gap = false
    for (let i = 0; i < 100; i += 1) {
      const batch = await adapter.nextAttachEvents({ attachmentId: attachment.attachment_id, maxEvents: 10 }, {})
      gap ||= batch.gap
      for (const ev of batch.events) seen.set(ev.id, ev)
      if (seen.has('evt_4') || batch.closed) break
      await sleep(20)
    }
    return { seen, gap }
  }
  const ra = await collect(a)
  const rb = await collect(b)
  assert.deepEqual([...ra.seen.keys()], ['evt_1', 'evt_2', 'evt_3', 'evt_4'])
  assert.ok(!ra.seen.has('evt_foreign'))
  assert.equal(ra.seen.get('evt_3').kind, 'approval.asked')
  assert.equal(ra.seen.get('evt_2').kind, 'tool.called')
  assert.deepEqual([...rb.seen.keys()], ['evt_1', 'evt_2', 'evt_3', 'evt_4'], 'второй observer получает свой поток без смешения')
  await adapter.detachAttachment({ attachmentId: a.attachment_id }, {})
  await adapter.detachAttachment({ attachmentId: b.attachment_id }, {})
  assert.equal(server.listening, true, 'detach не останавливает внешний сервер')
  await new Promise(resolve => server.close(resolve))
})
