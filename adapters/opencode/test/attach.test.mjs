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
const scope = () => ({ environment_id: ENV, session_ref: ref() })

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
  await assert.rejects(() => adapter.attachSession({ sessionRef: ref(), mode: 'control' }, scope()), e => e.code === 'UNSUPPORTED')
  const a = await adapter.attachSession({ sessionRef: ref(), mode: 'observe' }, scope())
  assert.equal(a.mode, 'observe')
  assert.equal(a.transport, 'sse')
  const b = await adapter.attachSession({ sessionRef: ref(), mode: 'observe' }, scope())
  const collect = async (attachment) => {
    const ids = []
    const events = []
    let gap = false
    for (let i = 0; i < 100; i += 1) {
      const batch = await adapter.nextAttachEvents({ attachmentId: attachment.attachment_id, maxEvents: 10 }, scope())
      gap ||= batch.gap
      for (const ev of batch.events) { ids.push(ev.id); events.push(ev) }
      if (ids.includes('evt_4') || batch.closed) break
      await sleep(20)
    }
    return { ids, events, gap }
  }
  const ra = await collect(a)
  const rb = await collect(b)
  assert.deepEqual(ra.ids, ['evt_1', 'evt_2', 'evt_3', 'evt_4'])
  assert.equal(new Set(ra.ids).size, ra.ids.length, 'replay не должен дублировать доставку')
  assert.ok(!ra.ids.includes('evt_foreign'))
  assert.equal(ra.events.find(e => e.id === 'evt_3').kind, 'approval.asked')
  assert.equal(ra.events.find(e => e.id === 'evt_2').kind, 'tool.called')
  assert.equal(new Set(rb.ids).size, rb.ids.length)
  assert.deepEqual(rb.ids, ['evt_1', 'evt_2', 'evt_3', 'evt_4'], 'второй observer получает свой поток без смешения')
  await adapter.detachAttachment({ attachmentId: a.attachment_id }, scope())
  await adapter.detachAttachment({ attachmentId: b.attachment_id }, scope())
  assert.equal(server.listening, true, 'detach не останавливает внешний сервер')
  await new Promise(resolve => server.close(resolve))
})

test('OpenCode attach cursor, closed drain, oversized frame gap, attach limit', async () => {
  const server = createServer((req, res) => {
    if (req.url.startsWith('/api/event')) {
      res.writeHead(200, { 'content-type': 'text/event-stream' })
      sse(res, event('evt_a', 'session.text.delta', { assistantMessageID: 'm', ordinal: 0, delta: 'a' }, 1), 'evt_a')
      sse(res, event('evt_b', 'session.text.delta', { assistantMessageID: 'm', ordinal: 1, delta: 'b' }, 2), 'evt_b')
      res.end()
      return
    }
    res.statusCode = 404; res.end('{}')
  })
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
  const adapter = createAdapter({ environmentId: ENV, installationId: INSTALL, endpoint: `http://127.0.0.1:${server.address().port}`, cliPaths: [], attachLimit: 1, attachMaxAttempts: 0 })
  const a = await adapter.attachSession({ sessionRef: ref(), mode: 'observe' }, scope())
  await assert.rejects(() => adapter.attachSession({ sessionRef: ref(), mode: 'observe' }, scope()), e => e.code === 'UNSUPPORTED')
  let first = null
  for (let i = 0; i < 50 && !first?.events.length; i += 1) {
    first = await adapter.nextAttachEvents({ attachmentId: a.attachment_id, maxEvents: 1 }, scope())
    await sleep(10)
  }
  assert.deepEqual(first.events.map(e => e.id), ['evt_a'])
  assert.equal(first.cursor, 'evt_a', 'delivery cursor указывает на выданное событие')
  assert.equal(first.transport_cursor, 'evt_b', 'transport cursor independent')
  const second = await adapter.nextAttachEvents({ attachmentId: a.attachment_id, maxEvents: 1 }, scope())
  assert.deepEqual(second.events.map(e => e.id), ['evt_b'])
  assert.equal(second.cursor, 'evt_b')
  await adapter.detachAttachment({ attachmentId: a.attachment_id }, scope()).catch(() => {})
  await new Promise(resolve => server.close(resolve))
})

test('OpenCode attach idle timer сбрасывается на активных событиях и истекает только при бездействии', async () => {
  let requests = 0
  const server = createServer((req, res) => {
    if (!req.url.startsWith('/api/event')) { res.statusCode = 404; res.end('{}'); return }
    requests += 1
    res.writeHead(200, { 'content-type': 'text/event-stream' })
    if (requests > 1) return
    for (let i = 1; i <= 6; i += 1) {
      const id = `evt_active_${i}`
      setTimeout(() => {
        if (res.writableEnded || res.destroyed) return
        sse(res, event(id, 'session.text.delta', { assistantMessageID: 'm', ordinal: i, delta: `d${i}` }, i), id)
      }, i * 40)
    }
  })
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
  const adapter = createAdapter({
    environmentId: ENV, installationId: INSTALL,
    endpoint: `http://127.0.0.1:${server.address().port}`, cliPaths: [],
    attachIdleTimeoutMs: 100, attachMaxLifetimeMs: 4000,
  })
  const a = await adapter.attachSession({ sessionRef: ref(), mode: 'observe' }, scope())
  const seen = []
  let gap = false
  const deadline = Date.now() + 1500
  while (seen.length < 6 && Date.now() < deadline) {
    const batch = await adapter.nextAttachEvents({ attachmentId: a.attachment_id, maxEvents: 10 }, scope())
    gap ||= batch.gap
    for (const ev of batch.events) seen.push(ev.id)
    if (batch.closed) break
    await sleep(15)
  }
  assert.deepEqual(seen, ['evt_active_1', 'evt_active_2', 'evt_active_3', 'evt_active_4', 'evt_active_5', 'evt_active_6'])
  assert.equal(requests, 1, 'активный SSE не должен переподключаться по idle timer')
  assert.equal(gap, false, 'до истечения idle после последнего события gap не выставляется')
  await adapter.detachAttachment({ attachmentId: a.attachment_id }, scope()).catch(() => {})
  await new Promise(resolve => server.close(resolve))
})

test('OpenCode attach immediate EOF retry bound, non-SSE and 401 terminal status', async () => {
  let mode = 'empty'
  const server = createServer((req, res) => {
    if (mode === '401') { res.writeHead(401); res.end('{}'); return }
    if (mode === 'json') { res.writeHead(200, { 'content-type': 'application/json' }); res.end('{}'); return }
    res.writeHead(200, { 'content-type': 'text/event-stream' }); res.end()
  })
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
  const endpoint = `http://127.0.0.1:${server.address().port}`
  const adapter = createAdapter({ environmentId: ENV, installationId: INSTALL, endpoint, cliPaths: [], attachMaxAttempts: 1 })
  const terminal = async (expected) => {
    const a = await adapter.attachSession({ sessionRef: ref(), mode: 'observe' }, scope())
    for (let i = 0; i < 100; i += 1) {
      const batch = await adapter.nextAttachEvents({ attachmentId: a.attachment_id, maxEvents: 10 }, scope())
      if (batch.closed) return batch
      await sleep(20)
    }
    return null
  }
  const empty = await terminal('ATTACHMENT_LOST')
  assert.ok(empty, 'immediate EOF должен завершиться, а не реконнектиться вечно')
  assert.equal(empty.error, 'ATTACHMENT_LOST')
  mode = 'json'
  const json = await terminal('ATTACHMENT_LOST')
  assert.ok(json)
  mode = '401'
  const unauthorized = await terminal('PERMISSION_REQUIRED')
  assert.ok(unauthorized)
  assert.equal(unauthorized.error, 'PERMISSION_REQUIRED')
  await new Promise(resolve => server.close(resolve))
})

test('OpenCode attach active lease expiry, foreign scope, CRLF and oversized frame', async () => {
  let closedByServer = false
  const server = createServer((req, res) => {
    if (!req.url.startsWith('/api/event')) { res.statusCode = 404; res.end('{}'); return }
    req.on('close', () => { closedByServer = true })
    res.writeHead(200, { 'content-type': 'text/event-stream' })
    // CRLF framing + split chunks
    const frame = `id: evt_crlf\r\nevent: session.text.delta\r\ndata: ${JSON.stringify(event('evt_crlf', 'session.text.delta', { assistantMessageID: 'm', ordinal: 0, delta: 'x' }, 1))}\r\n\r\n`
    res.write(frame.slice(0, 20)); setTimeout(() => res.write(frame.slice(20)), 10)
    // oversized unterminated frame, затем валидный
    setTimeout(() => res.write('id: evt_oversize\ndata: ' + 'z'.repeat(200 * 1024)), 20)
    setTimeout(() => res.write(`\n\nid: evt_after\nevent: session.text.delta\ndata: ${JSON.stringify(event('evt_after', 'session.text.delta', { assistantMessageID: 'm', ordinal: 1, delta: 'y' }, 2))}\n\n`), 40)
  })
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
  const adapter = createAdapter({ environmentId: ENV, installationId: INSTALL, endpoint: `http://127.0.0.1:${server.address().port}`, cliPaths: [], attachFrameBytes: 1024, attachMaxLifetimeMs: 80 })
  const a = await adapter.attachSession({ sessionRef: ref(), mode: 'observe' }, scope())
  const seen = []
  let gap = false
  for (let i = 0; i < 30; i += 1) {
    const batch = await adapter.nextAttachEvents({ attachmentId: a.attachment_id, maxEvents: 10 }, scope())
    gap ||= batch.gap
    for (const ev of batch.events) seen.push(ev.id)
    if (batch.closed) break
    await sleep(15)
  }
  assert.ok(seen.includes('evt_crlf'), 'CRLF/фрагментированный frame должен быть разобран')
  assert.ok(!seen.includes('evt_oversize'))
  assert.equal(gap, true, 'oversized frame должен дать gap')
  for (let i = 0; i < 50 && !closedByServer; i += 1) await sleep(20)
  assert.ok(closedByServer, 'по lease expiry клиент обязан закрыть SSE')
  const after = await adapter.nextAttachEvents({ attachmentId: a.attachment_id, maxEvents: 10 }, scope()).catch(e => e)
  assert.ok(after instanceof Error || after.closed, 'attachment после expiry не должен продолжать выдачу')
  await new Promise(resolve => server.close(resolve))
})

test('OpenCode attach foreign scope rejected without consuming events', async () => {
  const server = createServer((req, res) => {
    if (!req.url.startsWith('/api/event')) { res.statusCode = 404; res.end('{}'); return }
    res.writeHead(200, { 'content-type': 'text/event-stream' })
    sse(res, event('evt_scope', 'session.text.delta', { assistantMessageID: 'm', ordinal: 0, delta: 's' }, 1), 'evt_scope')
  })
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
  const adapter = createAdapter({ environmentId: ENV, installationId: INSTALL, endpoint: `http://127.0.0.1:${server.address().port}`, cliPaths: [] })
  const a = await adapter.attachSession({ sessionRef: ref(), mode: 'observe' }, scope())
  await assert.rejects(() => adapter.attachSession({ sessionRef: ref(), mode: 'observe' }, { environment_id: 'env-other', session_ref: ref() }), e => e.code === 'PERMISSION_REQUIRED')
  const foreign = { environment_id: ENV, session_ref: { ...ref(), native_session_id: 'ses_other' } }
  await assert.rejects(() => adapter.nextAttachEvents({ attachmentId: a.attachment_id, maxEvents: 10 }, foreign), e => e.code === 'PERMISSION_REQUIRED')
  await assert.rejects(() => adapter.nextAttachEvents({ attachmentId: a.attachment_id, maxEvents: 10 }, { ...scope(), environment_id: 'env-other' }), e => e.code === 'PERMISSION_REQUIRED')
  let batch
  for (let i = 0; i < 20; i += 1) {
    batch = await adapter.nextAttachEvents({ attachmentId: a.attachment_id, maxEvents: 10 }, scope())
    if (batch.events.length) break
    await sleep(10)
  }
  assert.deepEqual(batch.events.map(e => e.id), ['evt_scope'])
  await adapter.detachAttachment({ attachmentId: a.attachment_id }, scope())
  await new Promise(resolve => server.close(resolve))
})

test('OpenCode SSE frame-level cap: coalesced frames, oversized+valid, split delimiter', async () => {
  let phase = 0
  const server = createServer((req, res) => {
    if (!req.url.startsWith('/api/event')) { res.statusCode = 404; res.end('{}'); return }
    res.writeHead(200, { 'content-type': 'text/event-stream' })
    const frameFor = (n) => `id: evt_c${n}\nevent: session.text.delta\ndata: ${JSON.stringify(event(`evt_c${n}`, 'session.text.delta', { assistantMessageID: 'm', ordinal: n, delta: 'x' }, n))}\n\n`
    if (phase === 0) {
      // много корректных кадров одним чанком, суммарно больше frame cap
      res.write(Array.from({ length: 8 }, (_, i) => frameFor(i)).join(''))
    } else if (phase === 1) {
      // oversized + delimiter + валидный кадр в одном чанке
      res.write(`id: evt_big\ndata: ${'z'.repeat(900)}\n\n` + frameFor(99))
    } else {
      // oversized без delimiter, затем split delimiter + валидный кадр
      res.write(`id: evt_big2\ndata: ${'z'.repeat(900)}`)
      setTimeout(() => res.write('\n\n' + frameFor(100)), 10)
    }
  })
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
  const adapter = createAdapter({ environmentId: ENV, installationId: INSTALL, endpoint: `http://127.0.0.1:${server.address().port}`, cliPaths: [], attachFrameBytes: 512, attachMaxLifetimeMs: 300 })
  const run = async (expected) => {
    const a = await adapter.attachSession({ sessionRef: ref(), mode: 'observe' }, scope())
    const ids = []
    let gap = false
    for (let i = 0; i < 60; i += 1) {
      const batch = await adapter.nextAttachEvents({ attachmentId: a.attachment_id, maxEvents: 100 }, scope())
      gap ||= batch.gap
      for (const ev of batch.events) ids.push(ev.id)
      if (ids.includes(expected)) break
      await sleep(10)
    }
    await adapter.detachAttachment({ attachmentId: a.attachment_id }, scope()).catch(() => {})
    return { ids, gap }
  }
  const coalesced = await run('evt_c7')
  assert.deepEqual(coalesced.ids.sort(), Array.from({ length: 8 }, (_, i) => `evt_c${i}`).sort())
  assert.equal(coalesced.gap, false, 'коалесцированные валидные кадры не должны давать gap')
  phase = 1
  const afterBig = await run('evt_c99')
  assert.ok(afterBig.ids.includes('evt_c99'))
  assert.ok(!afterBig.ids.includes('evt_big'))
  assert.equal(afterBig.gap, true)
  phase = 2
  const split = await run('evt_c100')
  assert.ok(split.ids.includes('evt_c100'))
  assert.ok(!split.ids.includes('evt_big2'))
  await new Promise(resolve => server.close(resolve))
})

test('OpenCode queue byte budget: cumulative consumption no false gap, overflow gap', async () => {
  const server = createServer((req, res) => {
    if (!req.url.startsWith('/api/event')) { res.statusCode = 404; res.end('{}'); return }
    res.writeHead(200, { 'content-type': 'text/event-stream' })
    // 20 небольших событий c паузами: суммарно больше queueBytes, но очередь успевает выдаваться
    let i = 0
    const timer = setInterval(() => {
      if (i >= 20) { clearInterval(timer); return }
      sse(res, event(`evt_q${i}`, 'session.text.delta', { assistantMessageID: 'm', ordinal: i, delta: 'q'.repeat(40) }, i), `evt_q${i}`)
      i += 1
    }, 20)
    timer.unref?.()
  })
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
  const adapter = createAdapter({ environmentId: ENV, installationId: INSTALL, endpoint: `http://127.0.0.1:${server.address().port}`, cliPaths: [], attachQueueBytes: 5000, attachMaxLifetimeMs: 2000 })
  const a = await adapter.attachSession({ sessionRef: ref(), mode: 'observe' }, scope())
  const ids = []
  let gap = false
  for (let i = 0; i < 100 && ids.length < 20; i += 1) {
    const batch = await adapter.nextAttachEvents({ attachmentId: a.attachment_id, maxEvents: 1 }, scope())
    gap ||= batch.gap
    for (const ev of batch.events) ids.push(ev.id)
    await sleep(5)
  }
  assert.equal(ids.length, 20)
  assert.equal(new Set(ids).size, 20)
  assert.equal(gap, false, 'постепенная выдача не должна давать ложный gap')
  await adapter.detachAttachment({ attachmentId: a.attachment_id }, scope())
  await new Promise(resolve => server.close(resolve))
})

test('OpenCode queue byte overflow drops oldest with gap, zero lease rejected', async () => {
  const server = createServer((req, res) => {
    if (!req.url.startsWith('/api/event')) { res.statusCode = 404; res.end('{}'); return }
    res.writeHead(200, { 'content-type': 'text/event-stream' })
    for (let i = 0; i < 30; i += 1) {
      sse(res, event(`evt_o${i}`, 'session.text.delta', { assistantMessageID: 'm', ordinal: i, delta: 'o'.repeat(80) }, i), `evt_o${i}`)
    }
  })
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
  const adapter = createAdapter({ environmentId: ENV, installationId: INSTALL, endpoint: `http://127.0.0.1:${server.address().port}`, cliPaths: [], attachQueueBytes: 1500, attachMaxLifetimeMs: 500 })
  await assert.rejects(() => adapter.attachSession({ sessionRef: ref(), mode: 'observe', leaseMs: 0 }, scope()), e => e.code === 'UNSUPPORTED')
  const a = await adapter.attachSession({ sessionRef: ref(), mode: 'observe' }, scope())
  await sleep(80)
  const batch = await adapter.nextAttachEvents({ attachmentId: a.attachment_id, maxEvents: 100 }, scope())
  assert.equal(batch.gap, true)
  assert.ok(batch.events.length < 30)
  assert.equal(batch.events.at(-1).id, 'evt_o29', 'самые новые события сохраняются')
  await adapter.detachAttachment({ attachmentId: a.attachment_id }, scope()).catch(() => {})
  await new Promise(resolve => server.close(resolve))
})
