// R9 Task, approval/question and activity logic. Every mutation is explicit,
// single-shot and correlated to the exact selected SessionRef. Unknown outcomes
// block the same logical request instead of resending it.

import {
  canSendTask,
  clearSessionData,
  normalizeSessionRef,
  sameSession,
  sessionKey,
} from './state.mjs'

export const VERIFIED_TERMINAL = new Set(['completed', 'failed', 'canceled'])
export const VERIFIED_OUTCOMES = new Set(['completed', 'failed', 'canceled', 'unknown', 'disconnected'])

export function newRequestId(idFactory = defaultIdFactory) {
  let value
  try { value = idFactory() } catch { value = '' }
  if (typeof value !== 'string' || !value || value.length > 128 || /[^A-Za-z0-9._:-]/.test(value)) {
    return `req-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 12)}`
  }
  return value
}

function defaultIdFactory() {
  if (globalThis.crypto && typeof globalThis.crypto.randomUUID === 'function') return globalThis.crypto.randomUUID()
  return `req-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 12)}`
}

export function logicalRequestKey(ref, text) {
  const key = sessionKey(ref)
  return key ? `${key}\n${text}` : ''
}

export function ensureRequestId(state, ref, text, idFactory = defaultIdFactory) {
  const logical = logicalRequestKey(ref, text)
  if (!logical) return ''
  if (state.requestKey === logical && state.requestId) return state.requestId
  state.requestKey = logical
  state.requestId = newRequestId(idFactory)
  return state.requestId
}

export function upsertTask(tasks, record) {
  const id = record?.task?.task_id
  if (typeof id !== 'string' || !id) return tasks
  const filtered = (tasks || []).filter(item => item?.task?.task_id !== id)
  return [record, ...filtered].slice(0, 100)
}

export function validTaskRecord(record, ref, requestId) {
  if (!record || typeof record !== 'object' || Array.isArray(record)) return false
  const task = record.task
  if (!task || typeof task !== 'object' || typeof task.task_id !== 'string' || !task.task_id) return false
  if (typeof task.request_id !== 'string' || task.request_id !== requestId) return false
  if (!sameSession(task.session_ref, ref)) return false
  return typeof record.state === 'string' && record.state.length > 0
}

export function taskOutcome(record) {
  const status = typeof record?.state === 'string' ? record.state : 'unknown'
  if (VERIFIED_TERMINAL.has(status)) return { kind: 'terminal', status }
  if (status === 'unknown') return { kind: 'unknown', status }
  if (status === 'disconnected') return { kind: 'disconnected', status }
  if (status === 'working' || status === 'accepted') return { kind: 'pending', status }
  return { kind: 'unknown', status: 'unknown' }
}

function taskError(record, fallback) {
  const message = typeof record?.error_message === 'string' && record.error_message
    ? record.error_message
    : fallback
  return {
    code: typeof record?.error_code === 'string' ? record.error_code : 'TASK_UNKNOWN',
    message,
  }
}

function blockRequest(state, ref, text, requestId, reason) {
  const key = sessionKey(ref)
  if (!key) return
  state.blockedRequests[key] = { requestId, text, reason }
}

export async function submitCurrentTask(api, state, { entry, signal, idFactory = defaultIdFactory } = {}) {
  const check = canSendTask(state, entry)
  if (!check.allowed) {
    return { ok: false, kind: 'blocked', error: { code: 'NOT_ALLOWED', message: check.reason } }
  }
  const ref = state.selectedRef
  const key = state.selectedKey
  const epoch = state.selectionEpoch
  const text = state.draft.trim()
  const requestId = ensureRequestId(state, ref, text, idFactory)
  if (!requestId || !ref) {
    return { ok: false, kind: 'blocked', error: { code: 'INVALID_REQUEST', message: 'Не удалось сформировать запрос' } }
  }
  state.submitting = true
  state.lastSubmit = { status: 'sending', requestId, text, task: null, error: null }
  state.toast = ''

  const result = await api.createTask({ sessionRef: ref, text, requestId }, { signal })
  if (state.selectionEpoch !== epoch || state.selectedKey !== key) {
    // Stale response after switching/logout must not mutate the new view.
    return { ok: false, kind: 'stale', error: { code: 'STALE', message: 'Ответ устарел после смены сессии' } }
  }
  state.submitting = false

  if (!result?.ok) {
    const code = result?.error?.code ?? `HTTP_${result?.status ?? 0}`
    const message = result?.error?.message ?? 'Запрос не выполнен'
    const status = result?.status ?? 0
    if (result?.kind === 'aborted') {
      state.lastSubmit = { status: 'aborted', requestId, text, task: null, error: { code: 'ABORTED', message: 'Запрос отменён' } }
      return { ok: false, kind: 'aborted', requestId, error: { code: 'ABORTED', message: 'Запрос отменён' } }
    }
    if (status === 401) {
      clearSessionData(state)
      state.lastSubmit = { status: 'auth', requestId, text, task: null, error: { code, message } }
      return { ok: false, kind: 'auth', requestId, error: { code, message } }
    }
    if (status === 403) {
      state.knownDenied[key] = message || 'Core отклонил session.send для этой сессии'
      state.lastSubmit = { status: 'denied', requestId, text, task: null, error: { code, message } }
      return { ok: false, kind: 'denied', requestId, error: { code, message } }
    }
    if (status === 501 || code === 'UNSUPPORTED') {
      state.knownUnsupported[key] = message || 'Отправка задач не поддерживается'
      state.lastSubmit = { status: 'unsupported', requestId, text, task: null, error: { code, message } }
      return { ok: false, kind: 'unsupported', requestId, error: { code, message } }
    }
    // A 502/409 response can carry the durable TaskRecord. Only an exact
    // matching record is accepted; accepted:false/corrupt correlation is
    // already `unknown` and must block the same logical request.
    if (result?.data && validTaskRecord(result.data, ref, requestId)) {
      const record = result.data
      state.tasks = upsertTask(state.tasks, record)
      state.selectedTask = record
      const outcome = taskOutcome(record)
      if (outcome.kind === 'terminal') {
        state.lastSubmit = { status: outcome.status, requestId, text, task: record, error: taskError(record, message) }
        state.draft = ''
        state.requestId = ''
        state.requestKey = ''
        delete state.blockedRequests[key]
        return { ok: false, kind: 'terminal', status: outcome.status, requestId, task: record, error: taskError(record, message), outcome }
      }
      if (outcome.kind === 'pending') {
        state.lastSubmit = { status: outcome.status, requestId, text, task: record, error: taskError(record, message) }
        state.draft = ''
        state.requestId = ''
        state.requestKey = ''
        return { ok: false, kind: 'pending', status: outcome.status, requestId, task: record, error: taskError(record, message), outcome }
      }
      const reason = taskError(record, message).message
      blockRequest(state, ref, text, requestId, reason)
      state.lastSubmit = { status: outcome.kind, requestId, text, task: record, error: taskError(record, reason) }
      return { ok: false, kind: outcome.kind, status: outcome.status, requestId, task: record, error: taskError(record, reason) }
    }
    if (status === 0 || result?.kind === 'network' || result?.kind === 'timeout' || result?.kind === 'redirect') {
      const reason = `Исход не подтверждён: ${message}`
      blockRequest(state, ref, text, requestId, reason)
      state.lastSubmit = { status: 'unknown', requestId, text, task: null, error: { code: code || 'UNKNOWN', message: reason } }
      return { ok: false, kind: 'unknown', requestId, error: { code: code || 'UNKNOWN', message: reason } }
    }
    if (status === 409) {
      blockRequest(state, ref, text, requestId, message)
      state.lastSubmit = { status: 'conflict', requestId, text, task: null, error: { code, message } }
      return { ok: false, kind: 'conflict', requestId, error: { code, message } }
    }
    // Validation/engine errors: no automatic retry, but a corrected explicit
    // request may be sent by the user.
    state.lastSubmit = { status: 'error', requestId, text, task: null, error: { code, message } }
    return { ok: false, kind: 'error', status, requestId, error: { code, message } }
  }

  const record = result.data
  if (!validTaskRecord(record, ref, requestId)) {
    const reason = 'Core вернул Task с чужой или неполной identity; результат не показан'
    blockRequest(state, ref, text, requestId, reason)
    state.lastSubmit = { status: 'unknown', requestId, text, task: null, error: { code: 'NOT_VERIFIED', message: reason } }
    return { ok: false, kind: 'unknown', requestId, error: { code: 'NOT_VERIFIED', message: reason } }
  }
  state.tasks = upsertTask(state.tasks, record)
  state.selectedTask = record
  const outcome = taskOutcome(record)
  if (outcome.kind === 'terminal') {
    state.lastSubmit = { status: outcome.status, requestId, text, task: record, error: null }
    state.draft = ''
    state.requestId = ''
    state.requestKey = ''
    delete state.blockedRequests[key]
    return { ok: true, kind: 'terminal', status: outcome.status, requestId, task: record, outcome }
  }
  if (outcome.kind === 'pending') {
    // Accepted/working is not a completion and is not proof of delivery; do
    // not block a later explicit new request forever, but never auto-resend.
    state.lastSubmit = { status: outcome.status, requestId, text, task: record, error: null }
    state.draft = ''
    state.requestId = ''
    state.requestKey = ''
    return { ok: true, kind: 'pending', status: outcome.status, requestId, task: record, outcome }
  }
  const reason = taskError(record, 'Исход не подтверждён; повтор запроса не выполняется').message
  blockRequest(state, ref, text, requestId, reason)
  state.lastSubmit = { status: outcome.status, requestId, text, task: record, error: taskError(record, reason) }
  return { ok: false, kind: outcome.kind, status: outcome.status, requestId, task: record, error: taskError(record, reason) }
}

export function taskVisibleForRef(record, ref) {
  const taskRef = record?.task?.session_ref
  if (!taskRef || !ref) return false
  return sameSession(taskRef, ref)
}

export async function refreshTasks(api, state, { signal, allowedKeys } = {}) {
  const epoch = state.selectionEpoch
  const key = state.selectedKey
  const result = await api.listTasks(20, { signal })
  if (state.selectionEpoch !== epoch || state.selectedKey !== key) return { ok: false, kind: 'stale' }
  if (!result?.ok) {
    state.tasksError = result?.error ?? { code: 'UNKNOWN', message: 'Список задач недоступен' }
    return { ok: false, error: state.tasksError }
  }
  const items = (Array.isArray(result.data?.items) ? result.data.items : [])
    .filter(record => validTaskRecord(record, record?.task?.session_ref, record?.task?.request_id))
    .filter(record => !allowedKeys || allowedKeys.has(sessionKey(record.task.session_ref)))
  state.tasks = items.slice(0, 100)
  state.tasksError = null
  const selected = state.selectedRef ? items.find(record => taskVisibleForRef(record, state.selectedRef)) : null
  state.selectedTask = selected ?? null
  return { ok: true, items: state.tasks }
}

export async function refreshSelectedTask(api, state, taskId, { signal } = {}) {
  if (!state.selectedRef || typeof taskId !== 'string' || !taskId) return { ok: false, kind: 'blocked' }
  const epoch = state.selectionEpoch
  const key = state.selectedKey
  const result = await api.getTask(taskId, { signal })
  if (state.selectionEpoch !== epoch || state.selectedKey !== key) return { ok: false, kind: 'stale' }
  if (!result?.ok) return { ok: false, error: result?.error ?? { code: 'UNKNOWN', message: 'Задача недоступна' } }
  const record = result.data
  if (!validTaskRecord(record, state.selectedRef, record?.task?.request_id)) {
    return { ok: false, error: { code: 'NOT_VERIFIED', message: 'Task не принадлежит выбранной сессии' } }
  }
  state.tasks = upsertTask(state.tasks, record)
  state.selectedTask = record
  return { ok: true, task: record }
}

export async function refreshApprovals(api, state, { signal } = {}) {
  if (!state.selectedRef) return { ok: false, kind: 'blocked' }
  const epoch = state.selectionEpoch
  const key = state.selectedKey
  const ref = state.selectedRef
  const nativeId = ref.native_session_id
  state.approvals = { status: 'loading', items: [], error: null }
  state.questions = { status: 'loading', items: [], error: null }
  const [approvalsR, questionsR] = await Promise.all([
    api.approvals(nativeId, { signal }),
    api.questions(nativeId, { signal }),
  ])
  if (state.selectionEpoch !== epoch || state.selectedKey !== key) return { ok: false, kind: 'stale' }
  const apply = (result) => {
    if (!result?.ok) {
      return {
        status: result?.status === 403 ? 'denied' : result?.status === 501 ? 'unsupported' : 'error',
        items: [],
        error: result?.error ?? { code: 'UNKNOWN', message: 'Список недоступен' },
      }
    }
    const items = (Array.isArray(result.data?.items) ? result.data.items : [])
      .filter(item => item && typeof item === 'object')
      // Core filters by native_session_id; R9 must additionally enforce the
      // exact full SessionRef so foreign installations never appear here.
      .filter(item => sameSession(item.session_ref, ref))
    return { status: items.length ? 'ready' : 'empty', items, error: null }
  }
  state.approvals = apply(approvalsR)
  state.questions = apply(questionsR)
  return { ok: true }
}

export async function refreshActivity(api, state, { signal, timeoutMs } = {}) {
  if (!state.selectedRef) return { ok: false, kind: 'blocked' }
  const epoch = state.selectionEpoch
  const key = state.selectedKey
  const ref = state.selectedRef
  const i = ref.installation
  state.activity = { status: 'loading', events: [], cursor: state.activity.cursor ?? 0, gap: false, error: null }
  const result = await api.refreshEvents({
    environmentId: i.environment_id,
    installationId: i.installation_id,
    sessionId: ref.native_session_id,
    cursor: 0,
    limit: 50,
    signal,
    timeoutMs,
  })
  if (state.selectionEpoch !== epoch || state.selectedKey !== key) return { ok: false, kind: 'stale' }
  if (!result?.ok) {
    state.activity = {
      status: result?.status === 403 ? 'denied' : result?.status === 501 ? 'unsupported' : 'error',
      events: [],
      cursor: 0,
      gap: false,
      error: result?.error ?? { code: 'UNKNOWN', message: 'События недоступны' },
    }
    return { ok: false, error: state.activity.error }
  }
  const events = (Array.isArray(result.data?.events) ? result.data.events : [])
    .filter(event => event && typeof event === 'object')
    // Only events carrying the exact selected SessionRef are displayed; owner-
    // level metadata without identity is never attached to this session.
    .filter(event => sameSession(event.session_ref, ref))
  state.activity = {
    status: events.length ? 'ready' : 'empty',
    events: result.data.denied ? [] : events.slice(0, 50),
    cursor: result.data.cursor ?? 0,
    gap: Boolean(result.data.gap),
    denied: Boolean(result.data.denied),
    error: result.data.denied ? { code: 'PERMISSION_REQUIRED', message: 'Доступ к части событий изменён во время чтения' } : null,
  }
  return { ok: true }
}
