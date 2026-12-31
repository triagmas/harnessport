// R9 browser entrypoint. It composes the same-origin API client, exact-identity
// state, safe DOM views, tasks and observer. The token never leaves memory.

import { createApi } from './api.mjs'
import {
  applyHistoryResult,
  canSendTask,
  clearSessionData,
  findEntry,
  loadHistory,
  loadInventory,
  makeInitialState,
  normalizeSessionRef,
  redactUiText,
  scrubLogicalRequests,
  selectSession,
  sessionKey,
  syncBlockedRequests,
} from './state.mjs'
import { createObserver } from './observer.mjs'
import {
  refreshActivity,
  refreshApprovals,
  refreshTasks,
  submitCurrentTask,
} from './tasks.mjs'
import { createShell, renderAll, renderComposer, renderInspector } from './views.mjs'

const sections = ['meta', 'environments', 'runtimes', 'engines', 'projects', 'sessions', 'capabilities']

function inventoryProblem(inventory) {
  const messages = []
  for (const name of sections) {
    const section = inventory.sections?.[name]
    if (!section) continue
    if (['denied', 'error', 'unsupported', 'timeout'].includes(section.status)) {
      messages.push(`${name}: ${redactUiText(section.error?.message || section.reason || section.status, 160)}`)
    }
    if (Array.isArray(section.partialErrors)) {
      for (const item of section.partialErrors.slice(0, 2)) {
        messages.push(`sessions(${item.environment_id}): ${redactUiText(item.error?.message || 'недоступно', 120)}`)
      }
    }
  }
  return messages.length ? `Часть данных недоступна — ${messages.join('; ')}` : ''
}

export function createApp({
  doc = document,
  win = window,
  fetchImpl = win.fetch?.bind(win),
  api: providedApi = null,
} = {}) {
  const mount = doc.getElementById('app')
  if (!mount) throw new Error('R9: элемент #app не найден')
  const state = makeInitialState()
  const refs = createShell(doc)
  mount.append(refs.root)

  let inventoryAbort = null
  let historyAbort = null
  let tasksAbort = null
  let approvalsAbort = null
  let activityAbort = null
  let submitAbort = null
  let inventorySeq = 0
  let historySeq = 0

  const api = providedApi || createApi({
    fetchImpl,
    baseOrigin: win.location?.origin ?? '',
    onUnauthorized: () => handleUnauthorized(),
  })
  const observer = createObserver({ api })

  function entryForCurrent() {
    return findEntry(state.inventory, state.selectedRef)
  }

  function render() {
    renderAll(refs, state, { entry: entryForCurrent(), handlers, onCopy })
    syncInspectorA11y()
  }

  async function onCopy(text) {
    try {
      if (win.navigator?.clipboard?.writeText) {
        await win.navigator.clipboard.writeText(text)
        return true
      }
    } catch { /* clipboard denied in isolated browser */ }
    return false
  }

  function abortController(controller) {
    if (controller) controller.abort()
  }

  function abortSelectedWork() {
    abortController(historyAbort)
    abortController(tasksAbort)
    abortController(approvalsAbort)
    abortController(activityAbort)
    abortController(submitAbort)
    historyAbort = null
    tasksAbort = null
    approvalsAbort = null
    activityAbort = null
    submitAbort = null
  }

  // Monotonic auth lifecycle reset: the generation never returns to zero, so a
  // late response from an older login can never be accepted after re-login.
  // Private UI is cleared, while scrubbed unresolved-request identity survives
  // so fail-close and exact Core reconciliation still work on the next login.
  function resetForAuth({ phase = 'login', loginError = '' } = {}) {
    const next = makeInitialState()
    next.authEpoch = (state.authEpoch ?? 0) + 1
    next.selectionEpoch = (state.selectionEpoch ?? 0) + 1
    next.theme = state.theme
    next.density = state.density
    next.sidebarOpen = state.sidebarOpen
    next.logicalRequests = scrubLogicalRequests(state.logicalRequests)
    syncBlockedRequests(next)
    next.phase = phase
    next.loginError = loginError
    Object.assign(state, next)
  }

  function resetForLogout() {
    resetForAuth({ phase: 'login', loginError: '' })
    refs.loginToken.value = ''
  }

  function handleUnauthorized() {
    abortController(inventoryAbort)
    inventoryAbort = null
    abortSelectedWork()
    // Token has already been cleared by api.mjs; no authenticated detach can
    // be sent. Drop polling/state so a stale response cannot repopulate UI.
    observer.abort()
    resetForAuth({
      phase: 'login',
      loginError: 'Токен отклонён или сессия истекла. Введите локальный Core token снова.',
    })
    refs.loginToken.value = ''
    render()
    try { refs.loginToken.focus() } catch { /* focus may be unavailable */ }
  }

  function releaseObserver() {
    // Stop polling and best-effort release only our own HTTP handle.
    Promise.resolve(observer.detach(null)).catch(() => {})
  }

  async function loadInventoryAndShow({ afterLogin = false, preserveSelection = false } = {}) {
    abortController(inventoryAbort)
    inventoryAbort = new AbortController()
    const controller = inventoryAbort
    const seq = ++inventorySeq
    const authEpoch = state.authEpoch
    const previous = preserveSelection ? state.selectedKey : ''
    const previousRef = preserveSelection ? state.selectedRef : null
    state.inventoryLoading = true
    state.networkError = ''
    if (!afterLogin) render()
    const result = await loadInventory(api, { signal: controller.signal })
    if (!result || seq !== inventorySeq || state.authEpoch !== authEpoch) return false
    if (result.authRequired) {
      if (state.phase !== 'login') handleUnauthorized()
      return false
    }
    const metaSection = result.sections.meta
    if (metaSection?.status !== 'ready') {
      api.clearToken()
      resetForAuth({
        phase: 'login',
        loginError: `Не удалось подтвердить токен: ${metaSection?.error?.message || 'Core недоступен'}`,
      })
      render()
      return false
    }
    state.inventory = result
    state.inventoryLoading = false
    state.phase = 'ready'
    state.inventoryError = inventoryProblem(result)
    state.loginError = ''
    const stillSelected = previous && previousRef
      ? result.entries.find(entry => entry.key === sessionKey(previousRef))
      : null
    if (preserveSelection && previousRef && stillSelected) {
      render()
      await selectAndLoad(previousRef, { fromUser: false })
      return true
    }
    if (preserveSelection && previousRef && !stillSelected) {
      releaseObserver()
      abortSelectedWork()
      clearSessionData(state)
    }
    render()
    if (!state.selectedRef && result.entries.length) {
      const first = result.entries[0]
      await selectAndLoad(first.ref, { fromUser: false })
    }
    return true
  }

  async function loadHistoryForCurrent() {
    const ref = state.selectedRef
    const entry = entryForCurrent()
    if (!ref || !entry) return
    abortController(historyAbort)
    historyAbort = new AbortController()
    const controller = historyAbort
    const seq = ++historySeq
    const epoch = state.selectionEpoch
    const authEpoch = state.authEpoch
    const key = state.selectedKey
    state.history = { status: 'loading', messages: [], reason: '', error: null, truncated: false, source: '', messageCount: 0 }
    render()
    const result = await loadHistory(api, ref, { signal: controller.signal })
    if (seq !== historySeq || controller.signal.aborted || state.authEpoch !== authEpoch) return
    if (!applyHistoryResult(state, ref, epoch, result, authEpoch)) return
    render()
  }

  async function loadTasksForCurrent() {
    if (!state.selectedRef) return
    abortController(tasksAbort)
    tasksAbort = new AbortController()
    const controller = tasksAbort
    const authEpoch = state.authEpoch
    const allowedKeys = new Set(state.inventory.entries.map(entry => entry.key))
    const epoch = state.selectionEpoch
    const key = state.selectedKey
    const result = await refreshTasks(api, state, { signal: controller.signal, allowedKeys })
    if (state.authEpoch !== authEpoch || state.selectionEpoch !== epoch || state.selectedKey !== key) return
    if (result.ok) render()
    else if (result.kind !== 'stale' && result.kind !== 'aborted') render()
  }

  async function loadApprovalsForCurrent() {
    if (!state.selectedRef) return
    abortController(approvalsAbort)
    approvalsAbort = new AbortController()
    const authEpoch = state.authEpoch
    const epoch = state.selectionEpoch
    const key = state.selectedKey
    await refreshApprovals(api, state, { signal: approvalsAbort.signal })
    if (state.authEpoch !== authEpoch || state.selectionEpoch !== epoch || state.selectedKey !== key) return
    render()
  }

  async function loadActivityForCurrent() {
    if (!state.selectedRef) return
    abortController(activityAbort)
    activityAbort = new AbortController()
    const authEpoch = state.authEpoch
    const epoch = state.selectionEpoch
    const key = state.selectedKey
    await refreshActivity(api, state, { signal: activityAbort.signal, timeoutMs: 2000 })
    if (state.authEpoch !== authEpoch || state.selectionEpoch !== epoch || state.selectedKey !== key) return
    render()
  }

  async function selectAndLoad(ref, { fromUser = true } = {}) {
    const normalized = normalizeSessionRef(ref)
    if (!normalized) return
    const entry = findEntry(state.inventory, normalized)
    if (!entry) {
      state.toast = 'Сессия не найдена в текущем инвентаре; выбор не изменён'
      render()
      return
    }
    if (state.selectedKey === sessionKey(normalized) && fromUser) {
      // Explicit re-selection refreshes history for the same exact session.
      await loadHistoryForCurrent()
      return
    }
    if (observer.current) {
      void Promise.resolve(observer.detach(null)).catch(() => {})
    }
    abortSelectedWork()
    historySeq += 1
    selectSession(state, normalized)
    const authEpoch = state.authEpoch
    const key = state.selectedKey
    render()
    await Promise.all([loadHistoryForCurrent(), loadTasksForCurrent()])
    if (state.authEpoch === authEpoch && state.selectedKey === key && state.inspectorOpen) ensureTabData()
  }

  function ensureTabData() {
    if (!state.inspectorOpen || !state.selectedRef) return
    if (state.inspectorTab === 'permissions' && state.approvals.status === 'idle') {
      Promise.resolve(loadApprovalsForCurrent()).catch(() => {})
    }
    if (state.inspectorTab === 'activity' && state.activity.status === 'idle') {
      Promise.resolve(loadActivityForCurrent()).catch(() => {})
    }
  }

  async function submit() {
    // Gate before aborting anything: a double click must never cancel the
    // first real dispatch, and an ambiguous payload must stay fail-closed.
    if (state.submitting) {
      return { ok: false, kind: 'busy', error: { code: 'SUBMITTING', message: 'Запрос уже отправляется' } }
    }
    const entry = entryForCurrent()
    const check = canSendTask(state, entry)
    if (!check.allowed) {
      render()
      return { ok: false, kind: 'blocked', error: { code: 'NOT_ALLOWED', message: check.reason } }
    }
    abortController(submitAbort)
    submitAbort = new AbortController()
    const controller = submitAbort
    const authEpoch = state.authEpoch
    const epoch = state.selectionEpoch
    const key = state.selectedKey
    const pending = submitCurrentTask(api, state, {
      entry,
      signal: controller.signal,
    })
    // submitCurrentTask marked the request pending synchronously before its
    // first network await; show the pending UI before awaiting the response.
    render()
    const result = await pending
    if (state.authEpoch !== authEpoch || state.selectionEpoch !== epoch || state.selectedKey !== key) {
      return result
    }
    if (state.draft === '') refs.composerInput.value = ''
    render()
    return result
  }

  function isNarrow() {
    try {
      if (typeof win.matchMedia === 'function') return Boolean(win.matchMedia('(max-width: 900px)').matches)
    } catch { /* fall back to width */ }
    return Number(win.innerWidth ?? 9999) <= 900
  }

  function setAttr(node, name, value) {
    if (!node) return
    if (typeof node.setAttribute === 'function') node.setAttribute(name, value)
    else {
      node.attributes = node.attributes ?? {}
      node.attributes[name] = value
    }
  }

  function removeAttr(node, name) {
    if (!node) return
    if (typeof node.removeAttribute === 'function') node.removeAttribute(name)
    if (node.attrs) delete node.attrs[name]
    if (node.attributes) delete node.attributes[name]
  }

  function syncInspectorA11y() {
    if (!refs.inspector) return
    if (state.inspectorOpen && state.phase !== 'login' && isNarrow()) {
      setAttr(refs.inspector, 'role', 'dialog')
      setAttr(refs.inspector, 'aria-modal', 'true')
    } else {
      removeAttr(refs.inspector, 'role')
      removeAttr(refs.inspector, 'aria-modal')
    }
  }

  function focusInspector() {
    try {
      if (typeof refs.inspectorClose?.focus === 'function') refs.inspectorClose.focus()
      else if (typeof refs.inspector?.focus === 'function') refs.inspector.focus()
    } catch { /* focus may be unavailable */ }
  }

  function focusInspectorTrigger() {
    try {
      if (typeof refs.headerInspectorButton?.focus === 'function') refs.headerInspectorButton.focus()
    } catch { /* focus may be unavailable */ }
  }

  function closeInspector({ restoreFocus = true } = {}) {
    if (!state.inspectorOpen) return
    state.inspectorOpen = false
    render()
    if (restoreFocus) focusInspectorTrigger()
  }

  function collectFocusable(node, out = []) {
    if (!node) return out
    const tag = String(node.tagName || '').toUpperCase()
    const hidden = node.hidden === true
      || node.attributes?.hidden !== undefined
      || node.attrs?.hidden !== undefined
    if (hidden) return out
    if (['BUTTON', 'A', 'INPUT', 'TEXTAREA', 'SELECT'].includes(tag)) {
      const tabindex = node.attributes?.tabindex ?? node.attrs?.tabindex
      if (!node.disabled && tabindex !== '-1') out.push(node)
    }
    for (const child of node.children ?? []) collectFocusable(child, out)
    return out
  }

  function trapInspectorTab(event) {
    if (!state.inspectorOpen || !isNarrow()) return false
    const items = collectFocusable(refs.inspector)
    if (items.length === 0) return false
    const active = doc.activeElement
    const index = items.indexOf(active)
    let nextIndex
    if (event.shiftKey) nextIndex = index <= 0 ? items.length - 1 : index - 1
    else nextIndex = index === -1 || index >= items.length - 1 ? 0 : index + 1
    try { items[nextIndex].focus() } catch { /* ignore */ }
    return true
  }

  const handlers = {
    selectSession: (ref) => { void selectAndLoad(ref) },
    retryHistory: () => { void loadHistoryForCurrent() },
    observerAttach: async () => {
      const authEpoch = state.authEpoch
      const key = state.selectedKey
      render()
      const result = await observer.attach(state, state.selectedRef)
      if (state.authEpoch !== authEpoch || state.selectedKey !== key) return result
      render()
      if (result.ok) {
        void observer.run(state).then(() => {
          if (state.authEpoch === authEpoch && state.selectedKey === key) render()
        }).catch(() => {
          if (state.authEpoch === authEpoch && state.selectedKey === key) render()
        })
      }
      return result
    },
    observerPoll: async () => {
      const authEpoch = state.authEpoch
      const key = state.selectedKey
      await observer.pollOnce(state)
      if (state.authEpoch === authEpoch && state.selectedKey === key) render()
    },
    observerDetach: async () => {
      const authEpoch = state.authEpoch
      const key = state.selectedKey
      await observer.detach(state)
      if (state.authEpoch === authEpoch && state.selectedKey === key) render()
    },
    refreshEvents: async () => {
      await loadActivityForCurrent()
    },
    refreshApprovals: async () => {
      await loadApprovalsForCurrent()
    },
    ensureTabData: () => { ensureTabData() },
  }

  // Static action buttons created once by createShell.
  const actionHandlers = {
    'toggle-sidebar': () => { state.sidebarOpen = !state.sidebarOpen; render() },
    'focus-search': () => {
      state.sidebarOpen = true
      render()
      try { refs.search.focus() } catch { /* ignore */ }
    },
    'focus-composer': () => {
      if (!refs.composerInput.disabled) {
        try { refs.composerInput.focus() } catch { /* ignore */ }
      }
    },
    'toggle-theme': () => {
      state.theme = state.theme === 'dark' ? 'light' : 'dark'
      render()
    },
    'toggle-density': () => {
      state.density = state.density === 'comfortable' ? 'compact' : 'comfortable'
      render()
    },
    'toggle-inspector': () => {
      const opening = !state.inspectorOpen
      state.inspectorOpen = opening
      render()
      if (opening) {
        focusInspector()
        ensureTabData()
      } else {
        focusInspectorTrigger()
      }
    },
    'close-inspector': () => {
      closeInspector({ restoreFocus: true })
    },
    'refresh-inventory': () => {
      if (state.inventoryLoading) return
      void loadInventoryAndShow({ preserveSelection: true })
    },
    logout: () => {
      // Abort streams and start a bounded best-effort detach for our own known
      // observer handle with the old bearer BEFORE clearing the token; never
      // send a release with a subsequent login's bearer. The private UI is
      // cleared immediately and the detach never delays logout.
      abortController(inventoryAbort)
      inventoryAbort = null
      abortSelectedWork()
      void observer.detachForLogout(state).catch(() => {})
      api.clearToken()
      resetForLogout()
      render()
      try { refs.loginToken.focus() } catch { /* ignore */ }
    },
  }

  for (const [action, buttons] of Object.entries(refs.actions)) {
    for (const button of buttons) {
      button.addEventListener('click', (event) => {
        event.preventDefault()
        const handler = actionHandlers[action]
        if (handler) handler()
      })
    }
  }

  refs.loginForm.addEventListener('submit', (event) => {
    event.preventDefault()
    if (state.phase === 'loading') return
    const raw = refs.loginToken.value
    if (!api.setToken(raw)) {
      state.loginError = 'Введите непустой локальный Core token без пробелов и управляющих символов.'
      render()
      return
    }
    refs.loginToken.value = ''
    // Successful login starts a fresh monotonic auth generation and clears
    // private UI; scrubbed unresolved requests survive for fail-close.
    resetForAuth({ phase: 'loading' })
    render()
    void loadInventoryAndShow({ afterLogin: true })
  })

  refs.search.addEventListener('input', () => {
    state.search = refs.search.value
    render()
  })

  refs.composerInput.addEventListener('input', () => {
    state.draft = refs.composerInput.value
    // Never erase unresolved request state on input. The composer stays
    // fail-closed only for the exact payload while another task is allowed.
    renderComposer(refs, state, entryForCurrent(), handlers)
  })

  refs.composerInput.addEventListener('keydown', (event) => {
    if (event.isComposing) return
    if ((event.ctrlKey || event.metaKey) && event.key === 'Enter') {
      event.preventDefault()
      if (!refs.sendButton.disabled) void submit()
    }
  })

  refs.sendButton.addEventListener('click', () => {
    if (!refs.sendButton.disabled) void submit()
  })

  const onKeydown = (event) => {
    if (event.isComposing) return
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'k') {
      event.preventDefault()
      state.sidebarOpen = true
      render()
      try { refs.search.focus() } catch { /* ignore */ }
      return
    }
    if (event.key === 'Tab' && state.inspectorOpen && isNarrow()) {
      if (trapInspectorTab(event)) event.preventDefault()
      return
    }
    if (event.key === 'Escape') {
      if (state.inspectorOpen) {
        event.preventDefault()
        closeInspector({ restoreFocus: true })
      } else if (doc.activeElement === refs.search) {
        state.search = ''
        refs.search.value = ''
        render()
      }
    }
  }
  win.addEventListener('keydown', onKeydown)
  const onResize = () => { syncInspectorA11y() }
  if (typeof win.addEventListener === 'function') win.addEventListener('resize', onResize)

  // Initial render: login overlay is visible because no token is persisted.
  render()
  try { refs.loginToken.focus() } catch { /* ignore */ }

  return {
    state,
    refs,
    api,
    observer,
    handlers,
    submit,
    selectAndLoad,
    loadHistoryForCurrent,
    loadTasksForCurrent,
    loadApprovalsForCurrent,
    loadActivityForCurrent,
    destroy() {
      win.removeEventListener('keydown', onKeydown)
      if (typeof win.removeEventListener === 'function') win.removeEventListener('resize', onResize)
      abortController(inventoryAbort)
      abortSelectedWork()
      observer.abort()
    },
  }
}

if (typeof document !== 'undefined' && typeof window !== 'undefined' && document.getElementById('app')) {
  createApp()
}
