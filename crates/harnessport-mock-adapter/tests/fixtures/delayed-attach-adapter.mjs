#!/usr/bin/env node
// Тестовая фикстура: attach с ответом nextAttachEvents после истечения grant.
// Никаких нативных процессов/промптов: только минимальный JSON-RPC SDK.
import { createInterface } from 'node:readline'

const delayMs = Number(process.env.HARNESSPORT_TEST_NEXT_DELAY_MS ?? '500')
const attachment = 'att_delayed'

function respond(id, payload) {
  process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id, ...payload }) + '\n')
}

const rl = createInterface({ input: process.stdin })
rl.on('line', (line) => {
  if (!line.trim()) return
  const request = JSON.parse(line)
  const params = request.params ?? {}
  if (request.method === 'initialize') {
    respond(request.id, { result: { sdkApi: '1', pluginId: 'harnessport-delayed-attach' } })
  } else if (request.method === 'attachSession') {
    respond(request.id, {
      result: {
        attachment_id: attachment,
        mode: 'observe',
        session_ref: params.sessionRef,
        status: 'connecting',
      },
    })
  } else if (request.method === 'nextAttachEvents') {
    setTimeout(() => {
      const ref = request.scope?.session_ref ?? params.sessionRef
      respond(request.id, {
        result: {
          events: [{
            id: 'evt_delayed',
            type: 'session.text.delta',
            created: 1,
            session_id: ref.native_session_id,
            session_ref: ref,
            source: 'fixture-sse',
            kind: 'text.delta',
            data: { delta: 'late', ordinal: 0 },
          }],
          cursor: 'evt_delayed',
          transport_cursor: 'evt_delayed',
          gap: false,
          closed: false,
          status: 'connected',
          error: null,
        },
      })
    }, delayMs)
  } else if (request.method === 'detachAttachment') {
    respond(request.id, { result: { ok: true } })
  } else if (request.method === 'shutdown') {
    respond(request.id, { result: { stopped: true } })
    rl.close()
  } else {
    respond(request.id, { error: { code: 'UNSUPPORTED', message: `unknown method ${request.method}` } })
  }
})
