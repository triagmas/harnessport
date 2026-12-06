// Загрузка существующего Pi SDK (read-only). Никаких установок и записи в
// нативные каталоги: SessionManager.open только читает JSONL, append не вызываем.
import { existsSync, readdirSync, realpathSync } from 'node:fs'
import { homedir } from 'node:os'
import { join, resolve, sep } from 'node:path'
import { pathToFileURL } from 'node:url'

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
  const candidates = [
    join(home, '.local/lib/node_modules/@earendil-works/pi-coding-agent/dist/index.js'),
  ]
  if (process.env.APPDATA) {
    candidates.push(join(process.env.APPDATA, 'npm/node_modules/@earendil-works/pi-coding-agent/dist/index.js'))
  }
  if (process.env.LOCALAPPDATA) {
    candidates.push(join(process.env.LOCALAPPDATA, 'npm/node_modules/@earendil-works/pi-coding-agent/dist/index.js'))
  }
  return candidates
}

/** Загружает SDK: явный путь → package → известные штатные глобальные пути. */
export async function loadPiSdk({ specifier = process.env.HARNESSPORT_PI_SDK, candidates = defaultSdkCandidates() } = {}) {
  const attempts = []
  const load = async target => {
    const url = isPathSpecifier(target) ? pathToFileURL(resolve(target)).href : target
    return import(url)
  }
  const targets = []
  if (specifier) targets.push(specifier)
  else targets.push('@earendil-works/pi-coding-agent')
  for (const target of targets) {
    try {
      const module = await load(target)
      return validateSdk(module, target)
    } catch (error) {
      attempts.push(`${target}: ${error?.message ?? error}`)
    }
  }
  if (!specifier) {
    for (const candidate of candidates) {
      if (!existsSync(candidate)) continue
      try {
        const module = await load(candidate)
        return validateSdk(module, candidate)
      } catch (error) {
        attempts.push(`${candidate}: ${error?.message ?? error}`)
      }
    }
  }
  throw new PiSdkError('NOT_INSTALLED', `Pi SDK не найден (${attempts.join('; ') || 'нет путей'})`)
}

export function validateSdk(module, source) {
  const SessionManager = module?.SessionManager
  if (typeof SessionManager?.listAll !== 'function' || typeof SessionManager?.open !== 'function') {
    throw new PiSdkError('INCOMPATIBLE_VERSION', `Pi SDK ${source}: нет SessionManager.listAll/open`)
  }
  return { module, SessionManager, source }
}

export class PiSessionSource {
  #sdk
  #root
  #realRoot

  constructor({ sdk, sessionsRoot }) {
    this.#sdk = sdk
    this.#root = resolve(sessionsRoot)
    this.#realRoot = null
  }

  get root() { return this.#root }

  #assertReady() {
    if (!existsSync(this.#root)) {
      throw new PiSdkError('NOT_INSTALLED', `каталог сессий Pi не найден: ${this.#root}`)
    }
    this.#realRoot ??= realpathSync(this.#root)
  }

  #contained(file) {
    const real = realpathSync(file)
    const root = this.#realRoot ?? realpathSync(this.#root)
    const prefix = root.endsWith(sep) ? root : root + sep
    return process.platform === 'win32'
      ? real.toLowerCase().startsWith(prefix.toLowerCase())
      : real.startsWith(prefix)
  }

  async list() {
    this.#assertReady()
    const root = this.#realRoot
    const entries = readdirSync(root, { withFileTypes: true })
    const jsonl = entries.filter(entry => entry.isFile() && entry.name.endsWith('.jsonl'))
    let infos = []
    // Прямые .jsonl в корне читаем только если каждый канонически внутри root.
    if (jsonl.length > 0 && jsonl.every(entry => this.#contained(join(root, entry.name)))) {
      infos.push(...await this.#sdk.SessionManager.listAll(root))
    }
    // Проектные подкаталоги: канонизируем ДО вызова SDK и skip-аем симлинки
    // наружу; каталог с симлинк-файлом наружу не читаем вовсе (fail-closed).
    for (const entry of entries) {
      if (!entry.isDirectory() && !entry.isSymbolicLink()) continue
      const path = join(root, entry.name)
      let real
      try { real = realpathSync(path) } catch { continue }
      if (!this.#contained(real)) continue
      let files
      try { files = readdirSync(real, { withFileTypes: true }) } catch { continue }
      const unsafe = files.some(file => file.name.endsWith('.jsonl')
        && (!file.isFile() || !this.#contained(join(real, file.name))))
      if (unsafe) continue
      try {
        infos.push(...await this.#sdk.SessionManager.listAll(real))
      } catch {
        // Битый/недоступный проект пропускаем: discovery не должен падать целиком.
      }
    }
    return (infos ?? []).filter(info => typeof info?.path === 'string' && this.#contained(info.path))
  }

  async #info(nativeSessionId) {
    const infos = await this.list()
    const info = infos.find(item => item.id === nativeSessionId)
    if (!info) throw new PiSdkError('SESSION_NOT_FOUND', `сессия Pi ${nativeSessionId} не найдена в разрешённом корне`)
    return info
  }

  async #open(nativeSessionId) {
    const info = await this.#info(nativeSessionId)
    const manager = this.#sdk.SessionManager.open(info.path, this.#root, info.cwd || undefined)
    return { info, manager }
  }

  async history(nativeSessionId, { leafId = null } = {}) {
    const { info, manager } = await this.#open(nativeSessionId)
    const entries = manager.getEntries?.() ?? []
    const tree = manager.getTree?.() ?? []
    const leaf = leafId ?? manager.getLeafId?.() ?? null
    let context = null
    if (typeof this.#sdk.buildSessionContext === 'function') {
      context = this.#sdk.buildSessionContext(entries, leaf)
    } else {
      context = manager.buildSessionContext?.() ?? { messages: [] }
    }
    return {
      info,
      entries,
      tree,
      leafId: leaf,
      contextMessages: context?.messages ?? [],
    }
  }

  async entries(nativeSessionId) {
    const { info, manager } = await this.#open(nativeSessionId)
    return { info, entries: manager.getEntries?.() ?? [] }
  }
}
