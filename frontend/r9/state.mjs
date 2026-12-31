// R9 state, exact SessionRef identity, inventory and history loading.
// No browser storage, no URL parsing and no token handling live here.

const ID = /^[A-Za-z0-9._:-]+$/
const MAX_HISTORY_MESSAGES = 64
const MAX_MESSAGE_CHARS = 8192
const MAX_HISTORY_CHARS = 70000

export function normalizeSessionRef(input) {
  if (!input || typeof input !== 'object' || Array.isArray(input)) return null
  const installation = input.installation
  if (!installation || typeof installation !== 'object' || Array.isArray(installation)) return null
  const environment_id = installation.environment_id
  const engine_id = installation.engine_id
  const installation_id = installation.installation_id
  const native_session_id = input.native_session_id
  const project_id = input.project_id ?? null
  for (const value of [environment_id, engine_id, installation_id, native_session_id]) {
    if (typeof value !== 'string' || !ID.test(value)) return null
  }
  if (project_id !== null && (typeof project_id !== 'string' || !ID.test(project_id))) return null
  return {
    installation: { environment_id, engine_id, installation_id },
    native_session_id,
    ...(project_id === null ? {} : { project_id }),
  }
}

// Exact full SessionRef key, including optional project_id. Two installations
// sharing the same native_session_id therefore have different keys.
export function sessionKey(ref) {
  const normalized = normalizeSessionRef(ref)
  if (!normalized) return ''
  const i = normalized.installation
  return JSON.stringify([
    i.environment_id,
    i.engine_id,
    i.installation_id,
    normalized.native_session_id,
    normalized.project_id ?? null,
  ])
}

// Registry identity key excludes project_id (it can appear later).
export function identityKey(ref) {
  const normalized = normalizeSessionRef(ref)
  if (!normalized) return ''
  const i = normalized.installation
  return JSON.stringify([i.environment_id, i.engine_id, i.installation_id, normalized.native_session_id])
}

export function sameSession(left, right) {
  const a = normalizeSessionRef(left)
  const b = normalizeSessionRef(right)
  return Boolean(a && b && sessionKey(a) === sessionKey(b))
}

export function makeInitialState() {
  return {
    phase: 'login', // login | loading | ready | error
    loginError: '',
    networkError: '',
    inventoryLoading: false,
    inventoryError: null,
    inventory: {
      meta: null,
      environments: [],
      runtimes: null,
      capabilities: null,
      models: null,
      engines: [],
      projects: [],
      sessions: [],
      entries: [],
      sections: {},
      authRequired: false,
    },
    selectedRef: null,
    selectedKey: '',
    selectionEpoch: 0,
    history: { status: 'idle', messages: [], reason: '', error: null, truncated: false, source: '', messageCount: 0 },
    tasks: [],
    tasksError: null,
    selectedTask: null,
    approvals: { status: 'idle', items: [], error: null },
    questions: { status: 'idle', items: [], error: null },
    activity: { status: 'idle', events: [], cursor: 0, gap: false, error: null },
    observer: { status: 'idle', attachmentId: '', events: [], closed: false, polls: 0, reason: '', error: null },
    inspectorOpen: false,
    inspectorTab: 'session',
    sidebarOpen: true,
    theme: 'dark',
    density: 'comfortable',
    search: '',
    draft: '',
    submitting: false,
    requestId: '',
    requestKey: '',
    lastSubmit: null,
    blockedRequests: {},
    knownDenied: {},
    knownUnsupported: {},
    toast: '',
    expandedProjects: {},
  }
}

export function selectSession(state, ref) {
  const normalized = normalizeSessionRef(ref)
  if (!normalized) return null
  const key = sessionKey(normalized)
  state.selectionEpoch += 1
  state.selectedRef = normalized
  state.selectedKey = key
  state.history = { status: 'loading', messages: [], reason: '', error: null, truncated: false, source: '', messageCount: 0 }
  state.tasksError = null
  state.selectedTask = null
  state.observer = { status: 'idle', attachmentId: '', events: [], closed: false, polls: 0, reason: '', error: null }
  state.activity = { status: 'idle', events: [], cursor: 0, gap: false, error: null }
  state.approvals = { status: 'idle', items: [], error: null }
  state.questions = { status: 'idle', items: [], error: null }
  state.draft = ''
  state.requestId = ''
  state.requestKey = ''
  state.lastSubmit = null
  state.submitting = false
  state.toast = ''
  return key
}

export function clearSessionData(state) {
  state.selectionEpoch += 1
  state.selectedRef = null
  state.selectedKey = ''
  state.history = { status: 'idle', messages: [], reason: '', error: null, truncated: false, source: '', messageCount: 0 }
  state.tasks = []
  state.selectedTask = null
  state.tasksError = null
  state.observer = { status: 'idle', attachmentId: '', events: [], closed: false, polls: 0, reason: '', error: null }
  state.activity = { status: 'idle', events: [], cursor: 0, gap: false, error: null }
  state.approvals = { status: 'idle', items: [], error: null }
  state.questions = { status: 'idle', items: [], error: null }
  state.draft = ''
  state.requestId = ''
  state.requestKey = ''
  state.lastSubmit = null
  state.submitting = false
  state.toast = ''
}

export function applyHistoryResult(state, ref, epoch, result) {
  if (state.selectionEpoch !== epoch || state.selectedKey !== sessionKey(ref)) return false
  state.history = result
  return true
}

function mapError(result, fallback = 'Запрос не выполнен') {
  if (!result || typeof result !== 'object') return { code: 'UNKNOWN', message: fallback }
  return {
    code: result.error?.code ?? `HTTP_${result.status ?? 0}`,
    message: result.error?.message ?? fallback,
  }
}

function failureStatus(result) {
  if (!result || result.ok) return 'error'
  if (result.kind === 'aborted' || result.error?.code === 'ABORTED') return 'aborted'
  if (result.status === 401) return 'auth'
  if (result.status === 403) return 'denied'
  if (result.status === 501 || result.error?.code === 'UNSUPPORTED' || result.error?.code === 'NOT_VERIFIED') return 'unsupported'
  if (result.status === 404) return 'stale'
  if (result.kind === 'timeout') return 'timeout'
  return 'error'
}

export function historyFailure(result) {
  const status = failureStatus(result)
  const error = mapError(result, 'История недоступна')
  const reason = error.message
  return { status, messages: [], reason, error, truncated: false, source: '', messageCount: 0 }
}

export async function loadHistory(api, ref, { signal } = {}) {
  const normalized = normalizeSessionRef(ref)
  if (!normalized) {
    return {
      status: 'error',
      messages: [],
      reason: 'Невалидный адрес сессии',
      error: { code: 'INVALID_SESSION_REF', message: 'Невалидный адрес сессии' },
      truncated: false,
      source: '',
      messageCount: 0,
    }
  }
  const result = await api.sessionHistory(normalized, { signal })
  if (signal?.aborted) return historyFailure({ ok: false, kind: 'aborted', error: { code: 'ABORTED', message: 'Запрос отменён' } })
  if (!result?.ok) return historyFailure(result)
  const doc = result.data
  if (!doc || typeof doc !== 'object' || Array.isArray(doc)) {
    return {
      status: 'error',
      messages: [],
      reason: 'Core вернул некорректный документ истории',
      error: { code: 'NOT_VERIFIED', message: 'Core вернул некорректный документ истории' },
      truncated: false,
      source: '',
      messageCount: 0,
    }
  }
  if (!sameSession(doc.session_ref, normalized)) {
    return {
      status: 'stale',
      messages: [],
      reason: 'Ответ истории относится к другой сессии и не показан',
      error: { code: 'NOT_VERIFIED', message: 'Ответ истории относится к другой сессии' },
      truncated: false,
      source: '',
      messageCount: 0,
    }
  }
  if (!Array.isArray(doc.messages) || doc.messages.length > MAX_HISTORY_MESSAGES) {
    return {
      status: 'error',
      messages: [],
      reason: 'История не подтверждена: превышен или нарушен формат сообщений',
      error: { code: 'NOT_VERIFIED', message: 'История не подтверждена' },
      truncated: false,
      source: '',
      messageCount: 0,
    }
  }
  const messages = []
  let total = 0
  for (const item of doc.messages) {
    if (!item || typeof item !== 'object') return invalidHistory()
    if (typeof item.message_id !== 'string' || !item.message_id) return invalidHistory()
    if (item.role !== 'user' && item.role !== 'assistant') return invalidHistory()
    if (typeof item.text !== 'string' || item.text.length === 0 || item.text.length > MAX_MESSAGE_CHARS) return invalidHistory()
    total += item.text.length
    if (total > MAX_HISTORY_CHARS) return invalidHistory()
    messages.push({ message_id: item.message_id, role: item.role, text: item.text })
  }
  return {
    status: 'ready',
    messages,
    reason: '',
    error: null,
    truncated: Boolean(doc.truncated),
    source: typeof doc.source === 'string' ? doc.source : '',
    schema: typeof doc.schema === 'string' ? doc.schema : '',
    messageCount: messages.length,
  }
}

function invalidHistory() {
  return {
    status: 'error',
    messages: [],
    reason: 'История не подтверждена: сообщения не прошли проверку',
    error: { code: 'NOT_VERIFIED', message: 'История не подтверждена' },
    truncated: false,
    source: '',
    messageCount: 0,
  }
}

function aggregate(section, result, pick, { unsupportedAsStatus = false } = {}) {
  if (!result) return { status: 'error', items: [], error: { code: 'UNKNOWN', message: 'Нет ответа' } }
  if (result.ok) {
    let items = []
    try { items = pick(result.data) } catch { items = [] }
    if (!Array.isArray(items)) items = []
    if (unsupportedAsStatus && result.data?.supported === false) {
      return {
        status: 'unsupported',
        items: [],
        data: result.data,
        error: null,
        reason: result.data?.reason ?? 'Возможность не поддерживается',
      }
    }
    return { status: items.length ? 'ready' : 'empty', items, data: result.data, error: null }
  }
  const status = failureStatus(result)
  return { status: status === 'auth' ? 'denied' : status, items: [], error: mapError(result) }
}

function normalizeEngineItems(items) {
  const entries = []
  const seen = new Set()
  for (const engine of Array.isArray(items) ? items : []) {
    if (!engine || typeof engine !== 'object') continue
    const env = engine.environment_id
    const engineId = engine.engine_id
    const install = engine.installation_id
    if (![env, engineId, install].every(value => typeof value === 'string' && ID.test(value))) continue
    const capabilities = Array.isArray(engine.capabilities) ? engine.capabilities : []
    for (const rawSession of Array.isArray(engine.sessions) ? engine.sessions : []) {
      const ref = normalizeSessionRef(rawSession)
      if (!ref) continue
      // The engine wrapper is authoritative for the installation; never let a
      // mismatched nested ref masquerade as another environment/installation.
      if (ref.installation.environment_id !== env || ref.installation.engine_id !== engineId || ref.installation.installation_id !== install) continue
      const key = sessionKey(ref)
      if (seen.has(key)) continue
      seen.add(key)
      entries.push({
        key,
        ref,
        environment_id: env,
        engine_id: engineId,
        installation_id: install,
        capabilities,
        nativeLive: engine.native_live ?? 'NOT_VERIFIED',
        source: 'engines',
        registry: null,
        task: null,
      })
    }
  }
  return entries
}

function mergeRegistry(entries, records) {
  const byIdentity = new Map(entries.map(entry => [identityKey(entry.ref), entry]))
  for (const record of Array.isArray(records) ? records : []) {
    const raw = record?.session ?? record
    const ref = normalizeSessionRef(raw)
    if (!ref) continue
    const hit = byIdentity.get(identityKey(ref))
    if (hit) hit.registry = { state: typeof record?.state === 'string' ? record.state : '', ref }
  }
  return entries
}

function aggregateSessions(perEnvironment, envIds) {
  const items = []
  const errors = []
  let anyReady = false
  let allDenied = envIds.length > 0
  for (const [envId, result] of perEnvironment) {
    if (!result.ok) {
      errors.push({ environment_id: envId, error: mapError(result) })
      continue
    }
    allDenied = false
    anyReady = true
    const list = Array.isArray(result.data?.items) ? result.data.items : []
    for (const item of list) {
      const venue = item?.session?.installation?.environment_id ?? item?.installation?.environment_id
      if (venue !== envId) continue
      items.push(item)
    }
  }
  if (anyReady) return { status: items.length ? 'ready' : 'empty', items, error: null, partialErrors: errors }
  if (envIds.length === 0) return { status: 'empty', items: [], error: null, partialErrors: [] }
  if (allDenied && errors.length === envIds.length) return { status: 'denied', items: [], error: errors[0].error, partialErrors: errors }
  const first = errors[0]?.error ?? { code: 'UNKNOWN', message: 'Сессии недоступны' }
  return { status: first.code === 'UNSUPPORTED' ? 'unsupported' : 'error', items: [], error: first, partialErrors: errors }
}

export async function loadInventory(api, { signal } = {}) {
  const baseResults = await Promise.all([
    api.meta({ signal }),
    api.environments({ signal }),
    api.runtimes({ signal }),
    api.engines({ signal }),
    api.projects({ signal }),
    api.models({ signal }),
    api.capabilities({ signal }),
  ])
  if (signal?.aborted) return null
  const [metaR, envR, runR, engR, projR, modelsR, capR] = baseResults
  const authRequired = baseResults.some(result => result && !result.ok && result.status === 401)
  const envSection = aggregate('environments', envR, data => data?.items ?? [])
  const envIds = envSection.items
    .map(item => item?.id)
    .filter(id => typeof id === 'string' && ID.test(id))
  const sessionResults = await Promise.all(envIds.map(async envId => [envId, await api.sessions(envId, { signal })]))
  if (signal?.aborted) return null
  const sessionsSection = aggregateSessions(new Map(sessionResults), envIds)
  const metaSection = aggregate('meta', metaR, data => data ? [data] : [])
  const runtimesSection = aggregate('runtimes', runR, data => data ? [data] : [])
  const enginesSection = aggregate('engines', engR, data => data?.items ?? [])
  const projectsSection = aggregate('projects', projR, data => data?.items ?? [])
  const modelsSection = aggregate('models', modelsR, data => data?.items ?? [], { unsupportedAsStatus: true })
  const capabilitiesSection = aggregate('capabilities', capR, data => data ? [data] : [])
  const entries = normalizeEngineItems(enginesSection.items)
  mergeRegistry(entries, sessionsSection.items)
  return {
    authRequired: authRequired || baseResults.some(result => result && !result.ok && result.status === 401),
    meta: metaSection.status === 'ready' ? metaSection.data : null,
    environments: envSection.items,
    runtimes: runtimesSection.status === 'ready' ? runtimesSection.data : null,
    capabilities: capabilitiesSection.status === 'ready' ? capabilitiesSection.data : null,
    models: modelsSection.data ?? null,
    engines: enginesSection.items,
    projects: projectsSection.items,
    sessions: sessionsSection.items,
    entries,
    sections: {
      meta: metaSection,
      environments: envSection,
      runtimes: runtimesSection,
      engines: enginesSection,
      projects: projectsSection,
      models: modelsSection,
      capabilities: capabilitiesSection,
      sessions: sessionsSection,
    },
  }
}

export function findEntry(inventory, ref) {
  const key = sessionKey(ref)
  if (!key) return null
  return inventory.entries.find(entry => entry.key === key) ?? null
}

export function capabilityFor(entry, name) {
  if (!entry || !Array.isArray(entry.capabilities)) {
    return { supported: false, known: false, reason: 'Возможность не подтверждена API' }
  }
  const capability = entry.capabilities.find(item => item && item.name === name)
  if (!capability) return { supported: false, known: false, reason: `Адаптер не заявил ${name}` }
  return {
    supported: capability.supported === true,
    known: true,
    reason: capability.supported === true ? '' : (capability.reason || `Адаптер не поддерживает ${name}`),
  }
}

export function canSendTask(state, entry) {
  if (!state.selectedRef || !state.selectedKey) return { allowed: false, reason: 'Сессия не выбрана' }
  if (state.submitting) return { allowed: false, reason: 'Запрос уже отправляется' }
  const knownDenied = state.knownDenied[state.selectedKey]
  if (knownDenied) return { allowed: false, reason: knownDenied }
  const unsupported = state.knownUnsupported[state.selectedKey]
  if (unsupported) return { allowed: false, reason: unsupported }
  const send = capabilityFor(entry, 'session.send')
  if (!send.supported) return { allowed: false, reason: send.reason }
  const blocked = state.blockedRequests[state.selectedKey]
  if (blocked) return { allowed: false, reason: `Исход запроса неизвестен, повтор не выполняется: ${blocked.reason}` }
  if (!state.draft.trim()) return { allowed: false, reason: 'Введите текст запроса' }
  return { allowed: true, reason: '', permissionNote: 'Разрешение session.send проверит Core на сервере' }
}

export function searchableText(entry) {
  const ref = entry.ref
  return [
    ref.native_session_id,
    ref.project_id ?? '',
    entry.engine_id,
    entry.installation_id,
    entry.environment_id,
    entry.registry?.state ?? '',
  ].join(' ').toLowerCase()
}

export function groupSessions(state, inventory) {
  const query = state.search.trim().toLowerCase()
  const entries = (inventory.entries || []).filter(entry => !query || searchableText(entry).includes(query))
  const activeKeys = new Map()
  if (state.selectedKey) activeKeys.set(state.selectedKey, 'selected')
  for (const task of state.tasks || []) {
    const key = sessionKey(task?.task?.session_ref)
    if (key && !activeKeys.has(key)) activeKeys.set(key, `task:${task.state}`)
  }
  if (state.observer.status === 'attached' && state.selectedKey) activeKeys.set(state.selectedKey, 'observer')
  const active = []
  const rest = []
  for (const entry of entries) {
    if (activeKeys.has(entry.key)) {
      active.push({ ...entry, workState: activeKeys.get(entry.key) })
    } else {
      rest.push(entry)
    }
  }
  const sortedActive = active.sort((left, right) => {
    if (left.key === state.selectedKey) return -1
    if (right.key === state.selectedKey) return 1
    return left.key.localeCompare(right.key)
  })
  const groups = new Map()
  for (const entry of rest) {
    const project = entry.ref.project_id || '(без проекта)'
    if (!groups.has(project)) groups.set(project, [])
    groups.get(project).push(entry)
  }
  const workspaces = [...groups.entries()]
    .sort(([left], [right]) => left.localeCompare(right))
    .map(([project, sessions]) => ({ project, sessions: sessions.sort((a, b) => a.key.localeCompare(b.key)) }))
  return { active: sortedActive, workspaces }
}

export function redactUiText(value, max = 400) {
  if (typeof value !== 'string') return ''
  const cleaned = value.replace(/[\u0000-\u001f\u007f]+/g, ' ').trim()
  return cleaned.length > max ? `${cleaned.slice(0, max - 3)}...` : cleaned
}
