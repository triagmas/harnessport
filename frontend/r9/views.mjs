// R9 safe DOM views. Everything is built with createElement/textContent/code
// nodes; no unsafe HTML assignment, no eval, no third-party markup or assets.

import {
  blockerForDraft,
  canSendTask,
  capabilityFor,
  groupSessions,
  redactUiText,
  sessionKey,
} from './state.mjs'

const THEME_ICONS = { dark: 'moon', light: 'sun' }

const ICON_PATHS = {
  menu: ['M4 7h16', 'M4 12h16', 'M4 17h16'],
  search: ['M11 18a7 7 0 1 0 0-14 7 7 0 0 0 0 14Z', 'M20 20l-3.5-3.5'],
  plus: ['M12 5v14', 'M5 12h14'],
  panel: ['M4 5h16v14H4z', 'M9 5v14'],
  context: ['M5 7h14', 'M5 12h10', 'M5 17h7'],
  list: ['M8 7h12', 'M8 12h12', 'M8 17h12', 'M4 7h.01', 'M4 12h.01', 'M4 17h.01'],
  sun: ['M12 16a4 4 0 1 0 0-8 4 4 0 0 0 0 8Z', 'M12 2v2', 'M12 20v2', 'M4.9 4.9l1.4 1.4', 'M17.7 17.7l1.4 1.4', 'M2 12h2', 'M20 12h2', 'M4.9 19.1l1.4-1.4', 'M17.7 6.3l1.4-1.4'],
  moon: ['M20 15.5A8.5 8.5 0 0 1 8.5 4 8.5 8.5 0 1 0 20 15.5Z'],
  refresh: ['M20 11a8 8 0 0 0-14.4-3.6L4 9', 'M4 4v5h5', 'M4 13a8 8 0 0 0 14.4 3.6L20 15', 'M20 20v-5h-5'],
  send: ['M12 19V5', 'M6 11l6-6 6 6'],
  close: ['M6 6l12 12', 'M18 6L6 18'],
  copy: ['M9 9h10v10H9z', 'M5 15V5h10'],
  chevron: ['M9 6l6 6-6 6'],
  check: ['M5 12l4 4L19 6'],
  info: ['M12 21a9 9 0 1 0 0-18 9 9 0 0 0 0 18Z', 'M12 11v5', 'M12 8h.01'],
  play: ['M8 5l11 7-11 7z'],
  stop: ['M6 6h12v12H6z'],
  shield: ['M12 3l7 3v5c0 5-3 8-7 10-4-2-7-5-7-10V6z'],
  activity: ['M4 12h4l2-7 4 14 2-7h4'],
}

export function svgIcon(doc, name) {
  const ns = 'http://www.w3.org/2000/svg'
  const svg = doc.createElementNS(ns, 'svg')
  svg.setAttribute('viewBox', '0 0 24 24')
  svg.setAttribute('width', '18')
  svg.setAttribute('height', '18')
  svg.setAttribute('fill', 'none')
  svg.setAttribute('stroke', 'currentColor')
  svg.setAttribute('stroke-width', '1.6')
  svg.setAttribute('stroke-linecap', 'round')
  svg.setAttribute('stroke-linejoin', 'round')
  svg.setAttribute('aria-hidden', 'true')
  for (const d of ICON_PATHS[name] || ICON_PATHS.info) {
    const path = doc.createElementNS(ns, 'path')
    path.setAttribute('d', d)
    svg.append(path)
  }
  return svg
}

export function h(doc, tag, props = {}, children = []) {
  const el = doc.createElement(tag)
  for (const [key, value] of Object.entries(props)) {
    if (value === undefined || value === null || value === false) continue
    if (key === 'text') el.textContent = String(value)
    else if (key === 'class') el.className = value
    else if (key === 'on') {
      for (const [event, handler] of Object.entries(value)) el.addEventListener(event, handler)
    } else if (key === 'attrs') {
      for (const [name, attr] of Object.entries(value)) {
        if (attr !== undefined && attr !== null && attr !== false) el.setAttribute(name, String(attr))
      }
    } else if (key === 'dataset') {
      for (const [name, data] of Object.entries(value)) el.dataset[name] = String(data)
    } else {
      el[key] = value
    }
  }
  appendChildren(el, children)
  return el
}

function appendChildren(el, children) {
  for (const child of Array.isArray(children) ? children : [children]) {
    if (child === undefined || child === null || child === false) continue
    if (Array.isArray(child)) appendChildren(el, child)
    else if (typeof child === 'string' || typeof child === 'number') {
      el.append(child) // DOMString: text node, never parsed as markup
    } else {
      el.append(child)
    }
  }
}

export function setChildren(el, children) {
  while (el.firstChild) el.removeChild(el.firstChild)
  appendChildren(el, children)
}

function actionButton(doc, refs, action, iconName, title, extraClass = '') {
  const button = h(doc, 'button', {
    type: 'button',
    class: `icon-btn ${extraClass}`.trim(),
    title,
    attrs: { 'aria-label': title },
  }, [svgIcon(doc, iconName)])
  button.dataset.action = action
  if (!refs.actions[action]) refs.actions[action] = []
  refs.actions[action].push(button)
  return button
}

export function createShell(doc) {
  const refs = { actions: {} }
  refs.root = h(doc, 'div', { class: 'r9-shell', dataset: { theme: 'dark', density: 'comfortable', phase: 'login' } })

  const sidebarToggle = actionButton(doc, refs, 'toggle-sidebar', 'panel', 'Показать или скрыть навигацию')
  const brand = h(doc, 'div', { class: 'brand' }, [
    h(doc, 'span', { class: 'brand-mark', text: 'HP' }),
    h(doc, 'span', { class: 'brand-text' }, [
      h(doc, 'span', { class: 'brand-name', text: 'HarnessPort' }),
      h(doc, 'span', { class: 'brand-sub', text: 'рабочее пространство' }),
    ]),
  ])
  refs.search = h(doc, 'input', {
    type: 'search',
    class: 'search-input',
    placeholder: 'Поиск сессий',
    attrs: { 'aria-label': 'Поиск сессий', autocomplete: 'off', spellcheck: 'false' },
  })
  const searchWrap = h(doc, 'div', { class: 'sidebar-search' }, [svgIcon(doc, 'search'), refs.search])
  refs.activeCount = h(doc, 'span', { class: 'section-count', text: '0' })
  refs.workspaceCount = h(doc, 'span', { class: 'section-count', text: '0' })
  refs.activeList = h(doc, 'div', { class: 'session-list' })
  refs.workspaceList = h(doc, 'div', { class: 'workspace-list' })
  const sidebarScroll = h(doc, 'div', { class: 'sidebar-scroll' }, [
    h(doc, 'section', { class: 'nav-section' }, [
      h(doc, 'div', { class: 'section-head' }, [h(doc, 'span', { text: 'В работе' }), refs.activeCount]),
      refs.activeList,
    ]),
    h(doc, 'section', { class: 'nav-section' }, [
      h(doc, 'div', { class: 'section-head' }, [h(doc, 'span', { text: 'Рабочие пространства' }), refs.workspaceCount]),
      refs.workspaceList,
    ]),
  ])
  refs.connection = h(doc, 'div', { class: 'conn-status' }, [
    h(doc, 'span', { class: 'conn-dot' }),
    h(doc, 'span', { class: 'conn-label', text: 'Не выполнен вход' }),
  ])
  const refreshInventoryButton = h(doc, 'button', {
    type: 'button',
    class: 'text-btn',
    text: 'Обновить',
    attrs: { 'aria-label': 'Обновить инвентарь' },
  })
  refreshInventoryButton.dataset.action = 'refresh-inventory'
  const logoutButton = h(doc, 'button', {
    type: 'button',
    class: 'text-btn',
    text: 'Выйти',
    attrs: { 'aria-label': 'Выйти и очистить токен из памяти' },
  })
  logoutButton.dataset.action = 'logout'
  refs.actions['refresh-inventory'] = [refreshInventoryButton]
  refs.actions.logout = [logoutButton]
  refs.sidebar = h(doc, 'aside', { class: 'sidebar', attrs: { 'aria-label': 'Навигация по сессиям' } }, [
    h(doc, 'div', { class: 'sidebar-head' }, [brand, sidebarToggle]),
    searchWrap,
    sidebarScroll,
    h(doc, 'div', { class: 'sidebar-foot' }, [
      refs.connection,
      h(doc, 'div', { class: 'foot-actions' }, [refreshInventoryButton, logoutButton]),
    ]),
  ])

  const mobileMenu = actionButton(doc, refs, 'toggle-sidebar', 'menu', 'Меню', 'mobile-only')
  refs.chatTitle = h(doc, 'div', { class: 'chat-title', text: 'HarnessPort' })
  refs.chatSubtitle = h(doc, 'div', { class: 'chat-subtitle', text: 'Чат-центр сессий' })
  refs.chatTags = h(doc, 'div', { class: 'chat-tags' })
  const headerContext = actionButton(doc, refs, 'toggle-inspector', 'context', 'Открыть контекстную карточку')
  const header = h(doc, 'header', { class: 'chat-header' }, [
    h(doc, 'div', { class: 'chat-title-wrap' }, [mobileMenu, h(doc, 'div', {}, [refs.chatTitle, refs.chatSubtitle])]),
    h(doc, 'div', { class: 'chat-header-actions' }, [refs.chatTags, headerContext]),
  ])
  refs.banner = h(doc, 'div', { class: 'banner', hidden: true, attrs: { role: 'status' } })
  refs.transcript = h(doc, 'section', { class: 'transcript', attrs: { 'aria-label': 'История сессии', 'aria-live': 'polite' } })
  refs.taskStatus = h(doc, 'div', { class: 'task-status', hidden: true, attrs: { role: 'status' } })
  refs.composerInput = h(doc, 'textarea', {
    id: 'composer-input',
    class: 'composer-input',
    rows: 1,
    placeholder: 'Напишите агенту…',
    attrs: { 'aria-label': 'Текст задачи', spellcheck: 'false' },
  })
  refs.permissionPill = h(doc, 'span', { id: 'permission-pill', class: 'pill' })
  refs.modePill = h(doc, 'span', { class: 'pill muted', text: 'Только чтение' })
  refs.composerHint = h(doc, 'span', { class: 'hint' })
  refs.sendButton = h(doc, 'button', {
    type: 'button',
    class: 'send-btn',
    title: 'Отправить',
    attrs: { 'aria-label': 'Отправить задачу' },
  }, [svgIcon(doc, 'send')])
  const composer = h(doc, 'footer', { class: 'composer-wrap' }, [
    refs.taskStatus,
    h(doc, 'div', { class: 'composer' }, [
      refs.composerInput,
      h(doc, 'div', { class: 'composer-bar' }, [
        h(doc, 'div', { class: 'composer-meta' }, [
          refs.permissionPill,
          refs.modePill,
          h(doc, 'span', { class: 'pill muted', text: 'Модель: —' }),
        ]),
        h(doc, 'div', { class: 'composer-actions' }, [refs.composerHint, refs.sendButton]),
      ]),
    ]),
    h(doc, 'div', { class: 'composer-note', text: 'Токен хранится только в памяти вкладки. Task создаётся явной отправкой; неизвестный исход не повторяется автоматически.' }),
  ])
  refs.chat = h(doc, 'main', { class: 'chat-pane' }, [header, refs.banner, refs.transcript, composer])

  const rail = h(doc, 'nav', { class: 'rail', attrs: { 'aria-label': 'Быстрые действия' } }, [
    actionButton(doc, refs, 'toggle-sidebar', 'panel', 'Навигация'),
    actionButton(doc, refs, 'focus-search', 'search', 'Поиск (Ctrl+K)'),
    actionButton(doc, refs, 'focus-composer', 'plus', 'Перейти к вводу задачи'),
    h(doc, 'span', { class: 'rail-spacer' }),
    actionButton(doc, refs, 'toggle-theme', 'moon', 'Переключить тему'),
    actionButton(doc, refs, 'toggle-density', 'list', 'Переключить плотность'),
    actionButton(doc, refs, 'toggle-inspector', 'context', 'Контекстная карточка'),
  ])
  refs.themeButton = refs.actions['toggle-theme'][0]
  refs.densityButton = refs.actions['toggle-density'][0]
  refs.headerInspectorButton = headerContext
  refs.railInspectorButton = refs.actions['toggle-inspector'][refs.actions['toggle-inspector'].length - 1]

  refs.inspectorTabs = h(doc, 'div', { class: 'inspector-tabs', attrs: { role: 'tablist', 'aria-label': 'Разделы контекста' } })
  refs.inspectorBody = h(doc, 'div', { class: 'inspector-body' })
  const inspectorClose = actionButton(doc, refs, 'close-inspector', 'close', 'Закрыть контекстную карточку')
  refs.inspectorClose = inspectorClose
  refs.inspector = h(doc, 'aside', { class: 'inspector', hidden: true, attrs: { 'aria-label': 'Контекстная карточка' } }, [
    h(doc, 'div', { class: 'inspector-head' }, [h(doc, 'div', { class: 'inspector-title', text: 'Контекст' }), inspectorClose]),
    refs.inspectorTabs,
    refs.inspectorBody,
  ])

  refs.loginError = h(doc, 'div', { class: 'login-error', hidden: true, attrs: { role: 'alert' } })
  refs.loginToken = h(doc, 'input', {
    id: 'login-token',
    type: 'password',
    class: 'login-input',
    placeholder: 'Локальный Core token',
    attrs: { 'aria-label': 'Локальный Core token', autocomplete: 'off', spellcheck: 'false', autocapitalize: 'off' },
  })
  refs.loginSubmit = h(doc, 'button', { type: 'submit', class: 'primary-btn', text: 'Войти' })
  refs.loginForm = h(doc, 'form', { class: 'login-card', attrs: { autocomplete: 'off' } }, [
    h(doc, 'div', { class: 'login-brand' }, [h(doc, 'span', { class: 'brand-mark', text: 'HP' }), h(doc, 'span', { class: 'brand-name', text: 'HarnessPort' })]),
    h(doc, 'h1', { class: 'login-title', text: 'Локальный доступ' }),
    h(doc, 'p', { class: 'login-copy', text: 'Введите существующий локальный Core token. Он останется только в памяти этой вкладки и не попадёт в URL, историю, cookie или хранилища.' }),
    h(doc, 'label', { class: 'login-label', text: 'Core token' }),
    refs.loginToken,
    refs.loginError,
    refs.loginSubmit,
    h(doc, 'p', { class: 'login-note', text: 'Интерфейс не читает файлы токенов и не запрашивает реальные секреты в тестах. Никакие права не выдаются клиентом.' }),
  ])
  refs.loginScreen = h(doc, 'div', { class: 'login-screen', hidden: true }, [refs.loginForm])

  refs.root.append(refs.sidebar, refs.chat, rail, refs.inspector, refs.loginScreen)
  return refs
}

function chipLabel(engine) {
  const value = typeof engine === 'string' ? engine.toUpperCase() : 'ENGINE'
  return value.length > 10 ? `${value.slice(0, 9)}…` : value
}

function sessionRow(doc, entry, state, handlers, { showWorkState = false } = {}) {
  const selected = state.selectedKey === entry.key
  const ref = entry.ref
  const title = ref.native_session_id
  const metaParts = [ref.project_id || entry.environment_id, entry.installation_id]
  const task = (state.tasks || []).find(record => sessionKey(record?.task?.session_ref) === entry.key)
  const work = showWorkState ? (entry.workState || '') : ''
  let badgeText = ''
  if (work === 'selected') badgeText = 'выбрана'
  else if (work.startsWith('task:')) badgeText = `task: ${work.slice(5)}`
  else if (work === 'observer') badgeText = 'наблюдение'
  const row = h(doc, 'button', {
    type: 'button',
    class: `session-row${selected ? ' is-selected' : ''}`,
    title: `${title} · ${entry.installation_id} · ${entry.engine_id}`,
    attrs: { 'aria-pressed': selected ? 'true' : 'false' },
    dataset: { sessionKey: entry.key, action: 'select-session' },
    on: { click: () => handlers.selectSession(ref) },
  }, [
    h(doc, 'div', { class: 'session-row-top' }, [
      h(doc, 'span', { class: 'session-title', text: title }),
      h(doc, 'span', { class: 'engine-tag', text: chipLabel(entry.engine_id) }),
    ]),
    h(doc, 'div', { class: 'session-row-meta' }, [
      h(doc, 'span', { class: 'session-path', text: metaParts.filter(Boolean).join(' · ') }),
      badgeText ? h(doc, 'span', { class: 'work-badge', text: redactUiText(badgeText, 40) }) : null,
    ]),
    task?.updated_at ? h(doc, 'div', { class: 'session-row-time', text: redactUiText(task.updated_at, 40) }) : null,
  ])
  return row
}

export function renderSessionLists(refs, state, handlers) {
  const groups = groupSessions(state, state.inventory)
  refs.activeCount.textContent = String(groups.active.length)
  refs.workspaceCount.textContent = String(groups.workspaces.reduce((sum, group) => sum + group.sessions.length, 0))
  setChildren(refs.activeList, groups.active.length
    ? groups.active.map(entry => sessionRow(document, entry, state, handlers, { showWorkState: true }))
    : [h(document, 'div', { class: 'empty-hint', text: state.selectedRef ? 'Нет других активных сессий' : 'Нет активных задач. Выберите сессию в рабочем пространстве.' })])
  if (!groups.workspaces.length) {
    const text = state.search.trim()
      ? 'Ничего не найдено'
      : state.inventory.entries.length
        ? 'Все сессии уже в работе'
        : 'Нет обнаруженных сессий. Проверьте подключение и разрешения Core.'
    setChildren(refs.workspaceList, [h(document, 'div', { class: 'empty-hint', text })])
    return
  }
  const nodes = []
  for (const group of groups.workspaces) {
    const expanded = state.expandedProjects[group.project] !== false
    const toggle = h(document, 'button', {
      type: 'button',
      class: 'workspace-head',
      attrs: { 'aria-expanded': expanded ? 'true' : 'false' },
      on: {
        click: () => {
          state.expandedProjects[group.project] = !expanded
          renderSessionLists(refs, state, handlers)
        },
      },
    }, [
      h(document, 'span', { class: `chevron${expanded ? ' is-open' : ''}` }, [svgIcon(document, 'chevron')]),
      h(document, 'span', { class: 'workspace-name', text: group.project }),
      h(document, 'span', { class: 'section-count', text: String(group.sessions.length) }),
    ])
    nodes.push(h(document, 'div', { class: 'workspace-group' }, [
      toggle,
      expanded ? h(document, 'div', { class: 'session-list' }, group.sessions.map(entry => sessionRow(document, entry, state, handlers))) : null,
    ]))
  }
  setChildren(refs.workspaceList, nodes)
}

export function renderHeader(refs, state, entry) {
  const ref = state.selectedRef
  if (!ref) {
    refs.chatTitle.textContent = 'HarnessPort'
    refs.chatSubtitle.textContent = state.inventory.entries.length ? 'Выберите сессию слева' : 'Чат-центр сессий'
    setChildren(refs.chatTags, [])
    return
  }
  refs.chatTitle.textContent = ref.native_session_id
  refs.chatSubtitle.textContent = [ref.project_id || 'без проекта', ref.installation.engine_id, ref.installation.installation_id].join(' · ')
  const tags = [
    h(document, 'span', { class: 'pill', text: chipLabel(ref.installation.engine_id) }),
    h(document, 'span', { class: 'pill muted', text: redactUiText(ref.installation.installation_id, 40) }),
  ]
  if (entry?.registry?.state) tags.push(h(document, 'span', { class: 'pill muted', text: redactUiText(entry.registry.state, 40) }))
  if (state.observer.status === 'attached') tags.push(h(document, 'span', { class: 'pill ok', text: 'наблюдение' }))
  setChildren(refs.chatTags, tags)
}

function notice(doc, kind, title, body) {
  return h(doc, 'div', { class: `notice notice-${kind}` }, [
    h(doc, 'div', { class: 'notice-icon' }, [svgIcon(doc, kind === 'ok' ? 'check' : 'info')]),
    h(doc, 'div', { class: 'notice-text' }, [
      h(doc, 'div', { class: 'notice-title', text: title }),
      body ? h(doc, 'div', { class: 'notice-body', text: body }) : null,
    ]),
  ])
}

function appendInline(doc, parent, text) {
  const parts = text.split('`')
  for (let index = 0; index < parts.length; index += 1) {
    if (!parts[index]) continue
    if (index % 2 === 1) parent.append(h(doc, 'code', { class: 'inline-code', text: parts[index] }))
    else parent.append(parts[index])
  }
}

function codeBlock(doc, language, source, onCopy) {
  const label = language && /^[A-Za-z0-9_+-]+$/.test(language) ? language : 'text'
  const lines = source.replace(/\n$/, '').split('\n')
  const code = h(doc, 'code', { class: 'code-code' })
  for (let index = 0; index < lines.length; index += 1) {
    code.append(h(doc, 'span', { class: 'code-line' }, [
      h(doc, 'span', { class: 'line-no', text: String(index + 1) }),
      h(doc, 'span', { class: 'line-text', text: lines[index] }),
    ]))
  }
  const copyLabel = h(doc, 'span', { class: 'copy-label', text: 'Копировать' })
  const copyButton = h(doc, 'button', {
    type: 'button',
    class: 'copy-btn',
    title: 'Копировать код',
    attrs: { 'aria-label': 'Копировать код' },
    on: {
      click: async () => {
        if (typeof onCopy !== 'function') return
        const ok = await onCopy(source)
        copyLabel.textContent = ok ? 'Скопировано' : 'Не скопировано'
        setTimeout(() => { copyLabel.textContent = 'Копировать' }, 1500)
      },
    },
  }, [svgIcon(doc, 'copy'), copyLabel])
  return h(doc, 'div', { class: 'code-block' }, [
    h(doc, 'div', { class: 'code-head' }, [h(doc, 'span', { class: 'code-lang', text: label }), copyButton]),
    h(doc, 'pre', { class: 'code-pre' }, [code]),
  ])
}

export function renderRichText(doc, text, onCopy) {
  const container = h(doc, 'div', { class: 'md-body' })
  const parts = String(text).split('```')
  for (let index = 0; index < parts.length; index += 1) {
    const part = parts[index]
    if (index % 2 === 1) {
      const newline = part.indexOf('\n')
      let language = ''
      let source = part
      if (newline !== -1) {
        language = part.slice(0, newline).trim()
        source = part.slice(newline + 1)
      }
      container.append(codeBlock(doc, language, source, onCopy))
      continue
    }
    const lines = part.split('\n')
    let paragraph = []
    let list = null
    const flushParagraph = () => {
      if (!paragraph.length) return
      const p = h(doc, 'p', { class: 'md-p' })
      appendInline(doc, p, paragraph.join('\n'))
      container.append(p)
      paragraph = []
    }
    const flushList = () => {
      if (list) container.append(list)
      list = null
    }
    for (const line of lines) {
      const heading = /^(#{1,3})\s+(.+)$/.exec(line)
      const bullet = /^[-*]\s+(.+)$/.exec(line)
      if (heading) {
        flushParagraph()
        flushList()
        const level = heading[1].length
        const tag = level === 1 ? 'h2' : level === 2 ? 'h3' : 'h4'
        const node = h(doc, tag, { class: 'md-h' })
        appendInline(doc, node, heading[2])
        container.append(node)
      } else if (bullet) {
        flushParagraph()
        if (!list) list = h(doc, 'ul', { class: 'md-list' })
        const item = h(doc, 'li')
        appendInline(doc, item, bullet[1])
        list.append(item)
      } else if (!line.trim()) {
        flushParagraph()
        flushList()
      } else {
        flushList()
        paragraph.push(line)
      }
    }
    flushParagraph()
    flushList()
  }
  return container
}

function messageNode(doc, message, onCopy) {
  const role = message.role === 'user' ? 'user' : 'assistant'
  return h(doc, 'article', { class: `message message-${role}`, dataset: { messageId: message.message_id } }, [
    h(doc, 'div', { class: 'message-role', text: role === 'user' ? 'Вы' : 'Ассистент' }),
    renderRichText(doc, message.text, onCopy),
  ])
}

export function renderTranscript(refs, state, entry, { onCopy, handlers } = {}) {
  const transcript = refs.transcript
  if (!state.selectedRef) {
    setChildren(transcript, [
      h(document, 'div', { class: 'empty-state' }, [
        h(document, 'div', { class: 'empty-kicker', text: 'HarnessPort R9' }),
        h(document, 'h1', { class: 'empty-title', text: 'Сессии, история и задачи в одном рабочем пространстве' }),
        h(document, 'p', { class: 'empty-copy', text: 'Выберите обнаруженную сессию слева. История читается через Core API и не смешивается с метаданными или событиями.' }),
        state.inventory.authRequired ? null : h(document, 'p', { class: 'empty-copy muted', text: 'Пока сессия не выбрана, отправка задач недоступна.' }),
      ]),
    ])
    return
  }
  const history = state.history
  if (history.status === 'loading') {
    setChildren(transcript, [
      h(document, 'div', { class: 'loading-state' }, [
        h(document, 'span', { class: 'spinner', attrs: { 'aria-hidden': 'true' } }),
        h(document, 'span', { text: 'Загрузка истории…' }),
      ]),
    ])
    return
  }
  if (history.status === 'idle') {
    setChildren(transcript, [h(document, 'div', { class: 'empty-state' }, [h(document, 'p', { class: 'empty-copy', text: 'История ещё не загружена.' })])])
    return
  }
  if (history.status !== 'ready') {
    const titles = {
      unsupported: 'История недоступна для этой сессии',
      denied: 'Доступ к истории запрещён',
      stale: 'Сессия устарела или не принадлежит этому Core',
      timeout: 'История не загружена вовремя',
      error: 'История не загружена',
      auth: 'Требуется вход',
      aborted: 'Загрузка отменена',
    }
    const title = titles[history.status] || 'История недоступна'
    const body = history.reason || history.error?.message || 'Причина не указана'
    const extra = history.status === 'unsupported'
      ? 'Это не пустой чат: адаптер не подтвердил history.read, поэтому транскрипт не подменяется метаданными.'
      : 'Старый транскрипт очищен при переключении; данные не реконструируются из событий или метаданных.'
    const nodes = [notice(document, 'warn', title, `${body} ${extra}`)]
    if (handlers?.retryHistory) {
      nodes.push(h(document, 'div', { class: 'notice-actions' }, [
        h(document, 'button', { type: 'button', class: 'ghost-btn', text: 'Повторить загрузку истории', on: { click: handlers.retryHistory } }),
      ]))
    }
    setChildren(transcript, nodes)
    return
  }
  if (history.messages.length === 0) {
    setChildren(transcript, [
      notice(document, 'ok', 'История пуста', `Core подтвердил пустую историю${history.source ? ` (source: ${history.source})` : ''}. Это не состояние unsupported.`),
    ])
    return
  }
  const nodes = []
  if (history.source || history.truncated) {
    nodes.push(h(document, 'div', { class: 'transcript-meta' }, [
      history.source ? h(document, 'span', { text: `Источник: ${redactUiText(history.source, 80)}` }) : null,
      history.truncated ? h(document, 'span', { text: 'История обрезана Core (лимит сообщений/размера)' }) : null,
    ]))
  }
  for (const message of history.messages) nodes.push(messageNode(document, message, onCopy))
  setChildren(transcript, nodes)
}

function taskStatusNode(doc, state) {
  const last = state.lastSubmit
  const task = state.selectedTask || last?.task
  let kind = 'info'
  let text = ''
  if (last?.status === 'sending') text = 'Отправка задачи… Core проверяет capability и scoped grant.'
  else if (last?.status === 'completed') { kind = 'ok'; text = 'Task завершён: completed (подтверждено ответом API).' }
  else if (last?.status === 'failed') { kind = 'error'; text = `Task завершён: failed. ${last.error?.message || task?.error_message || ''}` }
  else if (last?.status === 'canceled') text = 'Task завершён: canceled (подтверждено ответом API).'
  else if (last?.status === 'unknown') { kind = 'warn'; text = `Исход неизвестен (unknown): ${last.error?.message || 'подтверждения нет'}. Автоматический повтор и повторная отправка заблокированы.` }
  else if (last?.status === 'disconnected') { kind = 'warn'; text = `Соединение прервано (disconnected): ${last.error?.message || 'исход не подтверждён'}. Автоматический повтор отключён.` }
  else if (last?.status === 'working' || last?.status === 'accepted') { text = `Task в состоянии ${last.status}; это не завершение.` }
  else if (last?.status === 'denied') { kind = 'error'; text = `Отправка отклонена Core: ${last.error?.message || 'нет разрешения'}. Исход не подтверждён; повтор этого текста не выполняется.` }
  else if (last?.status === 'unsupported') { kind = 'warn'; text = `Отправка не поддерживается: ${last.error?.message || 'адаптер не заявил session.send'}. Исход не подтверждён; повтор этого текста не выполняется.` }
  else if (last?.status === 'conflict') { kind = 'warn'; text = `Конфликт запроса: ${last.error?.message || 'request_id уже использован'}. Исход не подтверждён; повтор этого текста не выполняется.` }
  else if (last?.status === 'error') { kind = 'error'; text = `Ошибка отправки: ${last.error?.message || 'запрос не выполнен'}. Исход не подтверждён; повтор этого текста не выполняется.` }
  else if (last?.status === 'auth') { kind = 'error'; text = 'Требуется повторный вход: токен отклонён или очищен.' }
  else if (task && !last) {
    const stateName = task.state
    if (stateName === 'completed') { kind = 'ok'; text = 'Task завершён: completed.' }
    else if (stateName === 'failed') { kind = 'error'; text = `Task завершён: failed. ${task.error_message || ''}` }
    else if (stateName === 'canceled') text = 'Task завершён: canceled.'
    else if (stateName === 'unknown') { kind = 'warn'; text = 'Task в состоянии unknown: исход не подтверждён; автоповтор не выполняется.' }
    else if (stateName === 'disconnected') { kind = 'warn'; text = 'Task в состоянии disconnected: соединение прервано; автоповтор не выполняется.' }
    else text = `Task в состоянии ${redactUiText(stateName, 40)}.`
  } else return null
  return h(doc, 'div', { class: `task-status-inner status-${kind}` }, [
    svgIcon(doc, kind === 'ok' ? 'check' : 'info'),
    h(doc, 'span', { text: redactUiText(text, 600) }),
  ])
}

function composerAvailability(state, entry) {
  if (!state.selectedRef) return { allowed: false, reason: 'Сессия не выбрана', canType: false, capability: { supported: false }, blocker: null }
  if (state.knownDenied[state.selectedKey]) {
    return { allowed: false, reason: state.knownDenied[state.selectedKey], canType: false, capability: { supported: true }, blocker: null }
  }
  if (state.knownUnsupported[state.selectedKey]) {
    return { allowed: false, reason: state.knownUnsupported[state.selectedKey], canType: false, capability: { supported: true }, blocker: null }
  }
  const capability = capabilityFor(entry, 'session.send')
  if (!capability.supported) {
    return { allowed: false, reason: capability.reason, canType: false, capability, blocker: null }
  }
  // Blocking depends on the exact draft payload, not the whole session: a
  // different task is allowed while one unresolved payload stays fail-closed.
  const blocker = blockerForDraft(state, state.selectedRef, state.draft.trim())
  const check = canSendTask(state, entry)
  return { ...check, canType: true, capability, blocker }
}

export function renderComposer(refs, state, entry, handlers) {
  const availability = composerAvailability(state, entry)
  const capability = availability.capability
  if (refs.composerInput.value !== state.draft) {
    if (document.activeElement !== refs.composerInput || state.draft === '' || state.submitting) {
      refs.composerInput.value = state.draft
    }
  }
  refs.composerInput.disabled = !availability.canType
  refs.composerInput.placeholder = !state.selectedRef
    ? 'Сначала выберите сессию'
    : !capability.supported
      ? 'Сессия доступна только для чтения'
      : availability.canType
        ? 'Напишите агенту…'
        : 'Отправка для этой сессии недоступна'
  let permissionText = 'Разрешение проверит Core'
  let permissionClass = 'pill info'
  if (!state.selectedRef) { permissionText = 'Нет сессии'; permissionClass = 'pill muted' }
  else if (!capability.supported) { permissionText = 'Только чтение: session.send не подтверждён'; permissionClass = 'pill warn' }
  else if (state.knownDenied[state.selectedKey]) { permissionText = 'Отправка запрещена Core'; permissionClass = 'pill error' }
  else if (state.knownUnsupported[state.selectedKey]) { permissionText = 'Отправка не поддерживается'; permissionClass = 'pill warn' }
  else if (state.submitting) { permissionText = 'Отправка…'; permissionClass = 'pill info' }
  else if (availability.blocker) { permissionText = 'Повтор заблокирован'; permissionClass = 'pill warn' }
  refs.permissionPill.className = permissionClass
  refs.permissionPill.textContent = permissionText
  refs.modePill.textContent = capability.supported ? 'Явная отправка' : 'Только чтение'
  refs.modePill.className = capability.supported ? 'pill ok' : 'pill muted'
  refs.sendButton.disabled = !availability.allowed
  refs.sendButton.title = availability.allowed ? 'Отправить задачу (Ctrl+Enter)' : availability.reason
  refs.sendButton.setAttribute('aria-label', availability.allowed ? 'Отправить задачу' : `Отправка недоступна: ${availability.reason}`)
  let hint = availability.allowed ? 'Ctrl+Enter — отправить' : availability.reason
  if (availability.blocker && availability.canType && !state.submitting) hint = `${availability.reason}. Измените текст для нового запроса.`
  refs.composerHint.textContent = redactUiText(hint, 180)
  const statusNode = taskStatusNode(document, state)
  refs.taskStatus.hidden = !statusNode
  setChildren(refs.taskStatus, statusNode ? [statusNode] : [])
}

export function renderBanner(refs, state) {
  let text = ''
  if (state.networkError) text = state.networkError
  else if (state.inventoryError) text = state.inventoryError
  else if (state.phase === 'error') text = 'Core недоступен или вернул ошибку. Проверьте подключение и повторите вход.'
  refs.banner.hidden = !text
  refs.banner.textContent = text
}

export function renderConnection(refs, state) {
  let label = 'Не выполнен вход'
  let cls = 'login'
  if (state.phase === 'loading') { label = 'Подключение к Core…'; cls = 'loading' }
  else if (state.phase === 'ready') { label = 'Core доступен'; cls = 'ok' }
  else if (state.phase === 'error') { label = 'Core недоступен'; cls = 'error' }
  refs.connection.className = `conn-status conn-${cls}`
  const labelNode = refs.connection.children[1]
  if (labelNode) labelNode.textContent = label
}

const INSPECTOR_TABS = [
  ['session', 'Сессия'],
  ['context', 'Контекст'],
  ['project', 'Проект'],
  ['access', 'Состояние и доступ'],
  ['activity', 'Активность'],
  ['models', 'Модели'],
  ['cancel', 'Отмена задачи'],
  ['permissions', 'Разрешения и события'],
]

function kv(doc, label, value) {
  return h(doc, 'div', { class: 'kv' }, [
    h(doc, 'div', { class: 'kv-label', text: label }),
    h(doc, 'div', { class: 'kv-value', text: value === undefined || value === null || value === '' ? '—' : redactUiText(String(value), 500) }),
  ])
}

function capabilityList(doc, entry) {
  if (!entry) return [h(doc, 'div', { class: 'empty-hint', text: 'Сессия не выбрана.' })]
  const caps = Array.isArray(entry.capabilities) ? entry.capabilities : []
  if (!caps.length) return [h(doc, 'div', { class: 'empty-hint', text: 'API не вернул capabilities для этой установки.' })]
  return caps.map(cap => h(doc, 'div', { class: 'cap-row' }, [
    h(doc, 'span', { class: 'cap-name', text: redactUiText(cap?.name, 60) }),
    h(doc, 'span', { class: `pill ${cap?.supported ? 'ok' : 'warn'}`, text: cap?.supported ? 'подтверждено' : 'не поддержано' }),
    !cap?.supported && cap?.reason ? h(doc, 'div', { class: 'cap-reason', text: redactUiText(cap.reason, 200) }) : null,
  ]))
}

function renderInspectorBody(doc, state, entry) {
  const ref = state.selectedRef
  if (!ref) return [h(doc, 'div', { class: 'empty-hint', text: 'Выберите сессию, чтобы увидеть контекст.' })]
  const tab = state.inspectorTab
  if (tab === 'session') {
    return [
      kv(doc, 'environment_id', ref.installation.environment_id),
      kv(doc, 'engine_id', ref.installation.engine_id),
      kv(doc, 'installation_id', ref.installation.installation_id),
      kv(doc, 'native_session_id', ref.native_session_id),
      kv(doc, 'project_id', ref.project_id ?? '—'),
      kv(doc, 'registry state', entry?.registry?.state ?? '—'),
      h(doc, 'div', { class: 'inspector-note', text: 'Адрес сессии сравнивается целиком. Одинаковый native_session_id в другой установке — другая сессия.' }),
    ]
  }
  if (tab === 'context') {
    const history = state.history
    return [
      kv(doc, 'history status', history.status),
      kv(doc, 'source', history.source),
      kv(doc, 'messages', String(history.messages?.length ?? 0)),
      kv(doc, 'truncated', history.truncated ? 'да' : 'нет'),
      h(doc, 'div', { class: 'inspector-subtitle', text: 'Capabilities установки' }),
      ...capabilityList(doc, entry),
      h(doc, 'div', { class: 'inspector-note', text: 'История и метаданные показываются раздельно; события и метаданные не реконструируют транскрипт.' }),
    ]
  }
  if (tab === 'project') {
    const project = ref.project_id
    return [
      kv(doc, 'project_id', project ?? '—'),
      kv(doc, 'environment_id', ref.installation.environment_id),
      kv(doc, 'installation_id', ref.installation.installation_id),
      kv(doc, 'project rows', String(state.inventory.projects.filter(item => item?.id === project).length)),
      h(doc, 'div', { class: 'inspector-note', text: 'Проект — метаданные движка. R9 не создаёт проекты и не меняет файлы проекта.' }),
    ]
  }
  if (tab === 'access') {
    const env = state.inventory.environments.find(item => item?.id === ref.installation.environment_id)
    const meta = state.inventory.meta
    const caps = Array.isArray(state.inventory.capabilities?.items) ? state.inventory.capabilities.items : []
    return [
      kv(doc, 'environment state', env?.state ?? 'неизвестно'),
      kv(doc, 'environment kind', env?.kind ?? '—'),
      kv(doc, 'runtimes origin', state.inventory.runtimes?.origin ?? '—'),
      kv(doc, 'runtime control', state.inventory.runtimes?.control ?? '—'),
      kv(doc, 'API capabilities', caps.map(item => item?.name).filter(Boolean).join(', ') || '—'),
      kv(doc, 'native live', meta?.nativeLive ?? 'NOT_VERIFIED'),
      kv(doc, 'controller', meta?.controller ?? 'UNSUPPORTED'),
      kv(doc, 'bridge', meta?.bridge ?? 'NOT_INSTALLED'),
      h(doc, 'div', { class: 'inspector-note', text: 'Реальный native runtime, SSH и контейнеры в R9 не проверялись. R8a Issue #18 остаётся OPEN.' }),
    ]
  }
  if (tab === 'activity') {
    const observer = state.observer
    const activity = state.activity
    const canAttach = observer.status !== 'attaching' && observer.status !== 'attached'
    return [
      h(doc, 'div', { class: 'inspector-actions' }, [
        h(doc, 'button', {
          type: 'button',
          class: 'ghost-btn',
          text: 'Наблюдать (observe)',
          disabled: !canAttach,
          on: { click: () => state.handlers?.observerAttach?.() },
        }),
        h(doc, 'button', {
          type: 'button',
          class: 'ghost-btn',
          text: 'Опросить',
          disabled: !['attached', 'paused'].includes(observer.status),
          on: { click: () => state.handlers?.observerPoll?.() },
        }),
        h(doc, 'button', {
          type: 'button',
          class: 'ghost-btn',
          text: 'Отсоединить',
          disabled: !observer.attachmentId && observer.status !== 'error',
          on: { click: () => state.handlers?.observerDetach?.() },
        }),
        h(doc, 'button', {
          type: 'button',
          class: 'ghost-btn',
          text: 'Обновить события',
          on: { click: () => state.handlers?.refreshEvents?.() },
        }),
      ]),
      kv(doc, 'observer state', `${observer.status}${observer.attachmentId ? ` · ${observer.attachmentId}` : ''}`),
      observer.reason ? h(doc, 'div', { class: 'inspector-note', text: redactUiText(observer.reason, 300) }) : null,
      observer.error ? h(doc, 'div', { class: 'inspector-error', text: redactUiText(observer.error.message, 300) }) : null,
      h(doc, 'div', { class: 'inspector-note', text: 'Только observe: R9 не управляет внешним агентом или контейнером и не останавливает их при detach.' }),
      h(doc, 'div', { class: 'inspector-subtitle', text: `События наблюдения (${observer.events?.length ?? 0})` }),
      ...(observer.events?.length
        ? observer.events.slice(0, 20).map(event => h(doc, 'div', { class: 'event-row' }, [
            h(doc, 'span', { class: 'event-kind', text: redactUiText(event.kind || event.type || 'event', 40) }),
            h(doc, 'span', { class: 'event-text', text: redactUiText(event.summary || event.text || event.event_id || 'событие без текста', 180) }),
          ]))
        : [h(doc, 'div', { class: 'empty-hint', text: 'Событий наблюдения пока нет.' })]),
      h(doc, 'div', { class: 'inspector-subtitle', text: 'События Core по сессии (bounded)' }),
      activity.error ? h(doc, 'div', { class: 'inspector-error', text: redactUiText(activity.error.message, 300) }) : null,
      activity.gap ? h(doc, 'div', { class: 'inspector-note', text: 'В журнале событий есть разрыв (gap); показано доступное окно.' }) : null,
      ...(activity.events?.length
        ? activity.events.slice(0, 20).map(event => h(doc, 'div', { class: 'event-row' }, [
            h(doc, 'span', { class: 'event-kind', text: redactUiText(event.event_type || event.kind || event.type || 'event', 40) }),
            h(doc, 'span', { class: 'event-text', text: redactUiText(event.task_id || event.event_id || 'событие', 140) }),
          ]))
        : [h(doc, 'div', { class: 'empty-hint', text: activity.status === 'loading' ? 'Загрузка событий…' : 'События не загружены или отсутствуют.' })]),
    ]
  }
  if (tab === 'models') {
    const models = state.inventory.models
    const section = state.inventory.sections.models
    const supported = models?.supported === true
    return [
      notice(doc, 'warn', supported ? 'Список моделей' : 'Выбор модели не поддерживается', models?.reason || section?.reason || 'Адаптеры не предоставляют проверяемый список моделей.'),
      kv(doc, 'status', supported ? 'supported' : 'UNSUPPORTED'),
      h(doc, 'div', { class: 'inspector-note', text: 'R9 не показывает фиктивный model picker. Используется нативная модель сессии; выбор модели через API не подтверждён.' }),
      ...(supported && Array.isArray(models.items) ? models.items.map(item => kv(doc, 'model', item?.id ?? item?.name ?? '—')) : []),
    ]
  }
  if (tab === 'cancel') {
    return [
      notice(doc, 'warn', 'Отмена задачи не поддерживается', 'POST /v1/tasks/{id}/cancel возвращает typed UNSUPPORTED и не меняет Task. Нативный cancel не подтверждён ни одним адаптером.'),
      kv(doc, 'selected task', state.selectedTask?.task?.task_id ?? '—'),
      kv(doc, 'state', state.selectedTask?.state ?? '—'),
      h(doc, 'div', { class: 'inspector-note', text: 'Кнопка отмены намеренно не создаётся: R9 не имитирует native cancel.' }),
    ]
  }
  if (tab === 'permissions') {
    const approvals = state.approvals
    const questions = state.questions
    const list = (title, section, emptyText) => [
      h(doc, 'div', { class: 'inspector-subtitle', text: title }),
      section.error ? h(doc, 'div', { class: 'inspector-error', text: redactUiText(section.error.message, 260) }) : null,
      ...(section.items?.length
        ? section.items.map(item => h(doc, 'div', { class: 'approval-row' }, [
            h(doc, 'div', { class: 'approval-top' }, [
              h(doc, 'span', { class: 'event-kind', text: redactUiText(item.id, 60) }),
              h(doc, 'span', { class: `pill ${item.state === 'pending' ? 'warn' : 'muted'}`, text: redactUiText(item.state || 'unknown', 40) }),
            ]),
            h(doc, 'div', { class: 'approval-action', text: redactUiText(item.action || '', 180) }),
            item.decision ? h(doc, 'div', { class: 'approval-meta', text: `decision: ${redactUiText(item.decision, 60)}` }) : null,
            item.answer ? h(doc, 'div', { class: 'approval-meta', text: `answer: ${redactUiText(item.answer, 120)}` }) : null,
            h(doc, 'div', { class: 'approval-meta', text: `native_applied: ${item.native_applied === true ? 'true' : 'false'}` }),
          ]))
        : [h(doc, 'div', { class: 'empty-hint', text: section.status === 'loading' ? 'Загрузка…' : emptyText })]),
    ]
    return [
      h(doc, 'div', { class: 'inspector-actions' }, [
        h(doc, 'button', {
          type: 'button',
          class: 'ghost-btn',
          text: 'Обновить разрешения и события',
          on: { click: () => state.handlers?.refreshApprovals?.() },
        }),
      ]),
      h(doc, 'div', { class: 'inspector-note', text: 'Показаны только fixture-записи, привязанные к точному адресу сессии. Native approvals NOT VERIFIED; R9 не эмулирует живые разрешения и не применяет их к агенту.' }),
      ...list('Fixture approvals', approvals, 'Fixture approvals для этой сессии отсутствуют.'),
      ...list('Fixture questions', questions, 'Fixture questions для этой сессии отсутствуют.'),
    ]
  }
  return []
}

export function renderInspector(refs, state, entry) {
  refs.inspector.hidden = !state.inspectorOpen || state.phase === 'login'
  setChildren(refs.inspectorTabs, INSPECTOR_TABS.map(([id, label]) => h(document, 'button', {
    type: 'button',
    class: `tab-btn${state.inspectorTab === id ? ' is-active' : ''}`,
    text: label,
    attrs: { role: 'tab', 'aria-selected': state.inspectorTab === id ? 'true' : 'false' },
    on: {
      click: () => {
        state.inspectorTab = id
        renderInspector(refs, state, entry)
        state.handlers?.ensureTabData?.()
      },
    },
  })))
  setChildren(refs.inspectorBody, renderInspectorBody(document, state, entry))
}

export function renderLogin(refs, state) {
  const locked = state.phase === 'login'
  refs.loginScreen.hidden = !locked
  refs.loginError.hidden = !state.loginError
  refs.loginError.textContent = state.loginError || ''
  refs.loginSubmit.disabled = state.phase === 'loading'
  refs.loginSubmit.textContent = state.phase === 'loading' ? 'Проверка…' : 'Войти'
}

export function renderAll(refs, state, { entry, handlers, onCopy } = {}) {
  refs.root.dataset.theme = state.theme
  refs.root.dataset.density = state.density
  refs.root.dataset.phase = state.phase
  refs.root.className = `r9-shell${state.sidebarOpen ? '' : ' sidebar-collapsed'}${state.inspectorOpen ? ' inspector-open' : ''}`
  state.handlers = handlers || state.handlers || {}
  renderLogin(refs, state)
  renderConnection(refs, state)
  renderBanner(refs, state)
  renderSessionLists(refs, state, handlers || {})
  renderHeader(refs, state, entry)
  renderTranscript(refs, state, entry, { onCopy, handlers })
  renderComposer(refs, state, entry, handlers)
  renderInspector(refs, state, entry)
  const themeIcon = THEME_ICONS[state.theme] || 'moon'
  setChildren(refs.themeButton, [svgIcon(document, themeIcon)])
  refs.densityButton.title = state.density === 'compact' ? 'Плотность: компактная' : 'Плотность: обычная'
  refs.densityButton.setAttribute('aria-label', refs.densityButton.title)
  refs.search.value = state.search
}
