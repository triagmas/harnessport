import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import {
  createShell,
  renderAll,
  renderRichText,
  renderTranscript,
} from '../views.mjs'
import {
  logicalRequestKey,
  makeInitialState,
  selectSession,
  sessionKey,
} from '../state.mjs'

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
  getAttribute(name) { return this.attrs[name] ?? null }
  addEventListener(type, handler) {
    if (!this.listeners.has(type)) this.listeners.set(type, [])
    this.listeners.get(type).push(handler)
  }
  dispatch(type, event = {}) {
    for (const handler of this.listeners.get(type) ?? []) handler(event)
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
  createElement(tag) {
    const node = new FakeNode(this, tag)
    return node
  }
  createElementNS(_ns, tag) { return new FakeNode(this, tag) }
  getElementById(id) { return this.nodes.get(id) ?? null }
}

function allNodes(node, result = []) {
  if (node instanceof FakeNode) {
    result.push(node)
    for (const child of node.children) allNodes(child, result)
  }
  return result
}

function find(node, predicate) {
  return allNodes(node).find(predicate)
}

const refA = {
  installation: { environment_id: 'env-a', engine_id: 'dsh', installation_id: 'inst-a' },
  native_session_id: 'shared-native',
  project_id: 'proj-a',
}
const refB = {
  installation: { environment_id: 'env-a', engine_id: 'dsh', installation_id: 'inst-b' },
  native_session_id: 'shared-native',
  project_id: 'proj-b',
}

function baseState() {
  const state = makeInitialState()
  state.phase = 'ready'
  const entryA = {
    key: sessionKey(refA), ref: refA, engine_id: 'dsh', installation_id: 'inst-a', environment_id: 'env-a',
    capabilities: [{ name: 'session.send', supported: true }], registry: { state: 'discovered' },
  }
  const entryB = {
    key: sessionKey(refB), ref: refB, engine_id: 'dsh', installation_id: 'inst-b', environment_id: 'env-a',
    capabilities: [{ name: 'session.send', supported: false, reason: 'disabled' }], registry: { state: 'discovered' },
  }
  state.inventory.entries = [entryA, entryB]
  state.inventory.environments = [{ id: 'env-a', state: 'online', kind: 'native' }]
  state.inventory.models = { supported: false, items: [], reason: 'no verified model discovery' }
  state.inventory.sections.models = { status: 'unsupported', items: [], reason: 'no verified model discovery' }
  state.inventory.meta = { nativeLive: 'NOT_VERIFIED', controller: 'UNSUPPORTED', bridge: 'NOT_INSTALLED' }
  return { state, entryA, entryB }
}

function renderFake(state) {
  const doc = new FakeDocument()
  globalThis.document = doc
  const refs = createShell(doc)
  const handlers = { selectSession: () => {}, observerAttach: () => {}, observerPoll: () => {}, observerDetach: () => {}, refreshEvents: () => {}, refreshApprovals: () => {}, retryHistory: () => {} }
  const entry = state.inventory.entries.find(item => item.key === state.selectedKey) ?? null
  renderAll(refs, state, { entry, handlers, onCopy: async () => true })
  return { doc, refs }
}

test('login screen, themes, density and no inline unsafe source', () => {
  const state = makeInitialState()
  const { refs } = renderFake(state)
  assert.equal(refs.root.dataset.phase, 'login')
  assert.equal(refs.loginScreen.hidden, false)
  assert.equal(refs.composerInput.disabled, true)
  state.phase = 'ready'
  state.theme = 'light'
  state.density = 'compact'
  renderAll(refs, { ...state, handlers: null }, { entry: null, handlers: {}, onCopy: async () => true })
  assert.equal(refs.root.dataset.theme, 'light')
  assert.equal(refs.root.dataset.density, 'compact')
  assert.equal(refs.loginScreen.hidden, true)

  const html = readFileSync(new URL('../index.html', import.meta.url), 'utf8')
  assert.equal(/<script(?![^>]*\bsrc=)[^>]*>/i.test(html), false, 'no inline script')
  assert.equal(/<style\b/i.test(html), false, 'no inline style element')
  assert.equal(/\son[a-z]+\s*=/i.test(html), false, 'no inline event handlers')
  assert.equal(/https?:\/\//i.test(html), false, 'no external URL')
  for (const file of ['api.mjs', 'state.mjs', 'views.mjs', 'tasks.mjs', 'observer.mjs', 'app.mjs']) {
    const source = readFileSync(new URL(`../${file}`, import.meta.url), 'utf8')
    for (const forbidden of ['innerHTML', 'outerHTML', 'insertAdjacentHTML', 'document.write', 'eval(', 'new Function']) {
      assert.equal(source.includes(forbidden), false, `${file} must not contain ${forbidden}`)
    }
  }
  const css = readFileSync(new URL('../styles.css', import.meta.url), 'utf8')
  assert.match(css, /\.r9-shell\[data-theme="light"\]/)
  assert.match(css, /data-density="compact"/)
  assert.equal(/@import|url\(/i.test(css), false, 'no external CSS assets')
})

test('XSS payload in history and code fences is rendered as text/code nodes only', () => {
  const { state, entryA } = baseState()
  selectSession(state, refA)
  state.history = {
    status: 'ready',
    messages: [{
      message_id: 'm1', role: 'assistant',
      text: '# Заголовок\n\n<img src=x onerror=alert(1)> и <script>alert(2)</script>\n\n```json\n{"x":"<b>bold</b>"}\n```\n- пункт `<code>`',
    }],
    truncated: false, source: 'fixture', messageCount: 1,
  }
  const { refs } = renderFake(state)
  const nodes = allNodes(refs.transcript)
  assert.equal(nodes.some(node => node.tagName === 'IMG'), false)
  assert.equal(nodes.some(node => node.tagName === 'SCRIPT'), false)
  assert.equal(nodes.some(node => node.tagName === 'B'), false)
  assert.ok(refs.transcript.textContent.includes('<img src=x onerror=alert(1)>'))
  assert.ok(refs.transcript.textContent.includes('<script>alert(2)</script>'))
  const code = find(refs.transcript, node => node.className === 'code-block')
  assert.ok(code)
  assert.equal(find(code, node => node.className === 'code-lang').textContent, 'json')
  assert.ok(find(code, node => node.className === 'code-line'))
  assert.ok(find(code, node => node.className === 'line-no').textContent === '1')
  assert.ok(code.textContent.includes('{"x":"<b>bold</b>"}'))
  assert.ok(find(refs.transcript, node => node.className === 'inline-code'))
})

test('unsupported history shows reason notice, not an empty chat', () => {
  const { state } = baseState()
  selectSession(state, refA)
  state.history = {
    status: 'unsupported', messages: [], reason: 'history.read не подтверждён (web session)', error: null, truncated: false, source: '', messageCount: 0,
  }
  const { refs } = renderFake(state)
  assert.equal(allNodes(refs.transcript).some(node => node.className?.startsWith('message ')), false)
  assert.ok(refs.transcript.textContent.includes('История недоступна для этой сессии'))
  assert.ok(refs.transcript.textContent.includes('history.read'))
  assert.ok(refs.transcript.textContent.includes('не пустой чат'))
})

test('dense sidebar rows are unique for same native id across installations and search filters', () => {
  const { state } = baseState()
  state.search = ''
  selectSession(state, refA)
  // selectSession resets draft but not inventory; active row = selected A, workspace = B.
  const { refs } = renderFake(state)
  const rows = allNodes(refs.root).filter(node => node.className?.split(' ').includes('session-row'))
  assert.equal(rows.length, 2)
  assert.equal(new Set(rows.map(row => row.dataset.sessionKey)).size, 2)
  assert.ok(rows.some(row => row.title.includes('inst-a')))
  assert.ok(rows.some(row => row.title.includes('inst-b')))
  assert.equal(refs.activeCount.textContent, '1')
  assert.equal(refs.workspaceCount.textContent, '1')
  state.search = 'inst-b'
  renderAll(refs, state, { entry: state.inventory.entries[1], handlers: {}, onCopy: async () => true })
  const filtered = allNodes(refs.root).filter(node => node.className?.split(' ').includes('session-row'))
  assert.equal(filtered.length, 1)
  assert.ok(filtered[0].title.includes('inst-b'))
})

test('composer is read-only without session.send and disabled after denial/unknown', () => {
  const { state, entryB } = baseState()
  selectSession(state, refB)
  state.draft = 'hello'
  const { refs } = renderFake(state)
  assert.equal(refs.composerInput.disabled, true)
  assert.equal(refs.sendButton.disabled, true)
  assert.ok(refs.permissionPill.textContent.includes('Только чтение'))
  assert.equal(refs.sendButton.disabled, true)

  const { state: state2, entryA } = baseState()
  selectSession(state2, refA)
  state2.draft = 'hello'
  const rendered = renderFake(state2)
  assert.equal(rendered.refs.composerInput.disabled, false)
  assert.equal(rendered.refs.sendButton.disabled, false)
  assert.ok(rendered.refs.permissionPill.textContent.includes('Разрешение проверит Core'))

  state2.knownDenied[sessionKey(refA)] = 'нет scoped grant session.send'
  renderAll(rendered.refs, state2, { entry: entryA, handlers: {}, onCopy: async () => true })
  assert.equal(rendered.refs.composerInput.disabled, true)
  assert.equal(rendered.refs.sendButton.disabled, true)
  assert.match(rendered.refs.composerHint.textContent, /session\.send/)
})

test('composer blocks only the exact unresolved payload and allows genuinely different text', () => {
  const { state } = baseState()
  selectSession(state, refA)
  const logical = logicalRequestKey(refA, 'hello')
  state.logicalRequests[logical] = {
    requestId: 'req-one',
    sessionKey: sessionKey(refA),
    ref: refA,
    status: 'unknown',
    reason: 'Исход не подтверждён',
    updatedSeq: 1,
  }
  state.blockedRequests = { [sessionKey(refA)]: { requestId: 'req-one', reason: 'Исход не подтверждён', updatedSeq: 1 } }
  state.draft = 'hello'
  const blocked = renderFake(state)
  assert.equal(blocked.refs.composerInput.disabled, false)
  assert.equal(blocked.refs.sendButton.disabled, true)
  assert.ok(blocked.refs.permissionPill.textContent.includes('Повтор заблокирован'))
  assert.match(blocked.refs.composerHint.textContent, /Измените текст/)

  state.draft = 'другая задача'
  renderAll(blocked.refs, state, { entry: state.inventory.entries[0], handlers: {}, onCopy: async () => true })
  assert.equal(blocked.refs.sendButton.disabled, false)
  assert.ok(blocked.refs.permissionPill.textContent.includes('Разрешение проверит Core'))
  assert.ok(!blocked.refs.permissionPill.textContent.includes('Повтор заблокирован'))
})

test('console/observer/approval fixture labels and UNSUPPORTED model/cancel are honest', () => {
  const { state } = baseState()
  selectSession(state, refA)
  state.inspectorOpen = true
  state.inspectorTab = 'access'
  state.tasks = [{
    task: { task_id: 't1', request_id: 'r1', session_ref: refA },
    state: 'completed', result: { accepted: true }, created_at: '2026-12-31T00:00:00Z', updated_at: '2026-12-31T00:00:00Z',
  }]
  state.selectedTask = state.tasks[0]
  state.lastSubmit = { status: 'unknown', requestId: 'r2', text: 'x', task: null, error: { code: 'NOT_VERIFIED', message: 'accepted only' } }
  state.approvals = { status: 'ready', error: null, items: [{ id: 'a1', kind: 'approval', session_ref: refA, action: 'fixture action', state: 'pending', native_applied: false }] }
  state.questions = { status: 'empty', error: null, items: [] }
  const { refs } = renderFake(state)
  assert.ok(refs.inspector.hidden === false)
  assert.ok(refs.taskStatus.textContent.includes('Исход неизвестен'))
  assert.ok(!refs.taskStatus.textContent.includes('completed'))
  assert.ok(refs.inspectorBody.textContent.includes('NOT_VERIFIED'))
  assert.ok(refs.inspectorBody.textContent.includes('Issue #18'))

  state.inspectorTab = 'models'
  renderAll(refs, state, { entry: state.inventory.entries[0], handlers: {}, onCopy: async () => true })
  assert.ok(refs.inspectorBody.textContent.includes('Выбор модели не поддерживается'))
  assert.ok(refs.inspectorBody.textContent.includes('UNSUPPORTED'))
  assert.equal(find(refs.inspectorBody, node => node.tagName === 'SELECT'), undefined)

  state.inspectorTab = 'cancel'
  renderAll(refs, state, { entry: state.inventory.entries[0], handlers: {}, onCopy: async () => true })
  assert.ok(refs.inspectorBody.textContent.includes('Отмена задачи не поддерживается'))
  assert.equal(find(refs.inspectorBody, node => node.tagName === 'BUTTON' && node.textContent.includes('Отменить')), undefined)

  state.inspectorTab = 'permissions'
  renderAll(refs, state, { entry: state.inventory.entries[0], handlers: {}, onCopy: async () => true })
  assert.ok(refs.inspectorBody.textContent.includes('fixture'))
  assert.ok(refs.inspectorBody.textContent.includes('Native approvals NOT VERIFIED'))
  assert.ok(refs.inspectorBody.textContent.includes('a1'))
  assert.ok(refs.inspectorBody.textContent.includes('fixture action'))
})

test('inspector tabs include all required sections and observer controls do not control external agent', () => {
  const { state } = baseState()
  selectSession(state, refA)
  state.inspectorOpen = true
  state.inspectorTab = 'activity'
  state.observer = { status: 'attached', attachmentId: 'http-att-1', events: [{ kind: 'session', summary: 'fixture event' }], closed: false, polls: 1, reason: '', error: null }
  const { refs } = renderFake(state)
  const labels = allNodes(refs.inspectorTabs).map(node => node.textContent)
  for (const expected of ['Сессия', 'Контекст', 'Проект', 'Состояние и доступ', 'Активность', 'Модели', 'Отмена задачи', 'Разрешения и события']) {
    assert.ok(labels.includes(expected), `missing tab ${expected}`)
  }
  assert.ok(refs.inspectorBody.textContent.includes('Только observe'))
  assert.ok(refs.inspectorBody.textContent.includes('http-att-1'))
  assert.ok(refs.inspectorBody.textContent.includes('fixture event'))
  assert.ok(refs.inspectorBody.textContent.includes('не останавливает'))
})

test('renderTranscript clears old content when a new session is selected', () => {
  const { state } = baseState()
  const doc = new FakeDocument()
  globalThis.document = doc
  const refs = createShell(doc)
  selectSession(state, refA)
  state.history = { status: 'ready', messages: [{ message_id: 'old', role: 'user', text: 'old secret' }], truncated: false, source: 'fixture', messageCount: 1 }
  renderTranscript(refs, state, state.inventory.entries[0], { onCopy: async () => true })
  assert.ok(refs.transcript.textContent.includes('old secret'))
  selectSession(state, refB)
  state.history = { status: 'loading', messages: [], reason: '', error: null, truncated: false, source: '', messageCount: 0 }
  renderTranscript(refs, state, state.inventory.entries[1], { onCopy: async () => true })
  assert.ok(!refs.transcript.textContent.includes('old secret'))
  assert.ok(refs.transcript.textContent.includes('Загрузка истории'))
  assert.ok(renderRichText(doc, 'text', async () => true).textContent.includes('text'))
})
