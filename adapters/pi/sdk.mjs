// Загрузка существующего Pi SDK и bounded read-only чтение JSONL.
// SDK используется только для open()/buildSessionContext после собственной
// проверки файла; каталоги SDK не сканирует.
import { closeSync, existsSync, fstatSync, opendirSync, openSync, readSync, realpathSync, statSync } from 'node:fs'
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
  max_entries_scanned: 20000,
  max_line_bytes: 1024 * 1024,
  max_tree_nodes: 10000,
  // Глубина parent/tree ограничена числом записей, а не 64: длинная
  // линейная сессия (>64 записей) валидна. Явный override сохраняется.
  max_tree_depth: 5000,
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
  #limits = LIMITS
  #opendir = opendirSync

  constructor({ sdk, sessionsRoot, limits = {}, opendir = opendirSync }) {
    this.#sdk = sdk
    this.#root = resolve(sessionsRoot)
    this.#limits = { ...LIMITS, ...limits }
    this.#opendir = opendir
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
    if (stat.size > this.#limits.max_file_bytes) { this.#skipped.oversized += 1; return null }
    const fd = openSync(real, 'r')
    try {
      const buffer = Buffer.alloc(Math.min(stat.size, this.#limits.max_header_bytes))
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
        dev: stat.dev,
        ino: stat.ino,
        birthtime_ms: stat.birthtimeMs,
      }
    } finally {
      closeSync(fd)
    }
  }

  #walk(dir, depth, state, files) {
    if (state.dirs >= this.#limits.max_dirs) {
      throw new PiSdkError('ENGINE_ERROR', 'превышен лимит каталогов Pi')
    }
    state.dirs += 1
    // Инкрементальное перечисление: не материализуем readdir целиком.
    const handle = this.#opendir(dir)
    try {
      for (;;) {
        const entry = handle.readSync()
        if (!entry) break
        state.entries += 1
        if (state.entries > this.#limits.max_entries_scanned) {
          throw new PiSdkError('ENGINE_ERROR', 'превышен лимит записей при обходе Pi')
        }
        if (entry.isSymbolicLink()) { this.#skipped.symlink += 1; continue }
        const path = join(dir, entry.name)
        if (entry.isDirectory()) {
          if (depth >= this.#limits.max_depth) { this.#skipped.nested += 1; continue }
          if (this.#contained(path)) this.#walk(path, depth + 1, state, files)
          continue
        }
        if (!entry.isFile() || !entry.name.endsWith('.jsonl')) continue
        state.candidates += 1
        if (state.candidates > this.#limits.max_files) {
          throw new PiSdkError('ENGINE_ERROR', 'превышен лимит файлов Pi')
        }
        const info = this.#scanFile(path)
        if (info) files.push(info)
      }
    } finally {
      handle.closeSync()
    }
  }

  async list() {
    this.#assertReady()
    this.#skipped = { malformed: 0, symlink: 0, oversized: 0, nested: 0 }
    const files = []
    this.#walk(this.#realRoot, 0, { dirs: 0, entries: 0, candidates: 0 }, files)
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

  #validateFile(info) {
    const fd = openSync(info.path, 'r')
    let fstat
    try {
      fstat = fstatSync(fd)
      if (!fstat.isFile()
        || fstat.dev !== info.dev || fstat.ino !== info.ino
        || fstat.size !== info.size
        || fstat.size > this.#limits.max_file_bytes) {
        throw new PiSdkError('SESSION_NOT_FOUND', `сессия ${info.id}: файл изменён или не regular file`)
      }
      const buffer = Buffer.alloc(fstat.size)
      let offset = 0
      while (offset < buffer.length) {
        const read = readSync(fd, buffer, offset, buffer.length - offset, offset)
        if (read <= 0) break
        offset += read
      }
      if (offset !== buffer.length) throw new PiSdkError('ENGINE_ERROR', `сессия ${info.id}: файл обрезан при чтении`)
      const after = fstatSync(fd)
      if (after.size !== fstat.size || after.mtimeMs !== fstat.mtimeMs) {
        throw new PiSdkError('SESSION_NOT_FOUND', `сессия ${info.id}: файл изменён во время чтения`)
      }
      const text = buffer.toString('utf8')
      const lines = text.split('\n')
      if (lines.length > 0 && lines[lines.length - 1] === '') lines.pop()
      if (lines.length === 0) throw new PiSdkError('ENGINE_ERROR', `сессия ${info.id}: пустой JSONL`)
      if (lines.length > this.#limits.max_entries) {
        throw new PiSdkError('UNSUPPORTED', `сессия ${info.id}: превышен лимит записей`)
      }
      const records = []
      for (const line of lines) {
        if (Buffer.byteLength(line, 'utf8') > this.#limits.max_line_bytes) {
          throw new PiSdkError('UNSUPPORTED', `сессия ${info.id}: слишком длинная запись`)
        }
        let record
        try { record = JSON.parse(line) } catch {
          throw new PiSdkError('ENGINE_ERROR', `сессия ${info.id}: повреждённый/обрезанный JSONL`)
        }
        records.push(record)
      }
      const header = records[0]
      if (header?.type !== 'session' || header.id !== info.id || header.version !== SUPPORTED_SESSION_VERSION) {
        throw new PiSdkError('INCOMPATIBLE_VERSION', `сессия ${info.id}: несовместимый header`)
      }
      const ids = new Set([header.id])
      for (const record of records.slice(1)) {
        if (typeof record?.id !== 'string' || record.id.length === 0 || ids.has(record.id)) {
          throw new PiSdkError('ENGINE_ERROR', `сессия ${info.id}: дубликат/отсутствует id записи`)
        }
        if (record.parentId !== null && typeof record.parentId !== 'string') {
          throw new PiSdkError('ENGINE_ERROR', `сессия ${info.id}: некорректный parentId`)
        }
        ids.add(record.id)
      }
      const parentById = new Map()
      for (const record of records.slice(1)) {
        if (record.parentId !== null && !ids.has(record.parentId)) {
          throw new PiSdkError('ENGINE_ERROR', `сессия ${info.id}: parentId не существует`)
        }
        if (record.parentId === record.id) {
          throw new PiSdkError('ENGINE_ERROR', `сессия ${info.id}: self-parent запрещён`)
        }
        parentById.set(record.id, record.parentId)
      }
      // Bounded ancestry: цикл или превышение глубины запрещены до SDK open.
      // Итеративно с memoization по глубине: без JS recursion и без O(n^2)
      // на длинной линейной сессии.
      const depths = new Map()
      for (const id of parentById.keys()) {
        if (depths.has(id)) continue
        const chain = []
        const seen = new Set()
        let current = id
        let base = 0
        for (;;) {
          if (current === null || current === undefined) { base = 0; break }
          if (depths.has(current)) { base = depths.get(current); break }
          if (seen.has(current)) {
            throw new PiSdkError('ENGINE_ERROR', `сессия ${info.id}: циклический parent graph`)
          }
          seen.add(current)
          chain.push(current)
          current = parentById.get(current) ?? null
        }
        let depth = base
        for (let index = chain.length - 1; index >= 0; index -= 1) {
          depth += 1
          if (depth > this.#limits.max_tree_depth) {
            throw new PiSdkError('UNSUPPORTED', `сессия ${info.id}: превышена глубина parent graph`)
          }
          depths.set(chain[index], depth)
        }
      }
      return { records: records.length, session_entries: records.length - 1 }
    } finally {
      closeSync(fd)
    }
  }

  async #open(nativeSessionId) {
    const info = await this.#info(nativeSessionId)
    // Повторная проверка перед SDK: canonical path, size, identity, version.
    const current = this.#scanFile(info.path)
    if (!current || current.id !== info.id || current.size !== info.size || current.dev !== info.dev || current.ino !== info.ino) {
      throw new PiSdkError('SESSION_NOT_FOUND', `сессия ${nativeSessionId}: файл изменён/недоступен`)
    }
    const validated = this.#validateFile(current)
    // Только валидированный bounded JSONL попадает в SDK open.
    const manager = this.#sdk.SessionManager.open(current.path, this.#root, current.cwd || undefined)
    return { info: current, manager, validated }
  }

  #bounded(manager, validated) {
    const entries = manager.getEntries?.() ?? []
    if (entries.length !== validated.session_entries) {
      throw new PiSdkError('ENGINE_ERROR', 'SDK вернул не то число записей, что валидировано')
    }
    if (entries.length > this.#limits.max_entries) throw new PiSdkError('UNSUPPORTED', 'превышен лимит записей Pi')
    const tree = manager.getTree?.() ?? []
    let nodes = 0
    // Итеративный обход: глубина ограничена max_tree_depth, но не должна
    // исчерпывать стек JS на длинной линейной ветке.
    const stack = []
    for (let index = tree.length - 1; index >= 0; index -= 1) stack.push([tree[index], 0])
    while (stack.length > 0) {
      const [node, depth] = stack.pop()
      if (!node?.entry) continue
      nodes += 1
      if (nodes > this.#limits.max_tree_nodes) throw new PiSdkError('UNSUPPORTED', 'превышен лимит дерева Pi')
      if (depth > this.#limits.max_tree_depth) throw new PiSdkError('UNSUPPORTED', 'превышена глубина дерева Pi')
      const children = node.children ?? []
      for (let index = children.length - 1; index >= 0; index -= 1) {
        stack.push([children[index], depth + 1])
      }
    }
    return { entries, tree }
  }

  async history(nativeSessionId, { leafId = null } = {}) {
    const { info, manager, validated } = await this.#open(nativeSessionId)
    const { entries, tree } = this.#bounded(manager, validated)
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
    if ((context?.messages ?? []).length > this.#limits.max_messages) {
      throw new PiSdkError('UNSUPPORTED', 'превышен лимит сообщений Pi')
    }
    return { info, entries, tree, leafId: leaf, contextMessages: context?.messages ?? [] }
  }

  async entries(nativeSessionId) {
    const { info, manager, validated } = await this.#open(nativeSessionId)
    return { info, ...this.#bounded(manager, validated) }
  }
}
