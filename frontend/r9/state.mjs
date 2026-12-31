// R9 state, exact SessionRef identity, inventory and history loading.
// No browser storage, no URL parsing and no token handling live here.

// Core's SessionRef accepts non-empty opaque strings (only whitespace-only is
// rejected). In particular project_id is a native project path (POSIX/Windows,
// spaces, Unicode) and must never be forced through a path/token regex or URL.
const MAX_HISTORY_MESSAGES = 64
const MAX_MESSAGE_CHARS = 8192
const MAX_HISTORY_CHARS = 70000

export const UNRESOLVED_REQUEST_STATUSES = new Set([
  'pending', 'ambiguous', 'unknown', 'disconnected', 'conflict', 'foreign',
])

export function nonEmptyOpaqueId(value) {
  return typeof value === 'string' && value.trim() !== ''
}

export function normalizeSessionRef(input) {
  if (!input || typeof input !== 'object' || Array.isArray(input)) return null
  const installation = input.installation
  if (!installation || typeof installation !== 'object' || Array.isArray(installation)) return null
  const environment_id = installation.environment_id
  const engine_id = installation.engine_id
  const installation_id = installation.installation_id
  const native_session_id = input.native_session_id
  const rawProject = input.project_id
  for (const value of [environment_id, engine_id, installation_id, native_session_id]) {
    if (!nonEmptyOpaqueId(value)) return null
  }
  if (rawProject !== undefined && rawProject !== null && !nonEmptyOpaqueId(rawProject)) return null
  return {
    installation: { environment_id, engine_id, installation_id },
    native_session_id,
    ...(rawProject === undefined || rawProject === null ? {} : { project_id: rawProject }),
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

// Stable synthetic digest so in-memory ambiguity records never need to keep
// the prompt text itself. It is not used as a security boundary.
function digestText(text) {
  let h1 = 0x811c9dc5
  let h2 = 0x9e3779b1
  let h3 = 0x85ebca6b
  let h4 = 0xc2b2ae35
  for (let index = 0; index < text.length; index += 1) {
    const code = text.charCodeAt(index)
    h1 = Math.imul(h1 ^ code, 0x01000193)
    h2 = Math.imul(h2 ^ code, 0x85ebca6b)
    h3 = Math.imul(h3 ^ code, 0xc2b2ae35)
    h4 = Math.imul(h4 ^ code, 0x27d4eb2f)
  }
  const hex = value => (value >>> 0).toString(16).padStart(8, '0')
  return `${hex(h1)}${hex(h2)}${hex(h3)}${hex(h4)}:${text.length}`
}

// Logical request identity = exact full SessionRef + exact prompt text. The
// map key is a digest; no plaintext is retained after logout scrubbing.
export function logicalRequestKey(ref, text) {
  const key = sessionKey(ref)
  if (!key || typeof text !== 'string') return ''
  return `${key}\n${digestText(text)}`
}

export function isUnresolvedRequest(record) {
  return Boolean(record && UNRESOLVED_REQUEST_STATUSES.has(record.status))
}

export function requestRecord(state, ref, text) {
  const logical = logicalRequestKey(ref, text)
  if (!logical) return null
  return state.logicalRequests?.[logical] ?? null
}

export function blockerForDraft(state, ref, text) {
  const record = requestRecord(state, ref, text)
  if (isUnresolvedRequest(record)) return record
  const key = sessionKey(ref)
  const legacy = key ? state.blockedRequests?.[key] : null
  // Compatibility projection only: synced records carry no plaintext, so only
  // an explicitly matching legacy record can block its own exact payload.
  if (legacy && typeof legacy.text === 'string' && legacy.text === text) return legacy
  return null
}

export function syncBlockedRequests(state) {
  const map = {}
  for (const record of Object.values(state.logicalRequests ?? {})) {
    if (!isUnresolvedRequest(record)) continue
    const previous = map[record.sessionKey]
    if (!previous || (record.updatedSeq ?? 0) > (previous.updatedSeq ?? 0)) {
      map[record.sessionKey] = {
        requestId: record.requestId,
        reason: record.reason || 'исход запроса не подтверждён',
        status: record.status,
        updatedSeq: record.updatedSeq ?? 0,
      }
    }
  }
  state.blockedRequests = map
}

// Logout clears the private UI, but an unresolved request may still have
// reached Core. Keep only non-plaintext identity metadata so fail-close and
// exact-identity reconciliation survive deliberately.
export function scrubLogicalRequests(records) {
  const kept = {}
  for (const [logical, record] of Object.entries(records ?? {})) {
    if (!isUnresolvedRequest(record) || !record.sessionKey || !record.requestId || !record.ref) continue
    kept[logical] = {
      requestId: record.requestId,
      sessionKey: record.sessionKey,
      ref: normalizeSessionRef(record.ref),
      status: 'unknown',
      reason: 'Исход запроса не подтверждён; требуется сверка с Core',
      taskId: record.taskId ?? null,
      task: null,
      updatedSeq: record.updatedSeq ?? 0,
    }
  }
  return kept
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
    authEpoch: 0,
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
    // Per-logical-request ambiguity, independent of current selection.
    logicalRequests: {},
    inFlightRequests: {},
    sessionSubmits: {},
    requestSeq: 0,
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
  state.lastSubmit = state.sessionSubmits?.[key] ?? null
  state.submitting = Boolean(state.inFlightRequests?.[key])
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

export function applyHistoryResult(state, ref, epoch, result, authEpoch) {
  if (authEpoch !== undefined && state.authEpoch !== authEpoch) return false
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
    if (![env, engineId, install].every(nonEmptyOpaqueId)) continue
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
    .filter(nonEmptyOpaqueId)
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
  if (state.submitting || state.inFlightRequests?.[state.selectedKey]) {
    return { allowed: false, reason: 'Запрос уже отправляется' }
  }
  const knownDenied = state.knownDenied[state.selectedKey]
  if (knownDenied) return { allowed: false, reason: knownDenied }
  const unsupported = state.knownUnsupported[state.selectedKey]
  if (unsupported) return { allowed: false, reason: unsupported }
  const send = capabilityFor(entry, 'session.send')
  if (!send.supported) return { allowed: false, reason: send.reason }
  const text = state.draft.trim()
  const blocker = blockerForDraft(state, state.selectedRef, text)
  if (blocker) {
    return { allowed: false, reason: `Исход запроса неизвестен, повтор не выполняется: ${blocker.reason || 'подтверждения нет'}` }
  }
  if (!text) return { allowed: false, reason: 'Введите текст запроса' }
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
