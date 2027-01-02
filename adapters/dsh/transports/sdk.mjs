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
  #historySeq = 0
  #model
  #log

  constructor({ bin = 'dsh', binArgs = [], profile = 'harnessport', cwd = process.cwd(), gatewayKey = 'adapter', model = null, log = stderrLog } = {}) {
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
    this.#log = log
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
    if (this.#process?.isAlive?.()) return this.#process
    if (this.#process) {
      try { this.#process.stop() } catch {}
      this.#process = null
    }
    const process = new DshProcess({
      bin: this.bin,
      binArgs: this.binArgs,
      profile: this.profile,
      cwd: this.cwd,
      gatewayKey: this.gatewayKey,
      model: this.#model ?? undefined,
      log: this.#log,
    })
    process.onNotification((method, params) => {
      const event = assistantNotification(method, params)
      if (event) this.#remember(event.sessionId, 'assistant', event.text)
    })
    try {
      process.start()
      await process.initialize()
    } catch (error) {
      try { process.stop() } catch {}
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

  #remember(sessionId, role, text) {
    this.#historySeq += 1
    this.#history.push({
      sessionId,
      message: {
        id: `${sessionId}:own:${this.#historySeq}`,
        ordinal: this.#historySeq - 1,
        role,
        blocks: [{ type: 'text', text }],
      },
    })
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
    const sessionId = ref?.native_session_id ?? null
    if (sessionId && typeof text === 'string' && text.length > 0) {
      this.#remember(sessionId, 'user', text)
    }
    let result
    try {
      result = await process.prompt(sessionId, text)
    } catch (error) {
      if (error?.beforeSend === true && sessionId) {
        const last = this.#history[this.#history.length - 1]
        if (last?.sessionId === sessionId && last.message.role === 'user') this.#history.pop()
      }
      throw error
    }
    const upstream = result && typeof result === 'object' ? result : {}
    const has = key => Object.prototype.hasOwnProperty.call(upstream, key)
    // Никакого fallback на запрошенную identity: отсутствующее поле остаётся
    // null и отличается от явного подтверждения. Документированный ответ
    // native SDK — {messageId}; {accepted:true} также допустимый ack.
    const accepted = upstream.accepted === true
      || (upstream.accepted === undefined
        && typeof upstream.messageId === 'string' && upstream.messageId.length > 0)
    return {
      sessionId: has('sessionId') ? upstream.sessionId : null,
      requestId: has('requestId') ? upstream.requestId : null,
      accepted,
      correlation: 'rpc_envelope',
      raw: result,
    }
  }

  async getHistory(ref) {
    return this.#history
      .filter(entry => !ref || entry.sessionId === ref.native_session_id)
      .map(entry => entry.message)
  }

  async watch(ref, { maxEvents = 100 } = {}) {
    // Bounded snapshot уже полученных notifications; live replay SDK не даёт.
    return this.#history
      .filter(entry => !ref || entry.sessionId === ref.native_session_id)
      .slice(-maxEvents)
      .map(entry => ({
        event: {
          type: 'message',
          role: entry.message.role,
          text: entry.message.blocks.filter(block => block.type === 'text').map(block => block.text).join('\n'),
        },
      }))
  }

  async stop() {
    this.#process?.stop()
    this.#process = null
  }
}

function stderrLog(...parts) {
  process.stderr.write(parts.join(' ') + '\n')
}

function textFrom(value) {
  if (typeof value === 'string') return value
  if (!Array.isArray(value)) return ''
  return value
    .filter(part => part && typeof part === 'object' && typeof part.text === 'string')
    .map(part => part.text)
    .join('\n')
}

/**
 * Разобрать документированное DSH-уведомление `session.event`.
 * Поддерживаются как плоские поля, так и вложенный `event`/`message`;
 * записывается только assistant-текст, остальные события игнорируются.
 */
export function assistantNotification(method, params) {
  if (method !== 'session.event' && method !== 'session/event') return null
  if (!params || typeof params !== 'object') return null
  const event = params.event && typeof params.event === 'object'
    ? params.event
    : params.payload && typeof params.payload === 'object'
      ? params.payload
      : params
  const sessionId = [event.sessionId, params.sessionId, event.session_id, params.session_id]
    .find(value => typeof value === 'string' && value.length > 0)
  if (!sessionId) return null
  const type = [event.type, event.kind, params.type, params.kind]
    .find(value => typeof value === 'string') ?? ''
  const nested = event.message && typeof event.message === 'object' ? event.message : null
  const role = event.role ?? params.role ?? nested?.role
  // Только явно assistant-события/сообщения; user/message и прочие не должны
  // попадать в историю под видом ответа ассистента.
  const isAssistant = type.includes('assistant') || role === 'assistant'
  if (!isAssistant) return null
  const candidates = [
    event.text,
    event.content,
    event.contentBlocks,
    event.blocks,
    nested?.text,
    nested?.content,
    nested?.contentBlocks,
    nested?.blocks,
    params.text,
    params.content,
  ]
  for (const candidate of candidates) {
    const text = textFrom(candidate)
    if (text.length > 0) return { sessionId, text: text.slice(0, 1024 * 1024) }
  }
  return null
}
