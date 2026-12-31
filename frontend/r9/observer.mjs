// R9 observer controller: attach/poll/detach only through the existing scoped
// HTTP handle. It never controls the native agent, container or external engine.
// Every post-await write is bound to the same auth epoch, selected ref and
// exact handle, so late cleanup can never overwrite a newer attach or state.

import { normalizeSessionRef, sameSession, sessionKey } from './state.mjs'

const defaultSleep = (ms) => new Promise(resolve => setTimeout(resolve, ms))

function idleObserver(reason = '') {
  return { status: 'idle', attachmentId: '', events: [], closed: false, polls: 0, reason, error: null }
}

function errorObserver(reason, error) {
  return { status: 'error', attachmentId: '', events: [], closed: false, polls: 0, reason, error }
}

function combineSignals(...signals) {
  const controller = new AbortController()
  const present = signals.filter(Boolean)
  const listeners = []
  for (const source of present) {
    if (source.aborted) { controller.abort(); break }
    const onAbort = () => controller.abort()
    source.addEventListener('abort', onAbort, { once: true })
    listeners.push([source, onAbort])
  }
  return {
    signal: controller.signal,
    cleanup() {
      for (const [source, listener] of listeners) source.removeEventListener('abort', listener)
    },
  }
}

export function createObserver({
  api,
  maxPolls = 4,
  pollDelayMs = 250,
  sleep = defaultSleep,
  detachTimeoutMs = 1500,
} = {}) {
  let current = null
  let attachSeq = 0

  function authOf(state) {
    return state?.authEpoch ?? 0
  }

  function clearCurrent() {
    const handle = current
    current = null
    if (handle) handle.abortController.abort()
    return handle
  }

  function clearIfCurrent(handle) {
    if (current !== handle) return null
    return clearCurrent()
  }

  function apiGeneration() {
    return typeof api.authGeneration === 'number' ? api.authGeneration : null
  }

  function generationChanged(expected) {
    if (expected === null) return false
    return apiGeneration() !== expected
  }

  async function detachHandle(attachmentId, timeoutMs = detachTimeoutMs, guard = {}, { logout = false } = {}) {
    if (!attachmentId) return { ok: true, alreadyDetached: true, skipped: 'empty' }
    // Never release an old handle with a newer bearer lifecycle.
    if (
      (guard.expectedApiGeneration !== undefined && generationChanged(guard.expectedApiGeneration))
      || (typeof guard.getAuthEpoch === 'function' && guard.getAuthEpoch() !== guard.authEpoch)
    ) {
      return { ok: false, skipped: 'stale-auth', error: { code: 'STALE_AUTH', message: 'Авторизация изменилась' } }
    }
    const controller = new AbortController()
    const timer = setTimeout(() => controller.abort(), Math.max(50, timeoutMs))
    try {
      const result = await api.detachAttachment(attachmentId, {
        signal: controller.signal,
        ...(logout ? { logoutDetach: true } : {}),
      })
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
    const authEpoch = authOf(state)
    const apiGen = apiGeneration()
    const seq = ++attachSeq
    const stillCurrent = () => seq === attachSeq
      && authOf(state) === authEpoch
      && !generationChanged(apiGen)
      && state.selectionEpoch === epoch
      && state.selectedKey === key
    const guard = { expectedApiGeneration: apiGen, getAuthEpoch: () => authOf(state), authEpoch }
    let old = null
    if (current) old = clearCurrent()
    // Only our own HTTP handle is released; external agent is untouched.
    // If authorization changed since it was attached, never release it with a
    // newer bearer token.
    if (old && (old.apiGeneration === null || old.apiGeneration === apiGen)) {
      const detached = await detachHandle(old.attachmentId, detachTimeoutMs, guard)
      if (detached?.skipped === 'stale-auth') return { ok: false, kind: 'stale' }
    }
    if (!stillCurrent()) return { ok: false, kind: 'stale' }
    state.observer = { status: 'attaching', attachmentId: '', events: [], closed: false, polls: 0, reason: '', error: null }
    const result = await api.attachSession(normalized, { signal })
    if (!stillCurrent()) {
      if (result?.ok && typeof result.data?.attachment_id === 'string') {
        // The attach call used the old lifecycle; do not use a newer token to
        // detach it and do not touch newer observer state.
        if (authOf(state) === authEpoch && !generationChanged(apiGen)) {
          const detached = await detachHandle(result.data.attachment_id, detachTimeoutMs, guard)
          if (detached?.skipped === 'stale-auth') return { ok: false, kind: 'stale' }
        }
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
      if (typeof attachmentId === 'string' && attachmentId) {
        const detached = await detachHandle(attachmentId, detachTimeoutMs, guard)
        if (detached?.skipped === 'stale-auth') return { ok: false, kind: 'stale' }
      }
      if (!stillCurrent()) return { ok: false, kind: 'stale' }
      const error = { code: 'NOT_VERIFIED', message: 'Core вернул наблюдение для другой сессии или без handle' }
      state.observer = errorObserver(error.message, error)
      return { ok: false, error }
    }
    if (!stillCurrent()) return { ok: false, kind: 'stale' }
    const controller = new AbortController()
    current = {
      ref: normalized,
      key,
      attachmentId,
      epoch,
      authEpoch,
      apiGeneration: apiGen,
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
    const authEpoch = authOf(state)
    const apiGen = handle.apiGeneration
    if (
      authEpoch !== handle.authEpoch
      || generationChanged(apiGen)
      || state.selectionEpoch !== handle.epoch
      || state.selectedKey !== handle.key
    ) {
      clearIfCurrent(handle)
      return { ok: false, kind: 'stale' }
    }
    if (handle.polls >= maxPolls) {
      state.observer = { ...state.observer, status: 'paused', reason: `Достигнут лимит опросов (${maxPolls}); наблюдение можно завершить или продолжить вручную` }
      return { ok: false, kind: 'bounded' }
    }
    handle.polls += 1
    const combined = combineSignals(handle.abortController.signal, signal)
    let result
    try {
      result = await api.pollAttachment(handle.attachmentId, { maxEvents, signal: combined.signal })
    } finally {
      combined.cleanup()
    }
    if (
      current !== handle
      || authOf(state) !== authEpoch
      || generationChanged(apiGen)
      || state.selectionEpoch !== epoch
      || state.selectedKey !== key
    ) {
      return { ok: false, kind: 'stale' }
    }
    if (!result?.ok) {
      if (result?.kind === 'aborted') return { ok: false, kind: 'aborted' }
      if (result?.kind === 'stale') return { ok: false, kind: 'stale' }
      const error = result?.error ?? { code: 'UNKNOWN', message: 'Опрос наблюдения не выполнен' }
      state.observer = { ...state.observer, status: 'error', polls: handle.polls, error, reason: error.message }
      return { ok: false, error }
    }
    const data = result.data ?? {}
    const events = Array.isArray(data.events) ? data.events : []
    // Foreign/stale event identity invalidates this handle and is never shown.
    for (const event of events) {
      if (event && event.session_ref && !sameSession(event.session_ref, handle.ref)) {
        if (
          current !== handle
          || authOf(state) !== authEpoch
          || generationChanged(apiGen)
          || state.selectionEpoch !== epoch
          || state.selectedKey !== key
        ) {
          return { ok: false, kind: 'stale' }
        }
        clearIfCurrent(handle)
        const guard = { expectedApiGeneration: apiGen, getAuthEpoch: () => authOf(state), authEpoch }
        const detached = await detachHandle(handle.attachmentId, detachTimeoutMs, guard)
        if (detached?.skipped === 'stale-auth') return { ok: false, kind: 'stale' }
        if (
          authOf(state) !== authEpoch
          || generationChanged(apiGen)
          || state.selectionEpoch !== epoch
          || state.selectedKey !== key
          || current !== null
        ) {
          return { ok: false, kind: 'stale' }
        }
        const error = { code: 'NOT_VERIFIED', message: 'Событие наблюдения относится к чужой сессии; наблюдение остановлено' }
        state.observer = errorObserver(error.message, error)
        return { ok: false, error, kind: 'foreign' }
      }
    }
    if (
      current !== handle
      || authOf(state) !== authEpoch
      || generationChanged(apiGen)
      || state.selectionEpoch !== epoch
      || state.selectedKey !== key
    ) {
      return { ok: false, kind: 'stale' }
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
      clearIfCurrent(handle)
      return { ok: true, closed: true, events: accepted.slice(0, 100), polls: handle.polls }
    }
    return { ok: true, closed: false, events: accepted.slice(0, 100), polls: handle.polls }
  }

  async function run(state) {
    const handle = current
    if (!handle) return { ok: false, kind: 'none' }
    while (
      current === handle
      && handle.polls < maxPolls
      && authOf(state) === handle.authEpoch
      && !generationChanged(handle.apiGeneration)
      && state.selectionEpoch === handle.epoch
      && state.selectedKey === handle.key
    ) {
      const result = await pollOnce(state)
      if (!result.ok || result.closed) return result
      await sleep(pollDelayMs)
    }
    if (
      current === handle
      && authOf(state) === handle.authEpoch
      && !generationChanged(handle.apiGeneration)
      && state.selectionEpoch === handle.epoch
      && state.selectedKey === handle.key
    ) {
      state.observer = { ...state.observer, status: 'paused', reason: `Достигнут лимит опросов (${maxPolls}); можно продолжить вручную` }
      return { ok: true, bounded: true, polls: handle.polls }
    }
    if (current === handle) clearIfCurrent(handle)
    return { ok: true, stopped: true }
  }

  async function detach(state = null) {
    const handle = clearCurrent()
    if (!handle) {
      if (state) state.observer = idleObserver('')
      return { ok: true, detached: false, alreadyDetached: true }
    }
    const seqStart = attachSeq
    const authEpoch = state ? authOf(state) : handle.authEpoch
    const key = state ? state.selectedKey : handle.key
    const epoch = state ? state.selectionEpoch : handle.epoch
    const guard = {
      expectedApiGeneration: handle.apiGeneration,
      ...(state ? { getAuthEpoch: () => authOf(state), authEpoch } : {}),
    }
    const result = await detachHandle(handle.attachmentId, detachTimeoutMs, guard)
    if (result?.skipped === 'stale-auth') return { ok: false, kind: 'stale', attachmentId: handle.attachmentId, detached: false }
    if (state) {
      const unchanged = attachSeq === seqStart
        && authOf(state) === authEpoch
        && !generationChanged(handle.apiGeneration)
        && state.selectedKey === key
        && state.selectionEpoch === epoch
        && current === null
      if (unchanged) {
        if (result.ok) state.observer = idleObserver('')
        else state.observer = { ...state.observer, status: 'error', attachmentId: '', reason: result.error.message, error: result.error }
      }
    }
    return { ...result, attachmentId: handle.attachmentId, detached: true }
  }

  // Explicit logout: start a bounded best-effort detach for the one known own
  // handle while the old bearer is still current. The clearToken call that
  // follows must not abort this one request; a late reply cannot touch state.
  // With no current auth (for example after 401) the handle is simply dropped
  // and bounded by the server's idle reaper/expiry.
  function detachForLogout(state = null, { timeoutMs = detachTimeoutMs } = {}) {
    const handle = clearCurrent()
    if (!handle) return Promise.resolve({ ok: true, detached: false, alreadyDetached: true })
    const authEpoch = state ? authOf(state) : handle.authEpoch
    const apiGen = apiGeneration()
    if (
      handle.authEpoch !== authEpoch
      || (handle.apiGeneration !== null && apiGen !== null && handle.apiGeneration !== apiGen)
      || (typeof api.hasToken === 'function' && !api.hasToken())
    ) {
      return Promise.resolve({ ok: false, skipped: 'stale-auth', detached: false, attachmentId: handle.attachmentId })
    }
    const guard = {
      expectedApiGeneration: handle.apiGeneration,
      ...(state ? { getAuthEpoch: () => authOf(state), authEpoch } : {}),
    }
    // detachHandle starts the API request synchronously before its first await,
    // so the logout flow can clear the token immediately afterwards.
    return detachHandle(handle.attachmentId, timeoutMs, guard, { logout: true }).then(result => {
      if (result?.skipped === 'stale-auth') {
        return { ok: false, skipped: 'stale-auth', detached: false, attachmentId: handle.attachmentId }
      }
      return { ...result, attachmentId: handle.attachmentId, detached: true }
    })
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
    detachForLogout,
    abort,
    get current() { return current },
  }
}
