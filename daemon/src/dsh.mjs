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

  constructor({ bin = 'dsh', binArgs = [], profile = 'harnessport', provider = 'commandcode', model = 'deepseek/deepseek-v4.1-flash', cwd = process.cwd(), gatewayKey = 'daemon', log = stderrLog } = {}) {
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

  /** Жив ли текущий child и его транспорт. */
  isAlive() {
    return Boolean(this.#child)
      && this.#child.exitCode === null
      && this.#child.signalCode === null
      && this.#transport !== null
  }

  start() {
    const child = spawn(this.bin, [...this.binArgs, '--profile', this.profile], {
      cwd: this.cwd,
      stdio: ['pipe', 'pipe', 'inherit'],
      // Ключ генерируется демоном на запуск: ребёнок знает его, и только он.
      // Ключ под двумя именами: старые профили ссылаются на DSH_WSL_GW_KEY.
      env: { ...process.env, HARNESSPORT_GW_KEY: this.gatewayKey, DSH_WSL_GW_KEY: this.gatewayKey },
    })
    const transport = new JsonRpcLineTransport(child.stdout, child.stdin)
    this.#child = child
    this.#transport = transport
    transport.onNotification((method, params) => this.#notificationHandler?.(method, params))
    transport.onRequest((method, params) => {
      if (!this.#requestHandler) throw new Error(`no request handler for ${method}`)
      return this.#requestHandler(method, params)
    })
    transport.start()
    // Write to a just-exited child emits EPIPE asynchronously; без listener
    // это uncaught exception в адаптере. Ошибка должна отклонить pending, а не
    // уронить процесс.
    child.stdin.on('error', error => {
      transport.failPending(error instanceof Error ? error : new Error(String(error)))
    })
    this.log(`[dsh] spawned pid=${child.pid} profile=${this.profile}`)
    child.on('exit', code => {
      // Закрываем только транспорт собственного child: exit старого
      // процесса после перезапуска не должен рвать новый транспорт.
      if (this.#child === child && this.#transport === transport) {
        this.#child = null
        this.#transport = null
      }
      this.log(`[dsh] exited code=${code}`)
      try { transport.close() } catch {}
    })
  }

  onNotification(handler) { this.#notificationHandler = handler }
  onRequest(handler) { this.#requestHandler = handler }

  request(method, params) {
    const transport = this.#transport
    if (!transport) {
      const error = new Error('dsh not started or exited')
      error.beforeSend = true
      throw error
    }
    return transport.request(method, params)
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
    const child = this.#child
    this.#child = null
    this.#transport = null
    child?.kill('SIGTERM')
  }
}

function stderrLog(...parts) {
  process.stderr.write(parts.join(' ') + '\n')
}
