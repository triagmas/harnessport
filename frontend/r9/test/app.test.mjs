import test from 'node:test'
import assert from 'node:assert/strict'
import { createApp } from '../app.mjs'
import { sessionKey, logicalRequestKey } from '../state.mjs'

class FakeText {
  constructor(text) { this.textContent = String(text) }
}

class FakeNode {
  constructor(doc, tag) {
    this.ownerDocument = doc
    this.tagName = String(tag).toUpperCase()
    this.children = []
    this.parentNode = null
    this.attrs = {}
    this.dataset = {}
    this.className = ''
    this.listeners = new Map()
    this.value = ''
    this.disabled = false
    this.hidden = false
    this.title = ''
    this.placeholder = ''
    this.type = ''
    this.rows = 0
    this.id = ''
  }
  get firstChild() { return this.children[0] ?? null }
  append(...nodes) {
    for (const node of nodes) {
      if (node === null || node === undefined) continue
      const child = node instanceof FakeNode || node instanceof FakeText ? node : new FakeText(node)
      child.parentNode = this
      this.children.push(child)
    }
  }
  removeChild(child) {
    const index = this.children.indexOf(child)
    if (index >= 0) {
      this.children.splice(index, 1)
      child.parentNode = null
    }
    return child
  }
  set textContent(value) {
    this.children = []
    if (value !== '' && value !== null && value !== undefined) this.append(new FakeText(value))
  }
  get textContent() {
    return this.children.map(child => child.textContent ?? '').join('')
  }
  setAttribute(name, value) {
    this.attrs[name] = String(value)
    if (name === 'id') this.id = String(value)
  }
  removeAttribute(name) { delete this.attrs[name] }
  getAttribute(name) { return this.attrs[name] ?? null }
  addEventListener(type, handler) {
    if (!this.listeners.has(type)) this.listeners.set(type, [])
    this.listeners.get(type).push(handler)
  }
  dispatch(type, event = {}) {
    const ev = {
      defaultPrevented: false,
      preventDefault() { this.defaultPrevented = true },
      stopPropagation() {},
      ...event,
    }
    for (const handler of this.listeners.get(type) ?? []) handler(ev)
    return ev
  }
  focus() { this.ownerDocument.activeElement = this }
  closest() { return null }
}

class FakeDocument {
  constructor() {
    this.activeElement = null
    this.nodes = new Map()
    this.app = new FakeNode(this, 'div')
    this.app.setAttribute('id', 'app')
    this.nodes.set('app', this.app)
  }
  createElement(tag) { return new FakeNode(this, tag) }
  createElementNS(_ns, tag) { return new FakeNode(this, tag) }
  getElementById(id) { return this.nodes.get(id) ?? null }
}

class FakeWin {
  constructor(width) {
    this.width = width
    this.listeners = new Map()
    this.location = { origin: 'http://127.0.0.1:9999' }
    this.innerWidth = width
    this.navigator = { clipboard: { writeText: async () => {} } }
  }
  addEventListener(type, handler) {
    if (!this.listeners.has(type)) this.listeners.set(type, [])
    this.listeners.get(type).push(handler)
  }
  removeEventListener(type, handler) {
    const list = this.listeners.get(type) ?? []
    const index = list.indexOf(handler)
    if (index >= 0) list.splice(index, 1)
  }
  dispatch(type, event = {}) {
    const ev = {
      defaultPrevented: false,
      preventDefault() { this.defaultPrevented = true },
      stopPropagation() {},
      ...event,
    }
    for (const handler of [...(this.listeners.get(type) ?? [])]) handler(ev)
    return ev
  }
  matchMedia(query) {
    const match = /max-width:\s*(\d+)px/.exec(query)
    const limit = match ? Number(match[1]) : 0
    return { matches: this.width <= limit, addEventListener() {}, removeEventListener() {} }
  }
}

const refA = {
  installation: { environment_id: 'env-a', engine_id: 'dsh', installation_id: 'inst-a' },
  native_session_id: 'native-a',
  project_id: '/home/test/Проект one',
}
const refB = {
  installation: { environment_id: 'env-a', engine_id: 'dsh', installation_id: 'inst-b' },
  native_session_id: 'native-b',
  project_id: '/home/test/Проект two',
}

function makeResponse(status, body) {
  const text = typeof body === 'string' ? body : JSON.stringify(body ?? null)
  return {
    status,
    ok: status >= 200 && status < 300,
    type: 'basic',
    text: async () => text,
  }
}

function taskRecord(ref, requestId, state = 'completed', taskId = `task-${requestId}`) {
  return {
    task: { task_id: taskId, request_id: requestId, session_ref: ref },
    state,
    result: state === 'completed' ? { accepted: true, requestId } : null,
    error_code: null,
    error_message: null,
    cancel_requested: false,
    created_at: '2026-12-31T00:00:00Z',
    updated_at: '2026-12-31T00:00:00Z',
  }
}

function historyDoc(ref, messages = []) {
  return {
    schema: 'harnessport.history.v1',
    session_ref: ref,
    source: 'fixture',
    messages,
    message_count: messages.length,
    truncated: false,
    persisted: false,
    native: 'NOT_VERIFIED',
  }
}

function deferred() {
  let resolve
  let reject
  const promise = new Promise((res, rej) => { resolve = res; reject = rej })
  return { promise, resolve, reject }
}

function abortable(signal) {
  return new Promise((_, reject) => {
    if (signal?.aborted) reject(Object.assign(new Error('aborted'), { name: 'AbortError' }))
    else signal?.addEventListener('abort', () => reject(Object.assign(new Error('aborted'), { name: 'AbortError' })), { once: true })
  })
}

const tick = (ms = 0) => new Promise(resolve => setTimeout(resolve, ms))

async function waitFor(check, label = 'condition', timeoutMs = 1500) {
  const started = Date.now()
  while (Date.now() - started < timeoutMs) {
    if (check()) return
    await tick(1)
  }
  throw new Error(`timeout waiting for ${label}`)
}

function createHarness({ width = 1200 } = {}) {
  const doc = new FakeDocument()
  globalThis.document = doc
  const win = new FakeWin(width)
  const routes = new Map()
  const calls = []

  const fetchImpl = async (url, init = {}) => {
    const parsed = new URL(url, 'http://127.0.0.1:9999')
    const method = init.method ?? 'GET'
    const body = init.body ? JSON.parse(init.body) : undefined
    const call = {
      url: parsed.pathname,
      search: parsed.search,
      params: parsed.searchParams,
      method,
      body,
      signal: init.signal,
      headers: init.headers ?? {},
    }
    calls.push(call)
    const key = `${method} ${parsed.pathname}`
    const handler = routes.get(key)
    if (!handler) throw new Error(`unrouted ${key}`)
    const out = await handler(call)
    if (out && out.__response) return out.__response
    return makeResponse(out?.status ?? 200, out?.text ?? out?.body ?? null)
  }

  routes.set('GET /v1/r7', () => ({ body: { protocolVersion: '1', nativeLive: 'NOT_VERIFIED', controller: 'UNSUPPORTED', bridge: 'NOT_INSTALLED' } }))
  routes.set('GET /v1/environments', () => ({ body: { items: [{ id: 'env-a', host_os: 'linux', kind: 'native', locator: 'fixture://a', state: 'online' }] } }))
  routes.set('GET /v1/runtimes', () => ({ body: { runtimes: [], containers: [], origin: 'external', control: 'observe' } }))
  routes.set('GET /v1/engines', () => ({
    body: {
      items: [
        { environment_id: 'env-a', engine_id: 'dsh', installation_id: 'inst-a', capabilities: [{ name: 'session.send', supported: true }, { name: 'session.read', supported: true }], sessions: [refA], native_live: 'NOT_VERIFIED' },
        { environment_id: 'env-a', engine_id: 'dsh', installation_id: 'inst-b', capabilities: [{ name: 'session.send', supported: true }, { name: 'session.read', supported: true }], sessions: [refB], native_live: 'NOT_VERIFIED' },
      ],
      source: 'adapter-detect-listSessions',
    },
  }))
  routes.set('GET /v1/projects', () => ({ body: { items: [{ id: 'proj-a' }, { id: 'proj-b' }] } }))
  routes.set('GET /v1/models', () => ({ body: { supported: false, items: [], reason: 'no verified model discovery', status: 'NOT_VERIFIED' } }))
  routes.set('GET /v1/capabilities', () => ({ body: { items: [], r8b: {} } }))
  routes.set('GET /v1/sessions', (call) => ({
    body: { items: [{ session: refA, state: 'discovered' }, { session: refB, state: 'discovered' }] },
  }))
  routes.set('POST /v1/sessions/history', (call) => ({ body: historyDoc(call.body.session_ref, []) }))
  routes.set('POST /v1/sessions/attach', (call) => ({ body: { attachment_id: 'http-att-1', session_ref: call.body.session_ref, mode: 'observe', native: 'NOT_VERIFIED' } }))
  routes.set('POST /v1/sessions/http-att-1/poll', () => ({ body: { events: [], closed: false } }))
  routes.set('POST /v1/sessions/http-att-1/detach', () => ({ body: { detached: true } }))
  routes.set('GET /v1/tasks', () => ({ body: { items: [] } }))
  routes.set('POST /v1/tasks', (call) => ({ status: 202, body: taskRecord(call.body.session_ref, call.body.request_id, 'completed') }))
  routes.set('GET /v1/approvals', () => ({ body: { items: [] } }))
  routes.set('GET /v1/questions', () => ({ body: { items: [] } }))
  routes.set('GET /v1/events', () => ({ text: 'event: cursor\ndata: {"cursor":0}\n\n' }))

  const app = createApp({ doc, win, fetchImpl })
  const postCalls = () => calls.filter(call => call.method === 'POST' && call.url === '/v1/tasks')
  const getTasksCalls = () => calls.filter(call => call.method === 'GET' && call.url === '/v1/tasks')
  return { app, doc, win, routes, calls, postCalls, getTasksCalls }
}

async function loginReady(harness, token = 'synthetic-token-1234567890') {
  harness.app.refs.loginToken.value = token
  harness.app.refs.loginForm.dispatch('submit')
  await waitFor(() => harness.app.state.phase === 'ready' && harness.app.state.selectedKey === sessionKey(refA), 'login ready A')
  await waitFor(() => harness.app.state.history.status === 'ready', 'history ready')
}

function typeTask(harness, text) {
  harness.app.refs.composerInput.value = text
  harness.app.refs.composerInput.dispatch('input')
  assert.equal(harness.app.state.draft, text)
}

test('double click renders pending, sends once with one request ID and never aborts the first dispatch', async () => {
  const harness = createHarness()
  const { app } = harness
  await loginReady(harness)
  const pending = deferred()
  let postSignal = null
  harness.routes.set('POST /v1/tasks', (call) => {
    postSignal = call.signal
    return pending.promise
  })
  typeTask(harness, 'hello')
  const first = app.submit()
  const second = app.submit()
  assert.equal(harness.postCalls().length, 1)
  assert.equal(app.state.submitting, true)
  assert.equal(app.refs.sendButton.disabled, true)
  assert.match(app.refs.permissionPill.textContent, /Отправка/)
  assert.equal((await second).kind, 'busy')
  assert.equal(harness.postCalls().length, 1)
  assert.equal(postSignal.aborted, false)
  const payload = harness.postCalls()[0].body
  assert.equal(payload.text, 'hello')
  const requestId = payload.request_id
  assert.equal(app.state.requestId, requestId)
  pending.resolve({ status: 202, body: taskRecord(refA, requestId, 'accepted') })
  const result = await first
  assert.equal(result.kind, 'pending')
  assert.equal(result.requestId, requestId)
  assert.equal(harness.postCalls().length, 1)
  assert.equal(postSignal.aborted, false)
  assert.equal(app.state.submitting, false)
  assert.equal(app.state.lastSubmit.status, 'accepted')
  assert.equal(app.state.draft, '')
  typeTask(harness, 'hello')
  assert.equal(app.refs.sendButton.disabled, true)
  assert.match(app.refs.permissionPill.textContent, /Повтор заблокирован/)
  const blocked = await app.submit()
  assert.equal(blocked.kind, 'blocked')
  assert.equal(harness.postCalls().length, 1)
  app.destroy()
})

test('switch while pending keeps exact ambiguity; logout/re-login stays blocked until exact terminal task proof', async () => {
  const harness = createHarness()
  const { app } = harness
  await loginReady(harness)
  const firstCall = deferred()
  let firstRequestId = ''
  harness.routes.set('POST /v1/tasks', (call) => {
    if (!firstRequestId) {
      firstRequestId = call.body.request_id
      return abortable(call.signal)
    }
    return { status: 202, body: taskRecord(call.body.session_ref, call.body.request_id, 'completed') }
  })
  typeTask(harness, 'same')
  const pA = app.submit()
  await waitFor(() => harness.postCalls().length === 1, 'first POST')
  assert.equal(app.state.submitting, true)
  await app.selectAndLoad(refB)
  await tick()
  await pA
  assert.equal(app.state.selectedKey, sessionKey(refB))
  assert.equal(harness.postCalls().length, 1)
  const unresolved = Object.values(app.state.logicalRequests).find(record => record.sessionKey === sessionKey(refA))
  assert.equal(unresolved?.requestId, firstRequestId)
  assert.equal(unresolved?.status, 'unknown')

  await app.selectAndLoad(refA)
  typeTask(harness, 'same')
  assert.equal(app.refs.sendButton.disabled, true)
  const blocked = await app.submit()
  assert.equal(blocked.kind, 'blocked')
  assert.equal(harness.postCalls().length, 1)

  typeTask(harness, 'genuinely different')
  const other = await app.submit()
  assert.equal(other.ok, true)
  assert.equal(harness.postCalls().length, 2)
  assert.equal(harness.postCalls()[1].body.text, 'genuinely different')
  assert.notEqual(harness.postCalls()[1].body.request_id, firstRequestId)

  // Logout clears private UI and token but keeps only scrubbed fail-close identity.
  const epochBefore = app.state.authEpoch
  app.refs.actions.logout[0].dispatch('click')
  assert.equal(app.api.hasToken(), false)
  assert.equal(app.state.phase, 'login')
  assert.equal(app.state.selectedRef, null)
  assert.equal(app.state.draft, '')
  assert.equal(app.state.tasks.length, 0)
  assert.equal(app.state.history.messages.length, 0)
  assert.equal(app.state.lastSubmit, null)
  assert.ok(app.state.authEpoch > epochBefore)
  const scrubbed = Object.values(app.state.logicalRequests).find(record => record.sessionKey === sessionKey(refA))
  assert.equal(scrubbed.requestId, firstRequestId)
  assert.equal(scrubbed.status, 'unknown')
  assert.equal('text' in scrubbed, false)
  assert.equal('prompt' in scrubbed, false)
  assert.equal(app.state.blockedRequests[sessionKey(refA)].requestId, firstRequestId)

  // Re-login the same exact session: without task proof the same payload stays blocked.
  await loginReady(harness, 'synthetic-token-after-relogin')
  assert.equal(app.api.hasToken(), true)
  typeTask(harness, 'same')
  const stillBlocked = await app.submit()
  assert.equal(stillBlocked.kind, 'blocked')
  assert.equal(harness.postCalls().length, 2)

  // Exact terminal Core task proof reconciles the unresolved logical request.
  harness.routes.set('GET /v1/tasks', () => ({
    body: { items: [taskRecord(refA, firstRequestId, 'completed', 'task-proof')] },
  }))
  await app.loadTasksForCurrent()
  assert.equal(app.state.blockedRequests[sessionKey(refA)], undefined)
  assert.equal(app.state.tasks[0].task.task_id, 'task-proof')
  typeTask(harness, 'same')
  const afterProof = await app.submit()
  assert.equal(afterProof.ok, true)
  assert.equal(harness.postCalls().length, 3)
  assert.notEqual(harness.postCalls()[2].body.request_id, firstRequestId)
  app.destroy()
})

test('late history, tasks and old 401 after logout/re-login never rehydrate UI or clear the new token', async () => {
  const harness = createHarness()
  const { app } = harness
  let historyCalls = 0
  let tasksCallCount = 0
  let approvalsCalls = 0
  const oldHistory = deferred()
  const oldTasks = deferred()
  const oldApprovals = deferred()
  harness.routes.set('POST /v1/sessions/history', (call) => {
    historyCalls += 1
    if (historyCalls === 1) return oldHistory.promise.then(body => ({ body }))
    return { body: historyDoc(call.body.session_ref, [{ message_id: 'new', role: 'user', text: 'new safe' }]) }
  })
  harness.routes.set('GET /v1/tasks', () => {
    tasksCallCount += 1
    if (tasksCallCount === 1) return oldTasks.promise.then(body => ({ body }))
    return { body: { items: [] } }
  })
  harness.routes.set('GET /v1/approvals', (call) => {
    approvalsCalls += 1
    if (approvalsCalls === 1) return oldApprovals.promise.then(body => ({ body, status: body?.__status }))
    return { body: { items: [] } }
  })

  app.refs.loginToken.value = 'synthetic-token-first'
  app.refs.loginForm.dispatch('submit')
  await waitFor(() => app.state.phase === 'ready' && app.state.selectedKey === sessionKey(refA), 'first ready')
  await waitFor(() => historyCalls === 1 && tasksCallCount === 1, 'old pending calls')
  const oldApprovalsRequest = app.loadApprovalsForCurrent()
  await waitFor(() => approvalsCalls === 1, 'old approvals call')
  app.refs.actions.logout[0].dispatch('click')
  assert.equal(app.state.phase, 'login')

  // New login starts a new auth generation and gets fresh data.
  app.refs.loginToken.value = 'synthetic-token-second'
  app.refs.loginForm.dispatch('submit')
  await waitFor(() => app.state.phase === 'ready' && app.state.selectedKey === sessionKey(refA), 'second ready')
  await waitFor(() => app.state.history.status === 'ready' && app.state.history.messages?.[0]?.text === 'new safe', 'new history')

  // Old history/tasks with HTTP 200 from the first login are stale.
  oldHistory.resolve(historyDoc(refA, [{ message_id: 'old', role: 'user', text: 'old secret' }]))
  oldTasks.resolve({ items: [taskRecord(refA, 'req-old', 'completed', 'task-old')] })
  oldApprovals.resolve({ __status: 401, code: 'NOT_AUTHENTICATED', message: 'old token rejected' })
  await tick(10)
  await oldApprovalsRequest
  assert.equal(app.api.hasToken(), true)
  assert.equal(app.state.phase, 'ready')
  assert.equal(app.state.loginError, '')
  assert.equal(app.state.history.messages.length, 1)
  assert.equal(app.state.history.messages[0].text, 'new safe')
  assert.equal(app.state.history.messages.some(message => message.text === 'old secret'), false)
  assert.equal(app.state.tasks.length, 0)
  assert.equal(app.state.approvals.items.length, 0)

  await app.loadApprovalsForCurrent()
  assert.equal(app.state.approvals.items.length, 0)
  assert.equal(app.api.hasToken(), true)
  app.destroy()
})

test('stale inventory from an older login cannot replace newer inventory after re-login', async () => {
  const harness = createHarness()
  const { app } = harness
  let envCalls = 0
  const oldEnvironments = deferred()
  harness.routes.set('GET /v1/environments', () => {
    envCalls += 1
    if (envCalls === 1) {
      return oldEnvironments.promise.then(body => ({ body }))
    }
    return { body: { items: [{ id: 'env-a', host_os: 'linux', kind: 'native', locator: 'fixture://a', state: 'online' }] } }
  })
  app.refs.loginToken.value = 'synthetic-token-old-inventory'
  app.refs.loginForm.dispatch('submit')
  await waitFor(() => envCalls === 1, 'old inventory call')
  app.refs.actions.logout[0].dispatch('click')
  assert.equal(app.state.phase, 'login')

  await loginReady(harness, 'synthetic-token-new-inventory')
  const entriesBefore = app.state.inventory.entries.length
  assert.equal(entriesBefore, 2)
  oldEnvironments.resolve({ items: [{ id: 'env-stale', host_os: 'linux', kind: 'native', locator: 'fixture://stale', state: 'online' }] })
  await tick(10)
  assert.equal(app.state.phase, 'ready')
  assert.ok(app.state.inventory.environments.every(item => item.id !== 'env-stale'))
  assert.equal(app.state.inventory.entries.length, entriesBefore)
  app.destroy()
})

test('observer poll from before logout is aborted and cannot overwrite a newer attach after re-login', async () => {
  const harness = createHarness()
  const { app } = harness
  let attachCalls = 0
  let pollCalls = 0
  const oldPoll = deferred()
  let oldPollSignal = null
  harness.routes.set('POST /v1/sessions/attach', (call) => {
    attachCalls += 1
    return { body: { attachment_id: attachCalls === 1 ? 'http-att-old' : 'http-att-new', session_ref: call.body.session_ref, mode: 'observe' } }
  })
  harness.routes.set('POST /v1/sessions/http-att-old/poll', (call) => {
    pollCalls += 1
    oldPollSignal = call.signal
    return oldPoll.promise
  })
  harness.routes.set('POST /v1/sessions/http-att-new/poll', () => ({ body: { events: [], closed: false } }))
  harness.routes.set('POST /v1/sessions/http-att-old/detach', () => ({ body: { detached: true } }))
  harness.routes.set('POST /v1/sessions/http-att-new/detach', () => ({ body: { detached: true } }))

  await loginReady(harness)
  const firstAttach = app.handlers.observerAttach()
  await waitFor(() => pollCalls === 1, 'old poll call')
  assert.equal(app.observer.current?.attachmentId, 'http-att-old')
  app.refs.actions.logout[0].dispatch('click')
  assert.equal(app.observer.current, null)
  assert.equal(oldPollSignal.aborted, true)
  const logoutDetaches = harness.calls.filter(call => call.url.endsWith('/detach'))
  assert.equal(logoutDetaches.length, 1)
  assert.equal(logoutDetaches[0].url, '/v1/sessions/http-att-old/detach')
  assert.equal(logoutDetaches[0].method, 'POST')
  assert.equal(logoutDetaches[0].headers.Authorization, 'Bearer synthetic-token-1234567890')

  await loginReady(harness, 'synthetic-token-new-observer')
  await app.handlers.observerAttach()
  await waitFor(() => app.observer.current?.attachmentId === 'http-att-new', 'new attach')
  oldPoll.resolve({ body: { events: [{ session_ref: refA, kind: 'message', summary: 'old-secret' }], closed: false } })
  await firstAttach
  await tick(10)
  assert.equal(app.observer.current?.attachmentId, 'http-att-new')
  assert.equal(app.state.observer.attachmentId, 'http-att-new')
  assert.equal(JSON.stringify(app.state.observer.events).includes('old-secret'), false)
  app.destroy()
})

test('inspector focus management and modal semantics adapt to narrow and desktop screens', async () => {
  // Narrow/mobile: dialog + aria-modal, focus goes to inspector, Tab is trapped, Escape restores trigger.
  const mobile = createHarness({ width: 420 })
  await loginReady(mobile)
  const { app: m } = mobile
  m.refs.headerInspectorButton.dispatch('click')
  assert.equal(m.state.inspectorOpen, true)
  assert.equal(m.refs.inspector.hidden, false)
  assert.equal(m.refs.inspector.getAttribute('role'), 'dialog')
  assert.equal(m.refs.inspector.getAttribute('aria-modal'), 'true')
  assert.equal(mobile.doc.activeElement, m.refs.inspectorClose)
  const focusables = []
  const collect = (node) => {
    if (!node) return
    if (node.hidden) return
    if (['BUTTON', 'INPUT', 'TEXTAREA', 'SELECT', 'A'].includes(node.tagName) && !node.disabled) focusables.push(node)
    for (const child of node.children ?? []) collect(child)
  }
  collect(m.refs.inspector)
  assert.ok(focusables.length > 2)
  mobile.doc.activeElement = focusables[focusables.length - 1]
  const tabEvent = mobile.win.dispatch('keydown', { key: 'Tab' })
  assert.equal(tabEvent.defaultPrevented, true)
  assert.equal(mobile.doc.activeElement, focusables[0])
  mobile.doc.activeElement = focusables[0]
  const shiftTab = mobile.win.dispatch('keydown', { key: 'Tab', shiftKey: true })
  assert.equal(shiftTab.defaultPrevented, true)
  assert.equal(mobile.doc.activeElement, focusables[focusables.length - 1])
  const escape = mobile.win.dispatch('keydown', { key: 'Escape' })
  assert.equal(escape.defaultPrevented, true)
  assert.equal(m.state.inspectorOpen, false)
  assert.equal(m.refs.inspector.hidden, true)
  assert.equal(m.refs.inspector.getAttribute('role'), null)
  assert.equal(m.refs.inspector.getAttribute('aria-modal'), null)
  assert.equal(mobile.doc.activeElement, m.refs.headerInspectorButton)
  m.destroy()

  // Desktop: in-flow inspector is not a modal and Tab is not trapped; close restores trigger.
  const desktop = createHarness({ width: 1454 })
  await loginReady(desktop)
  const { app: d } = desktop
  d.refs.headerInspectorButton.dispatch('click')
  assert.equal(d.state.inspectorOpen, true)
  assert.equal(d.refs.inspector.getAttribute('role'), null)
  assert.equal(d.refs.inspector.getAttribute('aria-modal'), null)
  assert.equal(desktop.doc.activeElement, d.refs.inspectorClose)
  const desktopTab = desktop.win.dispatch('keydown', { key: 'Tab' })
  assert.notEqual(desktopTab.defaultPrevented, true)
  d.refs.inspectorClose.dispatch('click')
  assert.equal(d.state.inspectorOpen, false)
  assert.equal(desktop.doc.activeElement, d.refs.headerInspectorButton)
  d.destroy()
})

test('current bare 403 after possible dispatch blocks same payload across logout/relogin, allows different payload, and reconciles only on exact terminal proof', async () => {
  const harness = createHarness()
  const { app } = harness
  await loginReady(harness)
  const requestIds = []
  harness.routes.set('POST /v1/tasks', (call) => {
    requestIds.push(call.body.request_id)
    if (requestIds.length === 1) {
      return { status: 403, body: { code: 'PERMISSION_REQUIRED', message: 'synthetic permission expired after dispatch' } }
    }
    return { status: 202, body: taskRecord(call.body.session_ref, call.body.request_id, 'completed') }
  })
  typeTask(harness, 'same')
  const first = await app.submit()
  assert.equal(first.kind, 'denied')
  assert.equal(harness.postCalls().length, 1)
  assert.equal(app.refs.composerInput.disabled, false, 'bare 403 must not lock the composer session-wide')
  assert.equal(app.refs.sendButton.disabled, true)
  assert.match(app.refs.permissionPill.textContent, /Повтор заблокирован/)
  assert.match(app.refs.taskStatus.textContent, /Отправка отклонена Core/)

  typeTask(harness, 'different')
  assert.equal(app.refs.sendButton.disabled, false)
  typeTask(harness, 'same')
  assert.equal(app.refs.sendButton.disabled, true)

  app.refs.actions.logout[0].dispatch('click')
  assert.equal(app.api.hasToken(), false)
  assert.equal(app.state.phase, 'login')
  await loginReady(harness, 'synthetic-token-after-403-ambiguity')
  assert.equal(app.api.hasToken(), true)
  typeTask(harness, 'same')
  assert.equal(app.refs.sendButton.disabled, true)
  const blocked = await app.submit()
  assert.equal(blocked.kind, 'blocked')
  assert.equal(harness.postCalls().length, 1)

  typeTask(harness, 'different')
  const diff = await app.submit()
  assert.equal(diff.ok, true)
  assert.equal(harness.postCalls().length, 2)
  assert.equal(harness.postCalls()[1].body.text, 'different')
  assert.notEqual(requestIds[1], requestIds[0])

  // A scoped durable unknown TaskRecord keeps the ambiguous payload blocked.
  harness.routes.set('GET /v1/tasks', () => ({
    body: { items: [taskRecord(refA, requestIds[0], 'unknown', 'task-unknown')] },
  }))
  await app.loadTasksForCurrent()
  assert.equal(app.state.blockedRequests[sessionKey(refA)].requestId, requestIds[0])
  typeTask(harness, 'same')
  assert.equal(app.refs.sendButton.disabled, true)

  // Exact verified terminal TaskRecord is durable proof and reconciles.
  harness.routes.set('GET /v1/tasks', () => ({
    body: { items: [taskRecord(refA, requestIds[0], 'completed', 'task-proof')] },
  }))
  await app.loadTasksForCurrent()
  assert.equal(app.state.blockedRequests[sessionKey(refA)], undefined)
  typeTask(harness, 'same')
  const after = await app.submit()
  assert.equal(after.ok, true)
  assert.equal(harness.postCalls().length, 3)
  assert.notEqual(requestIds[2], requestIds[0])
  app.destroy()
})

test('delayed 403 after switching to B stays ambiguous on A and blocks same payload without logout', async () => {
  const harness = createHarness()
  const { app } = harness
  await loginReady(harness)
  const pending = deferred()
  let firstRequestId = ''
  harness.routes.set('POST /v1/tasks', (call) => {
    firstRequestId = call.body.request_id
    return pending.promise
  })
  typeTask(harness, 'same')
  const pA = app.submit()
  await waitFor(() => harness.postCalls().length === 1, 'first POST pending')
  await app.selectAndLoad(refB)
  pending.resolve({ status: 403, body: { code: 'PERMISSION_REQUIRED', message: 'synthetic late 403' } })
  const result = await pA
  assert.equal(result.kind, 'stale')
  assert.equal(app.state.selectedKey, sessionKey(refB))
  assert.equal(harness.postCalls().length, 1)

  await app.selectAndLoad(refA)
  typeTask(harness, 'same')
  assert.equal(app.refs.sendButton.disabled, true)
  const blocked = await app.submit()
  assert.equal(blocked.kind, 'blocked')
  assert.equal(harness.postCalls().length, 1)
  typeTask(harness, 'different')
  assert.equal(app.refs.sendButton.disabled, false)
  assert.equal(requestIdsIn(app).includes(firstRequestId), true)
  app.destroy()
})

test('explicit logout detaches own known observer handle with old auth, is bounded, and late result cannot affect re-login', async () => {
  const harness = createHarness()
  const { app } = harness
  await loginReady(harness)
  const poll = deferred()
  const oldDetach = deferred()
  let pollSignal = null
  let detachCall = null
  let otherDetachCalls = 0
  harness.routes.set('POST /v1/sessions/http-att-1/poll', (call) => {
    pollSignal = call.signal
    return poll.promise
  })
  harness.routes.set('POST /v1/sessions/http-att-1/detach', (call) => {
    detachCall = call
    return oldDetach.promise
  })
  harness.routes.set('POST /v1/sessions/http-att-other/detach', () => {
    otherDetachCalls += 1
    return { body: { detached: true } }
  })
  await app.handlers.observerAttach()
  await waitFor(() => Boolean(pollSignal), 'observer poll started')
  assert.equal(app.observer.current?.attachmentId, 'http-att-1')

  app.refs.actions.logout[0].dispatch('click')
  assert.equal(app.api.hasToken(), false)
  assert.equal(app.state.phase, 'login')
  assert.equal(app.observer.current, null)
  assert.equal(pollSignal.aborted, true)
  assert.equal(app.state.history.messages.length, 0)
  assert.equal(app.state.tasks.length, 0)
  await waitFor(() => Boolean(detachCall), 'logout detach fetch started')
  assert.equal(detachCall.url, '/v1/sessions/http-att-1/detach')
  assert.equal(detachCall.method, 'POST')
  assert.equal(detachCall.headers.Authorization, 'Bearer synthetic-token-1234567890')
  assert.equal(detachCall.signal.aborted, false, 'logout detach keeps old auth and is not aborted by clearToken')

  await loginReady(harness, 'synthetic-token-new-observer-login')
  assert.equal(app.api.hasToken(), true)
  assert.equal(app.state.phase, 'ready')
  oldDetach.resolve({ status: 200, body: { detached: true } })
  poll.resolve({ status: 200, body: { events: [], closed: false } })
  await tick(10)
  assert.equal(app.api.hasToken(), true)
  assert.equal(app.state.phase, 'ready')
  assert.equal(app.state.loginError, '')
  assert.equal(otherDetachCalls, 0)
  assert.equal(harness.calls.filter(call => call.url.endsWith('/detach')).length, 1)
  app.destroy()
})

test('late attach response after logout is ignored and never detached with a newer bearer', async () => {
  const harness = createHarness()
  const { app } = harness
  await loginReady(harness)
  const attaching = deferred()
  let attachCalls = 0
  harness.routes.set('POST /v1/sessions/attach', (call) => {
    attachCalls += 1
    return attaching.promise.then(body => ({ body, status: 200 }))
  })
  const pendingAttach = app.handlers.observerAttach()
  await waitFor(() => attachCalls === 1, 'attach pending')
  app.refs.actions.logout[0].dispatch('click')
  assert.equal(app.observer.current, null)
  assert.equal(harness.calls.filter(call => call.url.endsWith('/detach')).length, 0)
  await loginReady(harness, 'synthetic-token-after-late-attach')
  attaching.resolve({
    attachment_id: 'http-att-late',
    session_ref: refA,
    mode: 'observe',
    native: 'NOT_VERIFIED',
  })
  await pendingAttach
  await tick(10)
  assert.equal(app.api.hasToken(), true)
  assert.equal(app.state.phase, 'ready')
  assert.equal(app.observer.current, null)
  assert.equal(app.state.observer.attachmentId, '')
  assert.equal(harness.calls.filter(call => call.url.endsWith('/detach')).length, 0)
  app.destroy()
})

test('401 during observer poll drops the handle without an unauthenticated detach request', async () => {
  const harness = createHarness()
  const { app } = harness
  await loginReady(harness)
  harness.routes.set('POST /v1/sessions/http-att-1/poll', () => ({
    status: 401,
    body: { code: 'NOT_AUTHENTICATED', message: 'synthetic token expired' },
  }))
  await app.handlers.observerAttach()
  await waitFor(() => app.state.phase === 'login', '401 auth reset')
  await tick(10)
  assert.equal(app.api.hasToken(), false)
  assert.equal(app.observer.current, null)
  assert.match(app.state.loginError, /Токен отклонён|истекла/)
  assert.equal(harness.calls.filter(call => call.url.endsWith('/detach')).length, 0)
  app.destroy()
})

function requestIdsIn(app) {
  return Object.values(app.state.logicalRequests ?? {}).map(record => record.requestId)
}
