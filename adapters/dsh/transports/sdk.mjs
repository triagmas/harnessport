// SDK stdio транспорт: переиспользует вендоренный JsonRpcLineTransport и
// lifecycle dsh.mjs. Нативный dsh не запускается при discovery.
import { accessSync, constants } from 'node:fs'
import { DshProcess } from '../../../daemon/src/dsh.mjs'
import { AdapterError } from '../adapter.mjs'

export class DshSdkTransport {
  #process = null
  #history = []
  #model

  constructor({ bin = 'dsh', binArgs = [], profile = 'harnessport', cwd = process.cwd(), gatewayKey = 'adapter', model = null } = {}) {
    this.bin = bin
    this.binArgs = binArgs
    this.profile = profile
    this.cwd = cwd
    this.gatewayKey = gatewayKey
    this.#model = model
  }

  available() {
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
    process.start()
    await process.initialize()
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
      await process.request('session/resume', { sessionId: ref.native_session_id })
    }
    const result = await process.prompt(ref?.native_session_id, text)
    return { sessionId: result?.sessionId ?? ref?.native_session_id ?? null, raw: result }
  }

  async getHistory(ref) {
    return this.#history.filter(message => !ref || message.sessionId === ref.native_session_id)
  }

  async stop() {
    this.#process?.stop()
    this.#process = null
  }
}
