// R9 Task, approval/question and activity logic. Every mutation is explicit,
// single-shot and correlated to the exact selected SessionRef. Logical request
// ambiguity is tracked per exact SessionRef + payload digest, independent of
// the current selection, so switching or aborting never loses a possible
// dispatch and typing a different task never erases an unresolved one.

import {
  blockerForDraft,
  canSendTask,
  clearSessionData,
  isUnresolvedRequest,
  logicalRequestKey,
  normalizeSessionRef,
  sameSession,
  sessionKey,
  syncBlockedRequests,
} from './state.mjs'

export { logicalRequestKey } from './state.mjs'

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

export function ensureRequestId(state, ref, text, idFactory = defaultIdFactory) {
  const logical = logicalRequestKey(ref, text)
  if (!logical) return ''
  const existing = state.logicalRequests?.[logical]
  if (existing && isUnresolvedRequest(existing) && existing.requestId) {
    state.requestKey = logical
    state.requestId = existing.requestId
    return existing.requestId
  }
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

function sameAuth(state, authEpoch) {
  return (state.authEpoch ?? 0) === authEpoch
}

function sameSelection(state, key, epoch) {
  return state.selectedKey === key && state.selectionEpoch === epoch
}

function syncSubmitting(state) {
  state.submitting = Boolean(state.inFlightRequests?.[state.selectedKey])
}

function setSessionSubmit(state, key, submit) {
  if (!state.sessionSubmits || typeof state.sessionSubmits !== 'object') state.sessionSubmits = {}
  state.sessionSubmits[key] = submit
  if (state.selectedKey === key) state.lastSubmit = submit
}

function setRegistry(state, logical, patch) {
  if (!state.logicalRequests || typeof state.logicalRequests !== 'object') state.logicalRequests = {}
  const previous = state.logicalRequests[logical] ?? {}
  state.requestSeq = (state.requestSeq ?? 0) + 1
  const next = { ...previous, ...patch, updatedSeq: state.requestSeq }
  state.logicalRequests[logical] = next
  syncBlockedRequests(state)
  return next
}

function settleInFlight(state, key, requestId) {
  const current = state.inFlightRequests?.[key]
  if (current && current.requestId === requestId) delete state.inFlightRequests[key]
  syncSubmitting(state)
}

function markPending(state, { logical, ref, key, requestId }) {
  if (!state.inFlightRequests || typeof state.inFlightRequests !== 'object') state.inFlightRequests = {}
  state.logicalRequests = state.logicalRequests ?? {}
  state.requestSeq = (state.requestSeq ?? 0) + 1
  const record = {
    requestId,
    sessionKey: key,
    ref,
    status: 'pending',
    reason: 'Запрос отправлен; подтверждение ещё не получено',
    taskId: null,
    task: null,
    updatedSeq: state.requestSeq,
  }
  state.logicalRequests[logical] = record
  state.inFlightRequests[key] = { requestId, logicalKey: logical }
  syncBlockedRequests(state)
  return record
}

function blockReasonFor(result) {
  const code = result?.error?.code ?? `HTTP_${result?.status ?? 0}`
  const message = result?.error?.message ?? 'Запрос не выполнен'
  const status = result?.status ?? 0
  if (result?.kind === 'aborted') return { code: 'ABORTED', message: 'Запрос отменён' }
  if (status === 0 || result?.kind === 'network' || result?.kind === 'timeout' || result?.kind === 'redirect') {
    return { code: code || 'UNKNOWN', message: `Исход не подтверждён: ${message}` }
  }
  if (status >= 500) return { code: code || 'UNKNOWN', message: `Исход не подтверждён: ${message}` }
  return { code, message }
}

// Reconcile only a self-consistent TaskRecord whose exact full SessionRef and
// request_id match a known logical request. Only a verified terminal state
// resolves ambiguity; unknown/pending records keep fail-close blocking.
export function reconcileTaskRecord(state, record) {
  if (!record || typeof record !== 'object' || Array.isArray(record)) return null
  const task = record.task
  if (!task || typeof task !== 'object') return null
  const ref = normalizeSessionRef(task.session_ref)
  if (!ref) return null
  if (!validTaskRecord(record, ref, task.request_id)) return null
  const key = sessionKey(ref)
  const outcome = taskOutcome(record)
  for (const [logical, entry] of Object.entries(state.logicalRequests ?? {})) {
    if (!entry || entry.requestId !== task.request_id || entry.sessionKey !== key) continue
    if (!entry.ref || !sameSession(entry.ref, ref)) continue
    if (outcome.kind === 'terminal') {
      setRegistry(state, logical, {
        status: outcome.status,
        reason: '',
        taskId: task.task_id,
        task: record,
      })
      const previous = state.sessionSubmits?.[key]
      setSessionSubmit(state, key, {
        status: outcome.status,
        requestId: task.request_id,
        text: previous?.text ?? '',
        task: record,
        error: null,
      })
      if (state.selectedKey === key) {
        state.requestId = ''
        state.requestKey = ''
      }
    } else if (outcome.kind === 'pending') {
      setRegistry(state, logical, {
        status: 'pending',
        reason: `Task в состоянии ${outcome.status}; завершение не подтверждено`,
        taskId: task.task_id,
        task: record,
      })
      const previous = state.sessionSubmits?.[key]
      setSessionSubmit(state, key, {
        status: 'pending',
        requestId: task.request_id,
        text: previous?.text ?? '',
        task: record,
        error: null,
      })
    } else {
      const error = taskError(record, 'Исход не подтверждён; повтор запроса не выполняется')
      setRegistry(state, logical, {
        status: outcome.status === 'disconnected' ? 'disconnected' : 'unknown',
        reason: error.message,
        taskId: task.task_id,
        task: record,
      })
      const previous = state.sessionSubmits?.[key]
      setSessionSubmit(state, key, {
        status: outcome.status === 'disconnected' ? 'disconnected' : 'unknown',
        requestId: task.request_id,
        text: previous?.text ?? '',
        task: record,
        error,
      })
    }
    return { reconciled: true, terminal: outcome.kind === 'terminal', status: outcome.status, entry }
  }
  return null
}

export async function submitCurrentTask(api, state, { entry, signal, idFactory = defaultIdFactory } = {}) {
  const authEpoch = state.authEpoch ?? 0
  const check = canSendTask(state, entry)
  if (!check.allowed) {
    return { ok: false, kind: 'blocked', error: { code: 'NOT_ALLOWED', message: check.reason } }
  }
  const ref = state.selectedRef
  const key = state.selectedKey
  const epoch = state.selectionEpoch
  const text = state.draft.trim()
  const logical = logicalRequestKey(ref, text)
  if (isUnresolvedRequest(state.logicalRequests?.[logical])) {
    return { ok: false, kind: 'blocked', error: { code: 'NOT_ALLOWED', message: 'Исход запроса неизвестен, повтор не выполняется' } }
  }
  const requestId = ensureRequestId(state, ref, text, idFactory)
  if (!requestId || !ref || !key || !logical) {
    return { ok: false, kind: 'blocked', error: { code: 'INVALID_REQUEST', message: 'Не удалось сформировать запрос' } }
  }
  // Mark ambiguity BEFORE any network await. Even an aborted/remote failure
  // without a verified TaskRecord keeps this exact payload fail-closed.
  markPending(state, { logical, ref, key, requestId })
  state.submitting = true
  const sending = { status: 'sending', requestId, text, task: null, error: null }
  setSessionSubmit(state, key, sending)
  state.toast = ''

  let result
  try {
    result = await api.createTask({ sessionRef: ref, text, requestId }, { signal })
  } catch (error) {
    if (signal?.aborted || error?.name === 'AbortError') {
      result = { ok: false, status: 0, kind: 'aborted', error: { code: 'ABORTED', message: 'Запрос отменён' } }
    } else {
      result = { ok: false, status: 0, kind: 'network', error: { code: 'NETWORK', message: 'Соединение с локальным Core потеряно' } }
    }
  }
  if (!sameAuth(state, authEpoch)) {
    // Logout/unauthorized reset already dismissed old private UI. Never touch
    // the new view or new token state from this stale request.
    return { ok: false, kind: 'stale', requestId, error: { code: 'STALE_AUTH', message: 'Сессия входа изменилась' } }
  }
  settleInFlight(state, key, requestId)
  if (!sameSelection(state, key, epoch)) {
    // Selection changed while the request was pending. Keep ambiguity in the
    // registry for the old exact session only; do not mutate the new view.
    const exactRecord = result?.data && validTaskRecord(result.data, ref, requestId) ? result.data : null
    if (exactRecord) {
      reconcileTaskRecord(state, exactRecord)
    } else if (!result?.ok) {
      const status = result?.status ?? 0
      const submitStatus = result?.kind === 'aborted'
        ? 'unknown'
        : status === 403 ? 'denied'
          : status === 501 || result?.error?.code === 'UNSUPPORTED' ? 'unsupported'
            : status === 401 ? 'auth'
              : status === 409 ? 'conflict'
                : status >= 400 && status < 500 ? 'error' : 'unknown'
      const error = result?.error ?? null
      setSessionSubmit(state, key, { status: submitStatus, requestId, text, task: null, error })
      if (result?.status === 401) {
        setRegistry(state, logical, { status: 'auth', reason: result?.error?.message ?? 'Требуется вход' })
      } else if (result?.status === 403) {
        setRegistry(state, logical, { status: 'denied', reason: result?.error?.message ?? 'Отправка запрещена Core' })
      } else if (result?.status === 501 || result?.error?.code === 'UNSUPPORTED') {
        setRegistry(state, logical, { status: 'unsupported', reason: result?.error?.message ?? 'Отправка не поддерживается' })
      } else if (result?.status && result.status >= 400 && result.status < 500 && result.status !== 409) {
        setRegistry(state, logical, { status: 'error', reason: result?.error?.message ?? 'Запрос не выполнен' })
      } else {
        const reason = blockReasonFor(result)
        setRegistry(state, logical, { status: 'unknown', reason: reason.message })
      }
    } else if (result?.data) {
      // Result body was present but did not carry a valid exact TaskRecord.
      setRegistry(state, logical, {
        status: 'unknown',
        reason: 'Core вернул Task с чужой или неполной identity; результат не показан',
      })
      setSessionSubmit(state, key, {
        status: 'unknown',
        requestId,
        text,
        task: null,
        error: { code: 'NOT_VERIFIED', message: 'Core вернул Task с чужой или неполной identity' },
      })
    } else {
      setSessionSubmit(state, key, {
        status: 'unknown',
        requestId,
        text,
        task: null,
        error: { code: 'UNKNOWN', message: 'Исход запроса не подтверждён' },
      })
    }
    syncSubmitting(state)
    syncBlockedRequests(state)
    return { ok: false, kind: 'stale', requestId, error: { code: 'STALE', message: 'Ответ устарел после смены сессии' } }
  }

  state.submitting = false
  if (!result?.ok) {
    const code = result?.error?.code ?? `HTTP_${result?.status ?? 0}`
    const message = result?.error?.message ?? 'Запрос не выполнен'
    const status = result?.status ?? 0
    if (result?.kind === 'aborted') {
      const error = { code: 'ABORTED', message: 'Запрос отменён' }
      setRegistry(state, logical, { status: 'unknown', reason: 'Запрос отменён; подтверждения нет', taskId: null, task: null })
      setSessionSubmit(state, key, { status: 'aborted', requestId, text, task: null, error })
      return { ok: false, kind: 'aborted', requestId, error }
    }
    if (status === 401) {
      setRegistry(state, logical, { status: 'auth', reason: message || 'Требуется вход' })
      clearSessionData(state)
      state.lastSubmit = { status: 'auth', requestId, text, task: null, error: { code, message } }
      syncBlockedRequests(state)
      return { ok: false, kind: 'auth', requestId, error: { code, message } }
    }
    if (status === 403) {
      state.knownDenied[key] = message || 'Core отклонил session.send для этой сессии'
      setRegistry(state, logical, { status: 'denied', reason: message || 'Отправка запрещена Core' })
      setSessionSubmit(state, key, { status: 'denied', requestId, text, task: null, error: { code, message } })
      return { ok: false, kind: 'denied', requestId, error: { code, message } }
    }
    if (status === 501 || code === 'UNSUPPORTED') {
      state.knownUnsupported[key] = message || 'Отправка задач не поддерживается'
      setRegistry(state, logical, { status: 'unsupported', reason: message || 'Отправка не поддерживается' })
      setSessionSubmit(state, key, { status: 'unsupported', requestId, text, task: null, error: { code, message } })
      return { ok: false, kind: 'unsupported', requestId, error: { code, message } }
    }
    if (result?.data && validTaskRecord(result.data, ref, requestId)) {
      const record = result.data
      reconcileTaskRecord(state, record)
      state.tasks = upsertTask(state.tasks, record)
      state.selectedTask = record
      const outcome = taskOutcome(record)
      if (outcome.kind === 'terminal') {
        setSessionSubmit(state, key, { status: outcome.status, requestId, text, task: record, error: taskError(record, message) })
        state.draft = ''
        state.requestId = ''
        state.requestKey = ''
        return { ok: false, kind: 'terminal', status: outcome.status, requestId, task: record, error: taskError(record, message), outcome }
      }
      if (outcome.kind === 'pending') {
        setSessionSubmit(state, key, { status: outcome.status, requestId, text, task: record, error: taskError(record, message) })
        state.draft = ''
        state.requestId = ''
        state.requestKey = ''
        return { ok: false, kind: 'pending', status: outcome.status, requestId, task: record, error: taskError(record, message), outcome }
      }
      const reason = taskError(record, message).message
      setSessionSubmit(state, key, { status: outcome.kind, requestId, text, task: record, error: taskError(record, reason) })
      return { ok: false, kind: outcome.kind, status: outcome.status, requestId, task: record, error: taskError(record, reason) }
    }
    if (status === 0 || result?.kind === 'network' || result?.kind === 'timeout' || result?.kind === 'redirect' || status >= 500) {
      const reason = blockReasonFor(result)
      setRegistry(state, logical, { status: 'unknown', reason: reason.message, taskId: null, task: null })
      setSessionSubmit(state, key, { status: 'unknown', requestId, text, task: null, error: reason })
      return { ok: false, kind: 'unknown', requestId, error: reason }
    }
    if (status === 409) {
      setRegistry(state, logical, { status: 'conflict', reason: message })
      setSessionSubmit(state, key, { status: 'conflict', requestId, text, task: null, error: { code, message } })
      return { ok: false, kind: 'conflict', requestId, error: { code, message } }
    }
    // Definite client validation rejection: no task was created; the user may
    // correct the payload. It is not an ambiguous dispatch.
    setRegistry(state, logical, { status: 'error', reason: message })
    setSessionSubmit(state, key, { status: 'error', requestId, text, task: null, error: { code, message } })
    return { ok: false, kind: 'error', status, requestId, error: { code, message } }
  }

  const record = result.data
  if (!validTaskRecord(record, ref, requestId)) {
    const reason = 'Core вернул Task с чужой или неполной identity; результат не показан'
    setRegistry(state, logical, { status: 'unknown', reason, taskId: null, task: null })
    setSessionSubmit(state, key, { status: 'unknown', requestId, text, task: null, error: { code: 'NOT_VERIFIED', message: reason } })
    return { ok: false, kind: 'unknown', requestId, error: { code: 'NOT_VERIFIED', message: reason } }
  }
  state.tasks = upsertTask(state.tasks, record)
  state.selectedTask = record
  const outcome = taskOutcome(record)
  if (outcome.kind === 'terminal') {
    reconcileTaskRecord(state, record)
    setSessionSubmit(state, key, { status: outcome.status, requestId, text, task: record, error: null })
    state.draft = ''
    state.requestId = ''
    state.requestKey = ''
    return { ok: true, kind: 'terminal', status: outcome.status, requestId, task: record, outcome }
  }
  if (outcome.kind === 'pending') {
    // Accepted/working is not completion. Keep exact-payload ambiguity so the
    // same task is not blindly resent with a new request_id.
    setRegistry(state, logical, {
      status: 'pending',
      reason: `Task в состоянии ${outcome.status}; завершение не подтверждено`,
      taskId: record.task.task_id,
      task: record,
    })
    setSessionSubmit(state, key, { status: outcome.status, requestId, text, task: record, error: null })
    state.draft = ''
    state.requestId = ''
    state.requestKey = ''
    return { ok: true, kind: 'pending', status: outcome.status, requestId, task: record, outcome }
  }
  const reason = taskError(record, 'Исход не подтверждён; повтор запроса не выполняется').message
  setRegistry(state, logical, {
    status: outcome.status === 'disconnected' ? 'disconnected' : 'unknown',
    reason,
    taskId: record.task.task_id,
    task: record,
  })
  setSessionSubmit(state, key, { status: outcome.status, requestId, text, task: record, error: taskError(record, reason) })
  return { ok: false, kind: outcome.kind, status: outcome.status, requestId, task: record, error: taskError(record, reason) }
}

export function taskVisibleForRef(record, ref) {
  const taskRef = record?.task?.session_ref
  if (!taskRef || !ref) return false
  return sameSession(taskRef, ref)
}

export async function refreshTasks(api, state, { signal, allowedKeys } = {}) {
  const authEpoch = state.authEpoch ?? 0
  const epoch = state.selectionEpoch
  const key = state.selectedKey
  const result = await api.listTasks(20, { signal })
  if (!sameAuth(state, authEpoch)) return { ok: false, kind: 'stale' }
  if (!sameSelection(state, key, epoch)) return { ok: false, kind: 'stale' }
  if (!result?.ok) {
    state.tasksError = result?.error ?? { code: 'UNKNOWN', message: 'Список задач недоступен' }
    return { ok: false, error: state.tasksError }
  }
  const items = (Array.isArray(result.data?.items) ? result.data.items : [])
    .filter(record => validTaskRecord(record, record?.task?.session_ref, record?.task?.request_id))
    .filter(record => !allowedKeys || allowedKeys.has(sessionKey(record.task.session_ref)))
  for (const record of items) reconcileTaskRecord(state, record)
  state.tasks = items.slice(0, 100)
  state.tasksError = null
  const selected = state.selectedRef ? items.find(record => taskVisibleForRef(record, state.selectedRef)) : null
  state.selectedTask = selected ?? null
  syncBlockedRequests(state)
  return { ok: true, items: state.tasks }
}

export async function refreshSelectedTask(api, state, taskId, { signal } = {}) {
  if (!state.selectedRef || typeof taskId !== 'string' || !taskId) return { ok: false, kind: 'blocked' }
  const authEpoch = state.authEpoch ?? 0
  const epoch = state.selectionEpoch
  const key = state.selectedKey
  const result = await api.getTask(taskId, { signal })
  if (!sameAuth(state, authEpoch)) return { ok: false, kind: 'stale' }
  if (!sameSelection(state, key, epoch)) return { ok: false, kind: 'stale' }
  if (!result?.ok) return { ok: false, error: result?.error ?? { code: 'UNKNOWN', message: 'Задача недоступна' } }
  const record = result.data
  if (!validTaskRecord(record, state.selectedRef, record?.task?.request_id)) {
    return { ok: false, error: { code: 'NOT_VERIFIED', message: 'Task не принадлежит выбранной сессии' } }
  }
  reconcileTaskRecord(state, record)
  state.tasks = upsertTask(state.tasks, record)
  state.selectedTask = record
  return { ok: true, task: record }
}

export async function refreshApprovals(api, state, { signal } = {}) {
  if (!state.selectedRef) return { ok: false, kind: 'blocked' }
  const authEpoch = state.authEpoch ?? 0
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
  if (!sameAuth(state, authEpoch)) return { ok: false, kind: 'stale' }
  if (!sameSelection(state, key, epoch)) return { ok: false, kind: 'stale' }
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
  const authEpoch = state.authEpoch ?? 0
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
  if (!sameAuth(state, authEpoch)) return { ok: false, kind: 'stale' }
  if (!sameSelection(state, key, epoch)) return { ok: false, kind: 'stale' }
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
