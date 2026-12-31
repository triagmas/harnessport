#!/usr/bin/env node
// R9 test-only Engine Adapter fixture. JSON-RPC over stdio; synthetic data only.
// No native agent, profile, history or external network is touched. Scenarios:
//   active         sessions with history and a verified send
//   readonly       history available, session.send capability unsupported
//   accepted_false send returns accepted:false (Core records unknown on 502)
import { createInterface } from 'node:readline'

const scenario = process.argv[2] || 'active'
const ENGINE = process.argv[3] || 'fixture'
const INSTALLATION = process.argv[4] || `${ENGINE}-install`
const ENVIRONMENT = 'env-r7'

const installation = { environment_id: ENVIRONMENT, engine_id: ENGINE, installation_id: INSTALLATION }
// Deliberately reuse ses_review across installations: the UI must treat the
// same native_session_id in a different installation as a different session.
const SESSIONS = {
  active: ['ses_audit', 'ses_review', 'ses_hardening'],
  readonly: ['ses_pi', 'ses_web', 'ses_review'],
  accepted_false: ['ses_unknown'],
}
const PROJECTS = {
  active: { ses_audit: 'proj-r9', ses_review: 'proj-r9', ses_hardening: 'proj-hardening' },
  readonly: { ses_pi: 'proj-pi', ses_web: 'proj-pi', ses_review: 'proj-pi' },
  accepted_false: { ses_unknown: 'proj-test' },
}
const sessionIds = SESSIONS[scenario] || SESSIONS.active
const projectOf = native => PROJECTS[scenario]?.[native] ?? null
const sessionRef = native => ({ installation, native_session_id: native, project_id: projectOf(native) })

const HISTORY = {
  ses_audit: [
    {
      id: 'm-audit-1',
      role: 'user',
      blocks: [{ type: 'text', text: 'Проверь нормализацию истории по контракту Core. Важно отличать подтверждение от результата.' }],
    },
    {
      id: 'm-audit-2',
      role: 'assistant',
      blocks: [{
        type: 'text',
        text: [
          'Проверил нормализацию истории по контракту Core.',
          '',
          '```json',
          '{',
          '  "schema": "harnessport.history.v1",',
          '  "session_ref": { "native_session_id": "ses_audit" },',
          '  "messages": [ ... ],',
          '  "native": "NOT_VERIFIED"',
          '}',
          '```',
          '',
          'История привязана к полному идентификатору сессии, а не только к названию проекта или движку. Чужой `SessionRef` отклоняется.',
          '',
          '## Результат проверки',
          '',
          'В тестовом окружении подтверждены следующие свойства:',
          '',
          '- Корректный ответ истории проходит валидацию.',
          '- Несовпадение установки не раскрывает чужие сообщения.',
          '- Неизвестный исход не приводит к автоматической отправке повторно.',
          '',
          'Код продукта не менялся. Проверки выполнены на fixture.',
          '',
          'Итог: проверена схема истории. Нативные операции агента не подтверждены.',
        ].join('\n'),
      }],
    },
  ],
  ses_review: [
    { id: 'm-review-1', role: 'user', blocks: [{ type: 'text', text: 'Проверь, кому разрешена отправка задачи.' }] },
    {
      id: 'm-review-2',
      role: 'assistant',
      blocks: [{
        type: 'text',
        text: 'В fixture grant `session.send` выдан только сессии `ses_audit`. Эта сессия должна получить отказ Core без запуска адаптера. Небезопасный текст <img src=x onerror=alert(1)> и <script>alert(2)</script> остаётся обычным текстом.',
      }],
    },
  ],
  ses_hardening: [
    { id: 'm-hard-1', role: 'user', blocks: [{ type: 'text', text: 'Кратко перечисли ограничения R8b.' }] },
    {
      id: 'm-hard-2',
      role: 'assistant',
      blocks: [{
        type: 'text',
        text: 'R8b проверялся только на fixture. Реальные SSH-хосты, контейнеры и нативные движки в R9 не запускаются; неизвестные возможности показываются как `NOT_VERIFIED`.',
      }],
    },
  ],
  ses_pi: [
    { id: 'm-pi-1', role: 'user', blocks: [{ type: 'text', text: 'Что доступно в этой сессии Pi?' }] },
    {
      id: 'm-pi-2',
      role: 'assistant',
      blocks: [{
        type: 'text',
        text: 'История доступна, но адаптер не подтверждает `session.send`. Интерфейс остаётся полезным только для чтения и не создаёт ложную кнопку отправки.',
      }],
    },
  ],
  'readonly:ses_review': [
    { id: 'm-pi-review-1', role: 'user', blocks: [{ type: 'text', text: 'К какой установке относится эта сессия?' }] },
    {
      id: 'm-pi-review-2',
      role: 'assistant',
      blocks: [{
        type: 'text',
        text: 'Это другая установка `pi-fixture` с тем же `native_session_id`. Переключение не должно отправлять задачу в `dsh-fixture`; здесь отправка недоступна.',
      }],
    },
  ],
  ses_unknown: [
    { id: 'm-unknown-1', role: 'user', blocks: [{ type: 'text', text: 'Отправь задачу с неподтверждённым исходом.' }] },
    {
      id: 'm-unknown-2',
      role: 'assistant',
      blocks: [{
        type: 'text',
        text: 'В этом сценарии адаптер вернёт `accepted:false`. Core сохранит задачу как `unknown`, а интерфейс заблокирует повтор того же запроса.',
      }],
    },
  ],
}

let attachments = new Map()
let attachmentCount = 0
let sendCount = 0

const respond = (id, payload) => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id, ...payload }) + '\n')
const error = (id, code, message) => respond(id, { error: { code, message } })

const rl = createInterface({ input: process.stdin })
rl.on('line', line => {
  if (!line.trim()) return
  const request = JSON.parse(line)
  const { id, method, params } = request
  if (method === 'initialize') return respond(id, { result: { sdkApi: '1', pluginId: 'harnessport-r9-fixture' } })
  if (method === 'detect') {
    const sendSupported = scenario !== 'readonly'
    return respond(id, {
      result: [
        { name: 'session.read', supported: true, reason: null, limits: null },
        { name: 'history.read', supported: true, reason: null, limits: null },
        {
          name: 'session.send',
          supported: sendSupported,
          reason: sendSupported ? null : 'fixture sends are disabled for this installation',
          limits: null,
        },
        { name: 'session.attach', supported: true, reason: null, limits: { modes: ['observe'] } },
        { name: 'session.watch', supported: false, reason: 'fixture uses attach', limits: null },
      ],
    })
  }
  if (method === 'listSessions') {
    return respond(id, { result: { sessions: sessionIds.map(native => ({ ...sessionRef(native) })) } })
  }
  if (method === 'getHistory') {
    const ref = params?.sessionRef
    if (ref?.native_session_id === 'ses_web') return error(id, 'UNSUPPORTED', 'fixture history disabled')
    const messages = HISTORY[`${scenario}:${ref?.native_session_id}`] ?? HISTORY[ref?.native_session_id]
    if (!messages) return error(id, 'NOT_FOUND', 'unknown fixture session')
    return respond(id, {
      result: {
        schema: 'harnessport.history.v1',
        session_ref: ref,
        source: 'r9-fixture',
        messages,
      },
    })
  }
  if (method === 'sendMessage') {
    if (scenario === 'readonly') return error(id, 'UNSUPPORTED', 'fixture send disabled')
    sendCount += 1
    const result = { accepted: scenario !== 'accepted_false', requestId: params?.requestId ?? null, session_ref: params?.sessionRef }
    if (scenario !== 'accepted_false') result.status = 'completed'
    return respond(id, { result })
  }
  if (method === 'attachSession') {
    if (params?.mode === 'control') return error(id, 'UNSUPPORTED', 'controller unsupported')
    attachmentCount += 1
    const attachmentId = `att-${attachmentCount}`
    attachments.set(attachmentId, { closed: false, ref: params?.sessionRef })
    return respond(id, {
      result: { attachment_id: attachmentId, mode: 'observe', session_ref: params?.sessionRef },
    })
  }
  if (method === 'nextAttachEvents') {
    const att = attachments.get(params?.attachmentId)
    if (!att) return error(id, 'NOT_FOUND', 'attachment not found')
    if (!att.closed) {
      att.closed = true
      return respond(id, {
        result: {
          events: [{
            session_ref: att.ref,
            kind: 'session',
          }],
          closed: false,
        },
      })
    }
    return respond(id, { result: { events: [], closed: true } })
  }
  if (method === 'detachAttachment') {
    if (!attachments.has(params?.attachmentId)) return error(id, 'NOT_FOUND', 'attachment not found')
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
