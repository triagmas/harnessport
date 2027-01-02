// Нормализация Pi SessionManager/JSONL в v1 SessionRef/историю.
// Ветвление сохраняется: entries несут parentId, дерево не схлопывается.

import { createHash } from 'node:crypto'

export const ENGINE_ID = 'pi'
export const HISTORY_SCHEMA = 'harnessport.history.v1'

export function sessionRef({ environmentId, installationId, nativeSessionId, projectId = null }) {
  if (typeof environmentId !== 'string' || environmentId.length === 0) {
    throw new Error('sessionRef: environmentId обязателен')
  }
  if (typeof nativeSessionId !== 'string' || nativeSessionId.length === 0) {
    throw new Error('sessionRef: nativeSessionId обязателен')
  }
  return {
    installation: { environment_id: environmentId, engine_id: ENGINE_ID, installation_id: installationId },
    native_session_id: nativeSessionId,
    project_id: projectId ?? null,
  }
}

export function normalizeSessions(rawSessions, { environmentId, installationId }) {
  const seen = new Map()
  for (const raw of rawSessions ?? []) {
    const id = raw?.id ?? raw?.native_session_id
    if (typeof id !== 'string' || id.length === 0) continue
    const ref = sessionRef({ environmentId, installationId, nativeSessionId: id, projectId: raw.cwd || null })
    const key = JSON.stringify([ref.installation.environment_id, ref.installation.engine_id,
      ref.installation.installation_id, ref.native_session_id])
    if (seen.has(key)) continue
    seen.set(key, {
      ...ref,
      name: typeof raw.name === 'string' ? raw.name : null,
      cwd: typeof raw.cwd === 'string' ? raw.cwd : null,
      message_count: Number.isInteger(raw.messageCount) ? raw.messageCount : null,
      parent_session_path: typeof raw.parentSessionPath === 'string' ? raw.parentSessionPath : null,
      created: raw.created instanceof Date ? raw.created.toISOString() : raw.created ?? null,
      modified: raw.modified instanceof Date ? raw.modified.toISOString() : raw.modified ?? null,
    })
  }
  return [...seen.values()]
}

function textFromContent(content) {
  if (typeof content === 'string') return content
  if (!Array.isArray(content)) return ''
  return content
    .filter(block => block?.type === 'text' && typeof block.text === 'string')
    .map(block => block.text)
    .join('\n')
}

/** Сообщение Pi → v1 history message. Tool/thinking не выдаём за текст. */
export function normalizeEntry(entry) {
  if (entry?.type !== 'message' || !entry.message) return null
  const message = entry.message
  const role = message.role === 'user' ? 'user' : message.role === 'assistant' ? 'assistant' : null
  if (!role) return null
  const text = textFromContent(message.content)
  return {
    id: entry.id,
    parent_id: entry.parentId ?? null,
    role,
    blocks: text.length > 0 ? [{ type: 'text', text }] : [],
    timestamp: entry.timestamp ?? null,
  }
}

/** Дерево Pi → плоский список с parentId и branch-маркерами. */
export function normalizeTree(tree) {
  const nodes = []
  const stack = []
  const roots = tree ?? []
  for (let index = roots.length - 1; index >= 0; index -= 1) stack.push([roots[index], 0])
  while (stack.length > 0) {
    const [node, depth] = stack.pop()
    if (!node?.entry) continue
    if (node.entry.type === 'session') {
      const children = node.children ?? []
      for (let index = children.length - 1; index >= 0; index -= 1) stack.push([children[index], depth])
      continue
    }
    nodes.push({
      id: node.entry.id,
      parent_id: node.entry.parentId ?? null,
      type: node.entry.type,
      depth,
      label: node.label ?? null,
      children: (node.children ?? []).length,
    })
    const children = node.children ?? []
    for (let index = children.length - 1; index >= 0; index -= 1) stack.push([children[index], depth + 1])
  }
  return nodes
}

export function buildHistory({ entries, tree, leafId, contextMessages, installationId, environmentId, nativeSessionId, cwd }) {
  const byId = new Map((entries ?? []).filter(entry => typeof entry?.id === 'string').map(entry => [entry.id, entry]))
  const leaf = leafId ? byId.get(leafId) : entries?.[entries.length - 1]
  if (leafId && !leaf) {
    const error = new Error(`Pi leaf ${leafId} не найден`)
    error.code = 'SESSION_NOT_FOUND'
    throw error
  }
  const path = []
  const seen = new Set()
  for (let current = leaf; current; current = current.parentId ? byId.get(current.parentId) : null) {
    if (seen.has(current.id)) {
      const error = new Error('Pi session содержит цикл parentId')
      error.code = 'INCOMPATIBLE_VERSION'
      throw error
    }
    seen.add(current.id)
    path.push(current)
  }
  path.reverse()
  const source = path.length > 0
    ? path.filter(entry => entry.type === 'message').map(entry => ({
        id: entry.id,
        role: entry.message?.role,
        content: entry.message?.content,
        parentId: entry.parentId ?? null,
        timestamp: entry.timestamp ?? null,
      }))
    : (contextMessages ?? []).map(raw => ({
        id: raw?.id,
        role: raw?.role,
        content: raw?.content,
        parentId: raw?.parentId ?? null,
        timestamp: raw?.timestamp ?? null,
      }))
  const messages = source.flatMap((raw, ordinal) => {
    if (typeof raw.id !== 'string' || raw.id.length === 0) {
      const error = new Error('Pi history message без id')
      error.code = 'INCOMPATIBLE_VERSION'
      throw error
    }
    const role = raw.role === 'user' ? 'user' : raw.role === 'assistant' ? 'assistant' : null
    if (!role) return []
    const text = textFromContent(raw.content)
    if (text.length === 0) return []
    return [{
      id: raw.id,
      parent_id: raw.parentId,
      ordinal,
      role,
      blocks: [{ type: 'text', text }],
      timestamp: raw.timestamp,
    }]
  })
  const normalizedTree = normalizeTree(tree)
  return {
    schema: HISTORY_SCHEMA,
    session_ref: sessionRef({ environmentId, installationId, nativeSessionId, projectId: cwd ?? null }),
    leaf_id: leafId ?? null,
    entries: (entries ?? []).map(entry => ({
      id: entry.id,
      parent_id: entry.parentId ?? null,
      type: entry.type,
      timestamp: entry.timestamp ?? null,
      message: entry.type === 'message' ? normalizeEntry(entry) : null,
    })),
    tree: normalizedTree,
    branches: normalizedTree.filter(node => node.children > 1),
    messages,
  }
}

/** Opaque snapshot cursor: entry id + file generation anchor. */
export function watchAnchor(info) {
  return [info?.dev ?? '', info?.ino ?? '', Math.round(info?.birthtime_ms ?? 0), info?.id ?? ''].join(':')
}

export function encodeCursor(entryId, anchor, prefix) {
  return Buffer.from(JSON.stringify({ id: entryId, anchor, prefix }), 'utf8').toString('base64url')
}

function prefixFingerprint(entries, index) {
  const hash = createHash('sha256')
  for (let i = 0; i <= index; i += 1) hash.update(JSON.stringify(entries[i]))
  return hash.digest('hex')
}

function decodeCursor(cursor) {
  try {
    const value = JSON.parse(Buffer.from(cursor, 'base64url').toString('utf8'))
    return typeof value?.id === 'string' && typeof value?.anchor === 'string'
      && typeof value?.prefix === 'string' ? value : null
  } catch {
    return null
  }
}

/** Снимок новых message-записей после cursor (read-only poll, не live bridge). */
export function normalizeWatch({ entries, cursor, maxEvents, sessionRef: ref, cwd, anchor = '' }) {
  const decoded = cursor ? decodeCursor(cursor) : null
  const index = decoded ? entries.findIndex(entry => entry.id === decoded.id) : -1
  const prefix = index >= 0 ? prefixFingerprint(entries, index) : null
  if (cursor && (!decoded || decoded.anchor !== anchor || index < 0 || decoded.prefix !== prefix)) {
    return {
      events: [],
      cursor,
      gap: 'CURSOR_GAP',
      mode: 'file-snapshot',
      incomplete: true,
      cwd: cwd ?? null,
    }
  }
  const start = decoded ? index + 1 : 0
  const events = []
  let last = decoded?.id ?? null
  let lastIndex = decoded ? index : -1
  for (let i = start; i < entries.length; i += 1) {
    const entry = entries[i]
    const message = normalizeEntry(entry)
    if (!message) continue
    events.push({
      type: 'message',
      session_ref: ref,
      id: entry.id,
      parent_id: entry.parentId ?? null,
      role: message.role,
      blocks: message.blocks,
      timestamp: entry.timestamp ?? null,
      mode: 'file-snapshot',
    })
    last = entry.id
    lastIndex = i
    if (events.length >= maxEvents) break
  }
  return {
    events,
    cursor: last ? encodeCursor(last, anchor, prefixFingerprint(entries, lastIndex)) : cursor ?? null,
    bounded: { max_events: maxEvents },
    mode: 'file-snapshot',
    incomplete: false,
    cwd: cwd ?? null,
  }
}
