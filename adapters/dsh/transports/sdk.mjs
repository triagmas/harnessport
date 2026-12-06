// SDK stdio транспорт: переиспользует вендоренный JsonRpcLineTransport и
// lifecycle dsh.mjs. Нативный dsh не запускается при discovery.
import { accessSync, constants, existsSync, statSync } from 'node:fs'
import { delimiter, isAbsolute, join } from 'node:path'
import { DshProcess } from '../../../daemon/src/dsh.mjs'
import { AdapterError } from '../adapter.mjs'

/**
 * Разрешает bin в путь: явный путь или поиск по PATH. Windows .cmd/.bat шимы
 * не спавнятся без shell — fail-closed с подсказкой про native .exe.
 */
function executableFile(path, platform) {
  try {
    const stat = statSync(path)
    if (!stat.isFile()) return false
    // Unix: нужен executable-бит; Windows: достаточно regular file.
    if (platform !== 'win32') accessSync(path, constants.X_OK)
    return true
  } catch {
    return false
  }
}

export function resolveSdkBin(bin, platform = process.platform, env = process.env) {
  const hasPath = bin.includes('/') || bin.includes('\\') || isAbsolute(bin)
  if (hasPath) {
    // Сначала тип: .cmd-шим отклоняется даже если файла ещё нет.
    validateSdkBin(bin, platform)
    if (!executableFile(bin, platform)) {
      throw new AdapterError('UNSUPPORTED', `dsh не найден или не executable: ${bin}`)
    }
    return bin
  }
  const extensions = platform === 'win32' ? ['', '.exe', '.cmd', '.bat'] : ['']
  let shimError = null
  for (const directory of (env.PATH ?? '').split(delimiter)) {
    if (!directory) continue
    for (const extension of extensions) {
      const candidate = join(directory, bin + extension)
      if (!existsSync(candidate)) continue
      if (platform === 'win32' && /\.(cmd|bat)$/i.test(candidate)) {
        // Шим не должен скрывать валидный .exe дальше в PATH.
        shimError ??= new AdapterError(
          'UNSUPPORTED',
          'Windows .cmd/.bat shim не поддержан: укажите native dsh.exe в HARNESSPORT_DSH_BIN',
        )
        continue
      }
      if (executableFile(candidate, platform)) return candidate
    }
  }
  if (shimError) throw shimError
  throw new AdapterError(
    'UNSUPPORTED',
    `dsh не найден в PATH: укажите HARNESSPORT_DSH_BIN (native executable)`,
  )
}

/** Windows npm-шим (.cmd/.bat) нельзя спавнить без shell: fail-closed. */
export function validateSdkBin(bin, platform = process.platform) {
  if (platform === 'win32' && /\.(cmd|bat)$/i.test(bin)) {
    throw new AdapterError(
      'UNSUPPORTED',
      'Windows .cmd/.bat shim не поддержан: укажите native dsh.exe в HARNESSPORT_DSH_BIN',
    )
  }
  return bin
}

export class DshSdkTransport {
  #process = null
  #history = []
  #model

  constructor({ bin = 'dsh', binArgs = [], profile = 'harnessport', cwd = process.cwd(), gatewayKey = 'adapter', model = null } = {}) {
    this.bin = bin
    this.binArgs = binArgs
    this.binError = null
    try {
      this.bin = resolveSdkBin(bin)
    } catch (error) {
      this.binError = error
    }
    this.profile = profile
    this.cwd = cwd
    this.gatewayKey = gatewayKey
    this.#model = model
  }

  unavailableReason() {
    return this.binError?.message ?? null
  }

  available() {
    if (this.binError) return false
    try {
      if (this.bin.includes('/') || this.bin.includes('\\')) accessSync(this.bin, constants.X_OK)
      else return true
      return true
    } catch {
      return false
    }
  }

  setModel(model) {
    this.#model = model
  }

  async ensure() {
    if (this.binError) {
      this.binError.beforeSend = true
      throw this.binError
    }
    if (this.#process) return this.#process
    const process = new DshProcess({
      bin: this.bin,
      binArgs: this.binArgs,
      profile: this.profile,
      cwd: this.cwd,
      gatewayKey: this.gatewayKey,
      model: this.#model ?? undefined,
    })
    process.onNotification((method, params) => {
      const text = params?.text ?? params?.content?.[0]?.text
      if (typeof text === 'string' && text.length > 0) {
        this.#history.push({ sessionId: params?.sessionId ?? null, role: 'assistant', text })
      } else if (method === 'session/event' && params?.sessionId) {
        this.#history.push({ sessionId: params.sessionId, role: 'assistant', text: JSON.stringify(params) })
      }
    })
    try {
      process.start()
      await process.initialize()
    } catch (error) {
      error.beforeSend = true
      throw error
    }
    this.#process = process
    return process
  }

  async listSessions() {
    // SDK stdio не даёт session/list: не имитируем, отдаём typed UNSUPPORTED.
    throw new AdapterError('UNSUPPORTED', 'SDK stdio не предоставляет session/list')
  }

  async prompt(ref, text) {
    const process = await this.ensure()
    if (ref?.native_session_id) {
      try {
        await process.request('session/resume', { sessionId: ref.native_session_id })
      } catch (error) {
        error.beforeSend = true
        throw error
      }
    }
    const result = await process.prompt(ref?.native_session_id, text)
    return { sessionId: result?.sessionId ?? ref?.native_session_id ?? null, raw: result }
  }

  async getHistory(ref) {
    return this.#history.filter(message => !ref || message.sessionId === ref.native_session_id)
  }

  async watch(ref, { maxEvents = 100 } = {}) {
    // Bounded snapshot уже полученных notifications; live replay SDK не даёт.
    return this.#history
      .filter(message => !ref || message.sessionId === ref.native_session_id)
      .slice(-maxEvents)
      .map(message => ({ event: { type: 'message', role: message.role, text: message.text } }))
  }

  async stop() {
    this.#process?.stop()
    this.#process = null
  }
}
