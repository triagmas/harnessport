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
    // listAll(dir) читает только .jsonl в самом dir; штатный root содержит
    // подкаталоги проектов, поэтому обходим и их (только чтение).
    let infos = await this.#sdk.SessionManager.listAll(this.#root)
    if ((infos ?? []).length === 0) {
      const collected = []
      for (const entry of readdirSync(this.#root, { withFileTypes: true })) {
        if (!entry.isDirectory() && !entry.isSymbolicLink()) continue
        try {
          collected.push(...await this.#sdk.SessionManager.listAll(`${this.#root}/${entry.name}`))
        } catch {
          // Битый/недоступный проект пропускаем: discovery не должен падать целиком.
        }
      }
      infos = collected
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
