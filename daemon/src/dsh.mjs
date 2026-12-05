// Жизненный цикл dsh --profile harnessport: JSON-RPC поверх stdio вендоренным
// транспортом (transport.mjs) и проверка версии установки при старте.
import { execFileSync, spawn } from 'node:child_process'
import { JsonRpcLineTransport, VENDORED_FROM } from './transport.mjs'

/**
 * Сверить установленную версию dsh с той, с которой снят вендоренный транспорт.
 * Несовпадение — громкая ошибка: контракт мог измениться.
 * @returns версия установки.
 */
export function assertDshVersion() {
  let actual
  try {
    actual = execFileSync('dsh', ['--version'], { encoding: 'utf8' }).trim()
  } catch (error) {
    throw new Error(`harnessport: не удалось прочитать версию dsh (${error.message})`)
  }
  if (actual !== VENDORED_FROM) {
    throw new Error(`harnessport: установлен dsh ${actual}, вендоренный транспорт снят с ${VENDORED_FROM};`
      + ' обновите daemon/src/transport.mjs')
  }
  return actual
}

export class DshProcess {
  #child
  #transport
  #notificationHandler
  #requestHandler

  constructor({ bin = 'dsh', binArgs = [], profile = 'harnessport', provider = 'commandcode', model = 'deepseek/deepseek-v4.1-flash', cwd = process.cwd(), gatewayKey = 'daemon', log = console.log } = {}) {
    this.bin = bin
    this.binArgs = binArgs
    this.profile = profile
    this.provider = provider
    this.model = model
    this.cwd = cwd
    this.gatewayKey = gatewayKey
    this.log = log
  }

  get pid() { return this.#child?.pid }

  start() {
    this.#child = spawn(this.bin, [...this.binArgs, '--profile', this.profile], {
      cwd: this.cwd,
      stdio: ['pipe', 'pipe', 'inherit'],
      // Ключ генерируется демоном на запуск: ребёнок знает его, и только он.
      // Ключ под двумя именами: старые профили ссылаются на DSH_WSL_GW_KEY.
      env: { ...process.env, HARNESSPORT_GW_KEY: this.gatewayKey, DSH_WSL_GW_KEY: this.gatewayKey },
    })
    this.#transport = new JsonRpcLineTransport(this.#child.stdout, this.#child.stdin)
    this.#transport.onNotification((method, params) => this.#notificationHandler?.(method, params))
    this.#transport.onRequest((method, params) => {
      if (!this.#requestHandler) throw new Error(`no request handler for ${method}`)
      return this.#requestHandler(method, params)
    })
    this.#transport.start()
    this.log(`[dsh] spawned pid=${this.#child.pid} profile=${this.profile}`)
    this.#child.on('exit', code => {
      this.log(`[dsh] exited code=${code}`)
      this.#transport.close()
    })
  }

  onNotification(handler) { this.#notificationHandler = handler }
  onRequest(handler) { this.#requestHandler = handler }

  request(method, params) {
    if (!this.#transport) throw new Error('dsh not started')
    return this.#transport.request(method, params)
  }

  async initialize() {
    this.log('[dsh] initialize: отправлен запрос')
    const result = await this.request('initialize', {
      cwd: this.cwd, provider: this.provider, model: this.model,
      approvalRequests: true, capabilities: { userQuestions: true },
    })
    this.log(`[dsh] initialize -> ${JSON.stringify(result)}`)
    return result
  }

  prompt(sessionId, text) {
    return this.request('session/prompt', {
      sessionId,
      contentBlocks: [{ type: 'text', text }],
    })
  }

  stop() {
    this.#child?.kill('SIGTERM')
  }
}
