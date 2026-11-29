// Фронтенд dsh-wsl: знает только протокол демона (§6.2), о DSH — ничего.
const FRONTEND_VERSION = '1.0.0'
const $ = id => document.getElementById(id)
const login = $('login')
const app = $('app')
const store = $('store')
const feed = $('feed')
const statusEl = $('status')
const dot = $('dot')
const modelEl = $('model')
const textEl = $('text')
const sendEl = $('send')
const sessionEl = $('session')

let ws
let webDraft = null
let sessionId
let currentModel
let reconnectTimer

// --- фронтенд-плагины: свой загрузчик и своё поле совместимости ---
const installed = new Set(JSON.parse(localStorage.getItem('dsh-wsl:plugins') ?? '[]'))
const mounts = new Map()

function savePlugins() {
  localStorage.setItem('dsh-wsl:plugins', JSON.stringify([...installed]))
}

function compatible(range) {
  if (!range) return true
  return range.startsWith('^1') || range === '1.x' || range.startsWith('>=1')
}

async function installPlugin(id) {
  if (mounts.has(id)) return
  const mount = document.createElement('div')
  mount.className = 'plugin'
  mount.dataset.plugin = id
  $('plugins').append(mount)
  try {
    const module = await import(`/plugins/${id}/plugin.js`)
    module.activate?.({ mount })
  } catch (error) {
    mount.remove()
    throw error
  }
  mounts.set(id, mount)
  installed.add(id)
  savePlugins()
}

function uninstallPlugin(id) {
  mounts.get(id)?.remove()
  mounts.delete(id)
  installed.delete(id)
  savePlugins()
}

async function restorePlugins() {
  for (const id of [...installed]) {
    try { await installPlugin(id) } catch { installed.delete(id); savePlugins() }
  }
}

// --- чат ---
function setStatus(text, online) {
  statusEl.textContent = text
  dot.className = 'dot ' + (online ? 'online' : 'offline')
}

function add(kind, text) {
  const el = document.createElement('div')
  el.className = 'msg ' + kind
  el.textContent = text
  feed.append(el)
  feed.scrollTop = feed.scrollHeight
  return el
}

function addTool(name, args) {
  const el = add('tool', `инструмент: ${name}`)
  const pre = document.createElement('pre')
  pre.textContent = args
  el.append(pre)
}

function addResult(text, isError) {
  const el = add('result' + (isError ? ' error' : ''), 'результат инструмента')
  const pre = document.createElement('pre')
  pre.textContent = text
  el.append(pre)
}

const approvalCards = new Map()

function addApproval(msg) {
  const existing = approvalCards.get(msg.id)
  if (existing) {
    // Повтор после reconnect: карточка уже есть — снимаем офлайн-подсказку,
    // вторую не создаём, иначе старые кнопки остаются активными.
    existing.hint.hidden = true
    existing.hint.textContent = ''
    return
  }
  const cardEl = add('approval', `подтверждение: ${msg.toolName}${msg.reason ? ' — ' + msg.reason : ''}`)
  cardEl.dataset.id = msg.id
  cardEl.dataset.sessionId = msg.sessionId ?? ''
  const actions = document.createElement('div')
  actions.className = 'actions'
  const hint = document.createElement('div')
  hint.className = 'hint'
  hint.hidden = true
  const card = { el: cardEl, actions, hint, resolved: false }
  approvalCards.set(msg.id, card)
  const decide = outcome => {
    if (card.resolved) return
    // Кнопки не исчезают, пока решение не ушло: после переподключения можно повторить.
    if (ws?.readyState !== WebSocket.OPEN) {
      hint.textContent = 'нет соединения — повторите после переподключения'
      hint.hidden = false
      return
    }
    ws.send(JSON.stringify({ type: 'answer', approvalId: msg.id, outcome }))
    card.resolved = true
    actions.remove()
    hint.remove()
    cardEl.append(el('div', 'решено: ' + outcome, 'muted small'))
  }
  for (const [label, outcome] of [['Разрешить один раз', 'allowed-once'], ['Отклонить', 'rejected']]) {
    const button = document.createElement('button')
    button.type = 'button'
    button.textContent = label
    button.dataset.outcome = outcome
    button.onclick = () => decide(outcome)
    actions.append(button)
  }
  cardEl.append(actions, hint)
}

function addFinal(reason) { add('final', 'ход завершён: ' + reason) }

function openSocket() {
  const previous = ws
  if (previous) {
    previous.onopen = null
    previous.onmessage = null
    previous.onclose = null
  }
  const proto = location.protocol === 'https:' ? 'wss:' : 'ws:'
  ws = new WebSocket(`${proto}//${location.host}/`)
  globalThis.__dshWs = ws
  ws.onopen = () => {
    setStatus('соединение…', true)
    // Подписка на поток web-сессии живёт в рамках сокета: после обрыва она
    // теряется, и финальный ответ в лог не вернётся. Переподписываемся сами и
    // убираем недорисованный черновик, иначе текст задвоится.
    const selected = $('web-select')?.value
    if (selected) {
      if (webDraft) {
        webDraft.remove()
        webDraft = null
      }
      ws.send(JSON.stringify({ type: 'web_watch', sessionId: selected }))
    }
  }
  ws.onclose = () => {
    setStatus('офлайн', false)
    clearTimeout(reconnectTimer)
    reconnectTimer = setTimeout(openSocket, 1000)
  }
  ws.onmessage = event => {
    let msg
    try { msg = JSON.parse(event.data) } catch { return }
    switch (msg.type) {
      case 'session':
        sessionId = msg.sessionId
        sessionEl.textContent = 'сессия ' + msg.sessionId.slice(0, 8)
        break
      case 'ready':
        currentModel = msg.model
        modelEl.replaceChildren(...(msg.models ?? []).map(id => new Option(id, id)))
        modelEl.value = msg.model
        setStatus('онлайн', true)
        sendEl.disabled = false
        void restorePlugins()
        if (AUTO && !autoSessionsLoaded) { autoSessionsLoaded = true; $('web-load').click() }
        break
      case 'limits':
        $('lim-5h').textContent = msg.fiveHour ?? '—'
        $('lim-week').textContent = msg.week ?? '—'
        $('lim-month').textContent = msg.month ?? '—'
        $('limits-note').textContent = msg.available === false ? (msg.note ?? '') : ''
        break
      case 'status': setStatus(msg.status === 'running' ? 'работает…' : 'онлайн', true); break
      case 'text': add('text', msg.text); break
      case 'thinking': add('thinking', msg.text); break
      case 'tool_call': addTool(msg.name, msg.arguments); break
      case 'tool_result': addResult(msg.text, msg.isError); break
      case 'approval_request': addApproval(msg); break
      case 'approval_resolved': {
        const card = document.querySelector(`.msg.approval[data-id="${msg.approvalId}"]`)
        if (card) {
          for (const button of card.querySelectorAll('button[data-outcome]')) button.remove()
          card.append(el('div', 'решено в другом окне', 'hint'))
        }
        break
      }
      case 'web_frame': {
        const frame = msg.frame ?? {}
        if (frame.type === 'assistant-stream') {
          const inner = frame.frame ?? {}
          if (inner.type === 'start') webDraft = null
          const delta = inner.chunk?.type === 'text-delta' ? inner.chunk.text ?? '' : ''
          if (delta) {
            if (!webDraft) {
              webDraft = el('div', '', 'web-line assistant draft')
              $('web-log').append(webDraft)
            }
            webDraft.textContent += delta
            $('web-log').scrollTop = $('web-log').scrollHeight
            break
          }
        }
        const final = frame.type === 'event' && frame.event?.type === 'assistant/message'
          ? (frame.event.data?.message?.content ?? []).filter(block => block.type === 'text').map(block => block.text).join('')
          : ''
        if (final) {
          // Финальный текст заменяет черновик, иначе 12 задваивается.
          if (webDraft) { webDraft.textContent = final; webDraft.classList.remove('draft'); webDraft = null }
          else $('web-log').append(el('div', final, 'web-line assistant'))
        } else if (!(frame.type === 'assistant-stream')) {
          const kind = frame.type === 'event' ? (frame.event?.type ?? 'event') : frame.type
          const data = frame.type === 'event' ? (frame.event?.data ?? {}) : frame
          const line = el('div', undefined, 'web-line service')
          const text = describeFrame(kind, data)
          if (!text) break
          line.append(el('span', kind, 'tag'), el('span', text))
          $('web-log').append(line)
          $('web-log').scrollTop = $('web-log').scrollHeight
        }
        break
      }
      case 'web_end': $('web-log').append(el('div', 'поток завершён', 'muted small')); break
      case 'web_accepted': {
        const line = el('div', undefined, 'web-line service')
        line.append(el('span', 'принято', 'tag'))
        $('web-log').append(line)
        $('web-log').scrollTop = $('web-log').scrollHeight
        break
      }
      case 'final': addFinal(msg.reason); break
      case 'error': add('error', `${msg.code}: ${msg.message}`); break
    }
  }
}

const AUTO = new URLSearchParams(location.search).get('auto') === '1'
let autoSessionsLoaded = false

function connect() {
  login.classList.add('hidden')
  app.classList.remove('hidden')
  if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) return
  openSocket()
}

// --- магазин плагинов ---
function el(tag, text, className) {
  const node = document.createElement(tag)
  if (text !== undefined) node.textContent = text
  if (className) node.className = className
  return node
}

function renderBackend(index) {
  const box = $('store-backend')
  box.replaceChildren()
  const plugins = index?.plugins ?? []
  if (plugins.length === 0) box.append(el('p', 'Индекс не подключён.', 'muted'))
  for (const plugin of plugins) {
    const card = el('article', undefined, 'store-card')
    const title = el('div', undefined, 'store-title')
    title.append(el('b', plugin.name), el('span', plugin.versions?.[0]?.version ?? '', 'muted'))
    card.append(title)
    const meta = [plugin.metadata?.category, ...(plugin.metadata?.labels ?? [])].filter(Boolean).join(' · ')
    if (meta) card.append(el('div', meta, 'muted small'))
    const engines = plugin.engines ?? {}
    const engineText = [engines.dsh ? 'dsh ' + engines.dsh : '', engines.node ? 'node ' + engines.node : ''].filter(Boolean).join(', ')
    if (engineText) card.append(el('div', 'совместимость: ' + engineText, 'muted small'))
    card.append(el('code', `dsh plugin --profile dsh-wsl add ${plugin.name}`))
    const button = el('button', 'Установить')
    button.type = 'button'
    button.dataset.plugin = plugin.name
    const status = el('div', '', 'muted small')
    button.onclick = async () => {
      button.disabled = true
      status.textContent = 'установка…'
      try {
        const response = await fetch('/api/backend-install', {
          method: 'POST', headers: { 'content-type': 'application/json' },
          body: JSON.stringify({ name: plugin.name }),
        })
        const result = await response.json()
        status.textContent = result.ok ? 'установлено' : 'ошибка: ' + (result.output || result.error || '')
      } catch (error) {
        status.textContent = 'ошибка: ' + error.message
      }
      button.disabled = false
    }
    card.append(button, status)
    box.append(card)
  }
}

function renderFrontend(index) {
  const box = $('store-frontend')
  box.replaceChildren()
  const plugins = index?.plugins ?? []
  if (plugins.length === 0) box.append(el('p', 'Плагинов нет.', 'muted'))
  for (const plugin of plugins) {
    const card = el('article', undefined, 'store-card')
    const title = el('div', undefined, 'store-title')
    title.append(el('b', plugin.name), el('span', plugin.version, 'muted'))
    card.append(title)
    if (plugin.description) card.append(el('div', plugin.description, 'muted small'))
    const range = plugin.compat?.frontend
    const ok = compatible(range)
    card.append(el('div', `совместимость: frontend ${range ?? '—'}`, ok ? 'muted small' : 'warn small'))
    const button = el('button', installed.has(plugin.id) ? 'Снять' : 'Установить')
    button.type = 'button'
    button.disabled = !ok
    button.dataset.plugin = plugin.id
    button.dataset.action = installed.has(plugin.id) ? 'remove' : 'install'
    button.onclick = async () => {
      if (installed.has(plugin.id)) uninstallPlugin(plugin.id)
      else await installPlugin(plugin.id)
      renderFrontend(index)
    }
    card.append(button)
    box.append(card)
  }
}

async function openStore() {
  app.classList.add('hidden')
  store.classList.remove('hidden')
  try {
    const [backend, frontend] = await Promise.all([
      fetch('/api/backend-catalog').then(r => r.ok ? r.json() : { format: 1, plugins: [] }),
      fetch('/plugins/index.json').then(r => r.ok ? r.json() : { format: 1, plugins: [] }),
    ])
    renderBackend(backend)
    renderFrontend(frontend)
  } catch {
    $('store-backend').replaceChildren(el('p', 'Не удалось загрузить каталог.', 'warn'))
  }
}

$('connect').onclick = connect
$('open-store').onclick = openStore
$('store-close').onclick = () => {
  store.classList.add('hidden')
  app.classList.remove('hidden')
}
$('composer').onsubmit = event => {
  event.preventDefault()
  const text = textEl.value.trim()
  if (!text || ws?.readyState !== WebSocket.OPEN) return
  const webSession = $('web-select')?.value
  if (webSession) {
    ws.send(JSON.stringify({ type: 'web_prompt', sessionId: webSession, text }))
  } else {
    ws.send(JSON.stringify({ type: 'prompt', text }))
  }
  textEl.value = ''
}
$('web-load').onclick = async () => {
  $('web-hint').textContent = 'загрузка…'
  try {
    const response = await fetch('/api/sessions')
    const data = await response.json()
    if (!response.ok) throw new Error(data.error ?? `HTTP ${response.status}`)
    const select = $('web-select')
    const previous = select.value
    select.textContent = ''
    for (const item of data.items ?? []) {
      const option = document.createElement('option')
      option.value = item.sessionId
      option.textContent = `${item.running ? '● ' : ''}${(item.title || item.sessionId).slice(0, 60)}`
      option.title = [item.sessionId, item.cwd].filter(Boolean).join('\n')
      select.append(option)
    }
    const running = (data.items ?? []).filter(item => item.running).length
    $('web-hint').textContent = `сессий: ${(data.items ?? []).length}` + (running ? `, активных: ${running}` : '')
    // Выбор пользователя не сбрасываем при обновлении списка.
    if (previous && [...select.options].some(option => option.value === previous)) select.value = previous
    // Первый option выбирается браузером без события change — подписываемся явно.
    if (select.options.length > 0) watchWeb(select.value)
  } catch (error) {
    $('web-hint').textContent = 'ошибка: ' + error.message
  }
}
/** Человекочитаемая строка вместо сырого JSON: снапшот, заголовок, шаг. */
function describeFrame(kind, data) {
  if (kind === 'snapshot') {
    const header = data.header ?? {}
    const parts = [header.id ?? 'сессия']
    if (header.cwd) parts.push(header.cwd)
    if (header.createdAt) parts.push(new Date(header.createdAt).toLocaleString('ru-RU'))
    return parts.join(' · ')
  }
  if (kind === 'session/title') return data.title ?? ''
  if (kind === 'user/message') {
    const text = (data.message?.content ?? []).filter(block => block.type === 'text').map(block => block.text).join(' ')
    return text.slice(0, 200)
  }
  // Служебные кадры не показываем: они не несут смысла для читателя ленты.
  if (kind === 'step/start' || kind === 'step/end' || kind === 'turn/end') return ''
  if (kind.startsWith('session-title') || kind.endsWith('llm-request')) return ''
  const text = JSON.stringify(data)
  return text === '{}' ? '' : text.slice(0, 160)
}

function watchWeb(sessionId) {
  if (!sessionId || ws?.readyState !== WebSocket.OPEN) return
  $('web-log').textContent = ''
  webDraft = null
  ws.send(JSON.stringify({ type: 'web_watch', sessionId }))
}
$('web-select').onchange = () => watchWeb($('web-select').value)
modelEl.onchange = () => {
  if (ws?.readyState === WebSocket.OPEN && modelEl.value !== currentModel) {
    ws.send(JSON.stringify({ type: 'model', model: modelEl.value }))
  }
}
sendEl.disabled = true
// Хук для теста замены сокета: новый WS при живом старом.
globalThis.__dshNewSocket = openSocket

if (AUTO) connect()
