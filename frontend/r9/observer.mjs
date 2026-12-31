// R9 observer controller: attach/poll/detach only through the existing scoped
// HTTP handle. It never controls the native agent, container or external engine.

import { normalizeSessionRef, sameSession, sessionKey } from './state.mjs'

const defaultSleep = (ms) => new Promise(resolve => setTimeout(resolve, ms))

function idleObserver(reason = '') {
  return { status: 'idle', attachmentId: '', events: [], closed: false, polls: 0, reason, error: null }
}

function errorObserver(reason, error) {
  return { status: 'error', attachmentId: '', events: [], closed: false, polls: 0, reason, error }
}

export function createObserver({
  api,
  maxPolls = 4,
  pollDelayMs = 250,
  sleep = defaultSleep,
  detachTimeoutMs = 1500,
} = {}) {
  let current = null

  function clearCurrent() {
    const handle = current
    current = null
    if (handle) handle.abortController.abort()
    return handle
  }

  async function detachHandle(attachmentId, timeoutMs = detachTimeoutMs) {
    if (!attachmentId) return { ok: true, alreadyDetached: true }
    const controller = new AbortController()
    const timer = setTimeout(() => controller.abort(), Math.max(50, timeoutMs))
    try {
      const result = await api.detachAttachment(attachmentId, { signal: controller.signal })
      if (result?.ok) return { ok: true, detached: true }
      if (result?.status === 404) return { ok: true, alreadyDetached: true }
      return { ok: false, error: result?.error ?? { code: 'UNKNOWN', message: 'Не удалось отсоединить наблюдение' } }
    } catch {
      return { ok: false, error: { code: 'NETWORK', message: 'Не удалось отсоединить наблюдение' } }
    } finally {
      clearTimeout(timer)
    }
  }

  async function attach(state, ref, { signal } = {}) {
    const normalized = normalizeSessionRef(ref)
    if (!normalized) {
      state.observer = errorObserver('Невалидный адрес сессии', { code: 'INVALID_SESSION_REF', message: 'Невалидный адрес сессии' })
      return { ok: false, error: state.observer.error }
    }
    const key = sessionKey(normalized)
    const epoch = state.selectionEpoch
    if (current) {
      const old = clearCurrent()
      // Only our own HTTP handle is released; external agent is untouched.
      await detachHandle(old.attachmentId)
    }
    if (state.selectionEpoch !== epoch || state.selectedKey !== key) return { ok: false, kind: 'stale' }
    state.observer = { status: 'attaching', attachmentId: '', events: [], closed: false, polls: 0, reason: '', error: null }
    const result = await api.attachSession(normalized, { signal })
    if (state.selectionEpoch !== epoch || state.selectedKey !== key) {
      if (result?.ok && typeof result.data?.attachment_id === 'string') {
        await detachHandle(result.data.attachment_id)
      }
      return { ok: false, kind: 'stale' }
    }
    if (!result?.ok) {
      const error = result?.error ?? { code: 'UNKNOWN', message: 'Наблюдение недоступно' }
      state.observer = errorObserver(error.message, error)
      return { ok: false, error }
    }
    const data = result.data
    const attachmentId = data?.attachment_id
    if (typeof attachmentId !== 'string' || !attachmentId || !sameSession(data?.session_ref, normalized)) {
      if (typeof attachmentId === 'string' && attachmentId) await detachHandle(attachmentId)
      const error = { code: 'NOT_VERIFIED', message: 'Core вернул наблюдение для другой сессии или без handle' }
      state.observer = errorObserver(error.message, error)
      return { ok: false, error }
    }
    const controller = new AbortController()
    if (signal) {
      if (signal.aborted) controller.abort()
      else signal.addEventListener('abort', () => controller.abort(), { once: true })
    }
    current = {
      ref: normalized,
      key,
      attachmentId,
      epoch,
      polls: 0,
      events: [],
      closed: false,
      abortController: controller,
    }
    state.observer = {
      status: 'attached',
      attachmentId,
      events: [],
      closed: false,
      polls: 0,
      reason: '',
      error: null,
    }
    return { ok: true, attachmentId, mode: data?.mode ?? 'observe', native: data?.native ?? 'NOT_VERIFIED' }
  }

  async function pollOnce(state, { maxEvents = 20, signal } = {}) {
    const handle = current
    if (!handle) return { ok: false, kind: 'none' }
    const epoch = state.selectionEpoch
    const key = state.selectedKey
    if (state.selectionEpoch !== handle.epoch || state.selectedKey !== handle.key) {
      clearCurrent()
      return { ok: false, kind: 'stale' }
    }
    if (handle.polls >= maxPolls) {
      state.observer = { ...state.observer, status: 'paused', reason: `Достигнут лимит опросов (${maxPolls}); наблюдение можно завершить или продолжить вручную` }
      return { ok: false, kind: 'bounded' }
    }
    handle.polls += 1
    const result = await api.pollAttachment(handle.attachmentId, { maxEvents }, { signal: signal ?? handle.abortController.signal })
    if (!current || current !== handle || state.selectionEpoch !== epoch || state.selectedKey !== key) {
      return { ok: false, kind: 'stale' }
    }
    if (!result?.ok) {
      if (result?.kind === 'aborted') return { ok: false, kind: 'aborted' }
      const error = result?.error ?? { code: 'UNKNOWN', message: 'Опрос наблюдения не выполнен' }
      state.observer = { ...state.observer, status: 'error', polls: handle.polls, error, reason: error.message }
      return { ok: false, error }
    }
    const data = result.data ?? {}
    const events = Array.isArray(data.events) ? data.events : []
    // Foreign/stale event identity invalidates this handle and is never shown.
    for (const event of events) {
      if (event && event.session_ref && !sameSession(event.session_ref, handle.ref)) {
        const old = clearCurrent()
        await detachHandle(old.attachmentId)
        const error = { code: 'NOT_VERIFIED', message: 'Событие наблюдения относится к чужой сессии; наблюдение остановлено' }
        state.observer = errorObserver(error.message, error)
        return { ok: false, error, kind: 'foreign' }
      }
    }
    const accepted = events.filter(event => event && typeof event === 'object')
    handle.events.push(...accepted)
    if (handle.events.length > 100) handle.events = handle.events.slice(0, 100)
    handle.closed = Boolean(data.closed)
    state.observer = {
      status: handle.closed ? 'closed' : 'attached',
      attachmentId: handle.attachmentId,
      events: handle.events.slice(),
      closed: handle.closed,
      polls: handle.polls,
      reason: handle.closed ? 'Адаптер закрыл наблюдение' : '',
      error: null,
    }
    if (handle.closed) {
      clearCurrent()
      return { ok: true, closed: true, events: accepted.slice(0, 100), polls: handle.polls }
    }
    return { ok: true, closed: false, events: accepted.slice(0, 100), polls: handle.polls }
  }

  async function run(state) {
    const handle = current
    if (!handle) return { ok: false, kind: 'none' }
    while (current === handle && handle.polls < maxPolls) {
      if (state.selectionEpoch !== handle.epoch || state.selectedKey !== handle.key) break
      const result = await pollOnce(state)
      if (!result.ok || result.closed) return result
      await sleep(pollDelayMs)
    }
    if (current === handle) {
      state.observer = { ...state.observer, status: 'paused', reason: `Достигнут лимит опросов (${maxPolls}); можно продолжить вручную` }
      return { ok: true, bounded: true, polls: handle.polls }
    }
    return { ok: true, stopped: true }
  }

  async function detach(state = null) {
    const handle = clearCurrent()
    if (!handle) {
      if (state) state.observer = idleObserver('')
      return { ok: true, detached: false, alreadyDetached: true }
    }
    const result = await detachHandle(handle.attachmentId)
    if (state) {
      if (result.ok) state.observer = idleObserver('')
      else state.observer = { ...state.observer, status: 'error', attachmentId: '', reason: result.error.message, error: result.error }
    }
    return { ...result, attachmentId: handle.attachmentId, detached: true }
  }

  function abort() {
    const handle = clearCurrent()
    return { ok: true, aborted: Boolean(handle), attachmentId: handle?.attachmentId ?? '' }
  }

  return {
    attach,
    pollOnce,
    run,
    detach,
    abort,
    get current() { return current },
  }
}
