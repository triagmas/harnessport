// Загрузка существующего Pi SDK и bounded read-only чтение JSONL.
// SDK используется только для open()/buildSessionContext после собственной
// проверки файла; каталоги SDK не сканирует.
import { closeSync, existsSync, openSync, readSync, readdirSync, realpathSync, statSync } from 'node:fs'
import { homedir } from 'node:os'
import { join, resolve, sep } from 'node:path'
import { pathToFileURL } from 'node:url'

export const SUPPORTED_SESSION_VERSION = 3
export const LIMITS = {
  max_files: 5000,
  max_dirs: 1000,
  max_depth: 3,
  max_file_bytes: 64 * 1024 * 1024,
  max_header_bytes: 64 * 1024,
  max_entries: 5000,
  max_tree_nodes: 10000,
  max_messages: 2000,
}

export class PiSdkError extends Error {
  constructor(code, message) {
    super(message)
    this.name = 'PiSdkError'
    this.code = code
  }
}

function isPathSpecifier(value) {
  return value.startsWith('.') || value.startsWith('/') || /^[A-Za-z]:[\\/]/.test(value)
}

export function defaultSdkCandidates() {
  const home = homedir()
  const candidates = [join(home, '.local/lib/node_modules/@earendil-works/pi-coding-agent/dist/index.js')]
  if (process.env.APPDATA) candidates.push(join(process.env.APPDATA, 'npm/node_modules/@earendil-works/pi-coding-agent/dist/index.js'))
  if (process.env.LOCALAPPDATA) candidates.push(join(process.env.LOCALAPPDATA, 'npm/node_modules/@earendil-works/pi-coding-agent/dist/index.js'))
  return candidates
}

export async function loadPiSdk({ specifier = process.env.HARNESSPORT_PI_SDK, candidates = defaultSdkCandidates() } = {}) {
  const attempts = []
  const load = target => import(isPathSpecifier(target) ? pathToFileURL(resolve(target)).href : target)
  const targets = specifier ? [specifier] : ['@earendil-works/pi-coding-agent']
  for (const target of targets) {
    try {
      return validateSdk(await load(target), target)
    } catch (error) {
      if (error instanceof PiSdkError) throw error
      attempts.push(`${target}: ${error?.code ?? error?.message ?? error}`)
    }
  }
  if (!specifier) {
    for (const candidate of candidates) {
      if (!existsSync(candidate)) continue
      try {
        return validateSdk(await load(candidate), candidate)
      } catch (error) {
        if (error instanceof PiSdkError) throw error
        attempts.push(`${candidate}: ${error?.code ?? error?.message ?? error}`)
      }
    }
  }
  throw new PiSdkError('NOT_INSTALLED', `Pi SDK не найден (${attempts.join('; ') || 'нет путей'})`)
}

export function validateSdk(module, source) {
  const SessionManager = module?.SessionManager
  if (typeof SessionManager?.open !== 'function') {
    throw new PiSdkError('INCOMPATIBLE_VERSION', `Pi SDK ${source}: нет SessionManager.open`)
  }
  const version = module?.CURRENT_SESSION_VERSION
  if (version !== undefined && version !== SUPPORTED_SESSION_VERSION) {
    throw new PiSdkError('INCOMPATIBLE_VERSION', `Pi SDK ${source}: session version ${version}, поддерживается ${SUPPORTED_SESSION_VERSION}`)
  }
  return { module, SessionManager, source, buildSessionContext: module?.buildSessionContext }
}

export class PiSessionSource {
  #sdk
  #root
  #realRoot = null
  #index = null
  #skipped = null

  constructor({ sdk, sessionsRoot }) {
    this.#sdk = sdk
    this.#root = resolve(sessionsRoot)
  }

  get root() { return this.#root }

  skipped() { return { ...(this.#skipped ?? { malformed: 0, symlink: 0, oversized: 0, nested: 0 }) } }

  #assertReady() {
    if (!existsSync(this.#root)) throw new PiSdkError('NOT_INSTALLED', `каталог сессий Pi не найден: ${this.#root}`)
    this.#realRoot ??= realpathSync(this.#root)
  }

  #contained(file) {
    const real = realpathSync(file)
    const root = this.#realRoot
    const prefix = root.endsWith(sep) ? root : root + sep
    return process.platform === 'win32'
      ? real.toLowerCase().startsWith(prefix.toLowerCase())
      : real.startsWith(prefix)
  }

  #scanFile(path) {
    const real = realpathSync(path)
    if (!this.#contained(real)) return null
    const stat = statSync(real)
    if (!stat.isFile()) return null
    if (stat.size > LIMITS.max_file_bytes) { this.#skipped.oversized += 1; return null }
    const fd = openSync(real, 'r')
    try {
      const buffer = Buffer.alloc(Math.min(stat.size, LIMITS.max_header_bytes))
      const read = readSync(fd, buffer, 0, buffer.length, 0)
      const line = buffer.subarray(0, read).toString('utf8').split('\n')[0]
      let header
      try { header = JSON.parse(line) } catch { this.#skipped.malformed += 1; return null }
      if (header?.type !== 'session' || typeof header.id !== 'string' || header.id.length === 0) { this.#skipped.malformed += 1; return null }
      if (header.version !== SUPPORTED_SESSION_VERSION) {
        throw new PiSdkError('INCOMPATIBLE_VERSION', `сессия ${header.id}: version ${header.version}, поддерживается ${SUPPORTED_SESSION_VERSION}`)
      }
      return {
        path: real,
        id: header.id,
        cwd: typeof header.cwd === 'string' ? header.cwd : '',
        created: header.timestamp,
        modified: new Date(stat.mtimeMs).toISOString(),
        messageCount: null,
        firstMessage: '',
        size: stat.size,
        mtime_ms: stat.mtimeMs,
      }
    } finally {
      closeSync(fd)
    }
  }

  #walk(dir, depth, files, dirs) {
    if (dirs >= LIMITS.max_dirs) throw new PiSdkError('ENGINE_ERROR', 'превышен лимит каталогов Pi')
    const entries = readdirSync(dir, { withFileTypes: true })
    for (const entry of entries) {
      if (entry.isSymbolicLink()) { this.#skipped.symlink += 1; continue }
      const path = join(dir, entry.name)
      if (entry.isDirectory()) {
        if (depth >= LIMITS.max_depth) { this.#skipped.nested += 1; continue }
        if (this.#contained(path)) this.#walk(path, depth + 1, files, dirs + 1)
        continue
      }
      if (!entry.isFile() || !entry.name.endsWith('.jsonl')) continue
      if (files >= LIMITS.max_files) throw new PiSdkError('ENGINE_ERROR', 'превышен лимит файлов Pi')
      const info = this.#scanFile(path)
      if (info) files.push(info)
    }
  }

  async list() {
    this.#assertReady()
    this.#skipped = { malformed: 0, symlink: 0, oversized: 0, nested: 0 }
    const files = []
    this.#walk(this.#realRoot, 0, files, 0)
    const index = new Map()
    for (const info of files) {
      const existing = index.get(info.id)
      if (existing) existing.ambiguous = true
      else index.set(info.id, { info, ambiguous: false })
    }
    this.#index = index
    return files.filter(info => !index.get(info.id).ambiguous)
  }

  async #info(nativeSessionId) {
    await this.list()
    const entry = this.#index.get(nativeSessionId)
    if (!entry) throw new PiSdkError('SESSION_NOT_FOUND', `сессия Pi ${nativeSessionId} не найдена в разрешённом корне`)
    if (entry.ambiguous) throw new PiSdkError('ENGINE_ERROR', `сессия Pi ${nativeSessionId} неоднозначна: несколько файлов`)
    return entry.info
  }

  async #open(nativeSessionId) {
    const info = await this.#info(nativeSessionId)
    // Повторная проверка перед SDK: canonical path, size, identity, version.
    const current = this.#scanFile(info.path)
    if (!current || current.id !== info.id || current.size !== info.size) {
      throw new PiSdkError('SESSION_NOT_FOUND', `сессия ${nativeSessionId}: файл изменён/недоступен`)
    }
    const manager = this.#sdk.SessionManager.open(current.path, this.#root, current.cwd || undefined)
    return { info: current, manager }
  }

  #bounded(manager) {
    const entries = manager.getEntries?.() ?? []
    if (entries.length > LIMITS.max_entries) throw new PiSdkError('UNSUPPORTED', 'превышен лимит записей Pi')
    const tree = manager.getTree?.() ?? []
    if (tree.length > LIMITS.max_tree_nodes) throw new PiSdkError('UNSUPPORTED', 'превышен лимит дерева Pi')
    return { entries, tree }
  }

  async history(nativeSessionId, { leafId = null } = {}) {
    const { info, manager } = await this.#open(nativeSessionId)
    const { entries, tree } = this.#bounded(manager)
    const leaf = leafId ?? manager.getLeafId?.() ?? null
    if (leafId && !entries.some(entry => entry.id === leafId)) {
      throw new PiSdkError('SESSION_NOT_FOUND', `leaf ${leafId} не найден в сессии ${nativeSessionId}`)
    }
    let context
    if (typeof this.#sdk.buildSessionContext === 'function') {
      context = this.#sdk.buildSessionContext(entries, leaf)
    } else if (leafId) {
      throw new PiSdkError('UNSUPPORTED', 'SDK не поддерживает выбор leafId (нет buildSessionContext)')
    } else {
      context = manager.buildSessionContext?.() ?? { messages: [] }
    }
    return { info, entries, tree, leafId: leaf, contextMessages: context?.messages ?? [] }
  }

  async entries(nativeSessionId) {
    const { info, manager } = await this.#open(nativeSessionId)
    return { info, ...this.#bounded(manager) }
  }
}
