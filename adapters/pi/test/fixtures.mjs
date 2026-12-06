// Fixture SDK совместимого Pi SessionManager: читает JSONL из temp root.
import { readdirSync, readFileSync, statSync } from 'node:fs'
import { join } from 'node:path'

export function parseEntries(text) {
  return text.split('\n').filter(Boolean).map(line => JSON.parse(line))
}

function walk(dir) {
  const files = []
  for (const name of readdirSync(dir)) {
    const path = join(dir, name)
    const stat = statSync(path)
    if (stat.isDirectory()) files.push(...walk(path))
    else if (name.endsWith('.jsonl')) files.push(path)
  }
  return files
}

function buildTree(entries) {
  const byId = new Map(entries.map(entry => [entry.id, { entry, children: [] }]))
  const roots = []
  for (const node of byId.values()) {
    if (node.entry.parentId && byId.has(node.entry.parentId)) byId.get(node.entry.parentId).children.push(node)
    else roots.push(node)
  }
  return roots
}

function contextMessages(entries, leafId) {
  let leaf = leafId ? entries.find(entry => entry.id === leafId) : entries[entries.length - 1]
  const path = []
  const byId = new Map(entries.map(entry => [entry.id, entry]))
  while (leaf) {
    path.push(leaf)
    leaf = leaf.parentId ? byId.get(leaf.parentId) : null
  }
  return path.reverse()
    .filter(entry => entry.type === 'message')
    .map(entry => entry.message)
}

export class SessionManager {
  #entries
  constructor(entries = []) { this.#entries = entries }

  static async listAll(root) {
    return walk(root).map(path => {
      let entries
      try { entries = parseEntries(readFileSync(path, 'utf8')) } catch { return null }
      const header = entries.find(entry => entry.type === 'session')
      if (!header) return null
      const messages = entries.filter(entry => entry.type === 'message')
      return {
        path,
        id: header.id,
        cwd: header.cwd ?? '',
        created: new Date(header.timestamp),
        modified: new Date(entries[entries.length - 1]?.timestamp ?? header.timestamp),
        messageCount: messages.length,
        firstMessage: 'first',
        allMessagesText: '',
      }
    }).filter(Boolean)
  }

  static open(path) {
    return new SessionManager(parseEntries(readFileSync(path, 'utf8')).filter(entry => entry.type !== 'session'))
  }

  getEntries() { return this.#entries.slice() }
  getTree() { return buildTree(this.#entries) }
  getLeafId() { return this.#entries[this.#entries.length - 1]?.id ?? null }
  getHeader() { return this.#entries[0] ?? null }
}

export function buildSessionContext(entries, leafId) {
  return { messages: contextMessages(entries, leafId) }
}

export const sdk = { SessionManager, buildSessionContext }
