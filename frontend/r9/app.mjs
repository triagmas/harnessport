// R9 browser entrypoint. It composes the same-origin API client, exact-identity
// state, safe DOM views, tasks and observer. The token never leaves memory.

import { createApi } from './api.mjs'
import {
  applyHistoryResult,
  clearSessionData,
  findEntry,
  loadHistory,
  loadInventory,
  makeInitialState,
  normalizeSessionRef,
  redactUiText,
  selectSession,
  sessionKey,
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

  function resetForLogout() {
    const theme = state.theme
    const density = state.density
    const sidebarOpen = state.sidebarOpen
    Object.assign(state, makeInitialState(), { theme, density, sidebarOpen })
    refs.loginToken.value = ''
  }

  function handleUnauthorized() {
    abortController(inventoryAbort)
    inventoryAbort = null
    abortSelectedWork()
    // Token has already been cleared by api.mjs; no authenticated detach can
    // be sent. Drop polling/state so a stale response cannot repopulate UI.
    observer.abort()
    Object.assign(state, makeInitialState(), {
      theme: state.theme,
      density: state.density,
      sidebarOpen: state.sidebarOpen,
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
    const seq = ++inventorySeq
    const previous = preserveSelection ? state.selectedKey : ''
    const previousRef = preserveSelection ? state.selectedRef : null
    state.inventoryLoading = true
    state.networkError = ''
    if (!afterLogin) render()
    const result = await loadInventory(api, { signal: inventoryAbort.signal })
    if (!result || seq !== inventorySeq) return false
    if (result.authRequired) {
      if (state.phase !== 'login') handleUnauthorized()
      return false
    }
    const metaSection = result.sections.meta
    if (metaSection?.status !== 'ready') {
      api.clearToken()
      state.phase = 'login'
      state.inventoryLoading = false
      state.loginError = `Не удалось подтвердить токен: ${metaSection?.error?.message || 'Core недоступен'}`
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
    const seq = ++historySeq
    const epoch = state.selectionEpoch
    const key = state.selectedKey
    state.history = { status: 'loading', messages: [], reason: '', error: null, truncated: false, source: '', messageCount: 0 }
    render()
    const result = await loadHistory(api, ref, { signal: historyAbort.signal })
    if (seq !== historySeq || historyAbort?.signal.aborted) return
    if (!applyHistoryResult(state, ref, epoch, result)) return
    render()
  }

  async function loadTasksForCurrent() {
    if (!state.selectedRef) return
    abortController(tasksAbort)
    tasksAbort = new AbortController()
    const allowedKeys = new Set(state.inventory.entries.map(entry => entry.key))
    const epoch = state.selectionEpoch
    const key = state.selectedKey
    const result = await refreshTasks(api, state, { signal: tasksAbort.signal, allowedKeys })
    if (state.selectionEpoch !== epoch || state.selectedKey !== key) return
    if (result.ok || result.kind === 'stale' || result.kind === 'aborted') {
      if (result.ok) render()
    } else {
      render()
    }
  }

  async function loadApprovalsForCurrent() {
    if (!state.selectedRef) return
    abortController(approvalsAbort)
    approvalsAbort = new AbortController()
    await refreshApprovals(api, state, { signal: approvalsAbort.signal })
    render()
  }

  async function loadActivityForCurrent() {
    if (!state.selectedRef) return
    abortController(activityAbort)
    activityAbort = new AbortController()
    await refreshActivity(api, state, { signal: activityAbort.signal, timeoutMs: 2000 })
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
    render()
    await Promise.all([loadHistoryForCurrent(), loadTasksForCurrent()])
    if (state.inspectorOpen) ensureTabData()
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
    const entry = entryForCurrent()
    abortController(submitAbort)
    submitAbort = new AbortController()
    const epoch = state.selectionEpoch
    const key = state.selectedKey
    const result = await submitCurrentTask(api, state, {
      entry,
      signal: submitAbort.signal,
    })
    if (state.selectionEpoch !== epoch || state.selectedKey !== key) return result
    if (state.draft === '') refs.composerInput.value = ''
    render()
    return result
  }

  const handlers = {
    selectSession: (ref) => { void selectAndLoad(ref) },
    retryHistory: () => { void loadHistoryForCurrent() },
    observerAttach: async () => {
      render()
      const result = await observer.attach(state, state.selectedRef)
      render()
      if (result.ok) {
        void observer.run(state).then(() => render()).catch(() => render())
      }
      return result
    },
    observerPoll: async () => {
      await observer.pollOnce(state)
      render()
    },
    observerDetach: async () => {
      await observer.detach(state)
      render()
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
      state.inspectorOpen = !state.inspectorOpen
      render()
      if (state.inspectorOpen) ensureTabData()
      else if (observer.current) {
        // Closing the card keeps observation unless the user explicitly detaches.
      }
    },
    'close-inspector': () => {
      state.inspectorOpen = false
      render()
    },
    'refresh-inventory': () => {
      if (state.inventoryLoading) return
      void loadInventoryAndShow({ preserveSelection: true })
    },
    logout: () => {
      const handle = observer.current
      if (handle) {
        void Promise.resolve(observer.detach(null)).catch(() => {})
      }
      abortController(inventoryAbort)
      inventoryAbort = null
      abortSelectedWork()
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
    state.loginError = ''
    state.phase = 'loading'
    render()
    void loadInventoryAndShow({ afterLogin: true })
  })

  refs.search.addEventListener('input', () => {
    state.search = refs.search.value
    render()
  })

  refs.composerInput.addEventListener('input', () => {
    state.draft = refs.composerInput.value
    if (state.selectedKey && state.blockedRequests[state.selectedKey]) {
      delete state.blockedRequests[state.selectedKey]
    }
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
    if (event.key === 'Escape') {
      if (state.inspectorOpen) {
        state.inspectorOpen = false
        render()
      } else if (doc.activeElement === refs.search) {
        state.search = ''
        refs.search.value = ''
        render()
      }
    }
  }
  win.addEventListener('keydown', onKeydown)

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
    destroy() {
      win.removeEventListener('keydown', onKeydown)
      abortController(inventoryAbort)
      abortSelectedWork()
      observer.abort()
    },
  }
}

if (typeof document !== 'undefined' && typeof window !== 'undefined' && document.getElementById('app')) {
  createApp()
}
