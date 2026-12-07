import { existsSync } from 'node:fs'
import { homedir } from 'node:os'
import { join, resolve } from 'node:path'
import { delimiter } from 'node:path'

const ENGINE_ID = 'opencode'
const SAFE = new Set(['INCOMPATIBLE_VERSION', 'NOT_INSTALLED', 'UNSUPPORTED', 'PERMISSION_REQUIRED', 'SESSION_NOT_FOUND', 'ENGINE_ERROR'])

export class AdapterError extends Error {
  constructor(code, message) { super(message); this.name = 'AdapterError'; this.code = code; this.data = null }
}
function fail(code, message) { throw new AdapterError(code, message) }
function safeCode(code) { return SAFE.has(code) ? code : 'ENGINE_ERROR' }

export function sessionRef({ environmentId, installationId, nativeSessionId, projectId = null }) {
  return {
    installation: { environment_id: environmentId, engine_id: ENGINE_ID, installation_id: installationId },
    native_session_id: nativeSessionId,
    project_id: projectId,
  }
}

export class OpenCodeAdapter {
  #environmentId
  #installationId
  #dataRoot
  #cliPaths

  constructor({
    environmentId = process.env.HARNESSPORT_OPENCODE_ENVIRONMENT ?? null,
    installationId = process.env.HARNESSPORT_OPENCODE_INSTALLATION ?? 'opencode',
    dataRoot = process.env.HARNESSPORT_OPENCODE_DATA ?? resolve(homedir(), '.local/share/opencode'),
    cliPaths = null,
  } = {}) {
    this.#environmentId = environmentId
    this.#installationId = installationId
    this.#dataRoot = resolve(dataRoot)
    this.#cliPaths = cliPaths ?? [
      ...(process.env.PATH ?? '').split(delimiter).filter(Boolean).map(dir => join(dir, process.platform === 'win32' ? 'opencode.cmd' : 'opencode')),
      resolve(homedir(), '.opencode/bin/opencode'),
    ]
  }

  #binding(scope) {
    if (!this.#environmentId) fail('NOT_INSTALLED', 'OpenCode environment binding не сконфигурирован (HARNESSPORT_OPENCODE_ENVIRONMENT)')
    if (scope?.environment_id !== this.#environmentId) fail('PERMISSION_REQUIRED', 'scope.environment_id не соответствует OpenCode binding')
    if (scope?.installation_id !== undefined && scope.installation_id !== this.#installationId) fail('PERMISSION_REQUIRED', 'scope.installation_id не соответствует OpenCode installation')
    return scope.environment_id
  }

  #availability() {
    const cli = this.#cliPaths.find(path => existsSync(path))
    return { cli, data: existsSync(this.#dataRoot), dataRoot: this.#dataRoot }
  }

  async initialize() {
    return { id: 'harnessport-opencode', engine: ENGINE_ID, sdkApi: '1', readOnly: true }
  }

  async detect(scope) {
    try { this.#binding(scope) } catch (error) {
      if (error.code === 'PERMISSION_REQUIRED') throw error
      return []
    }
    const available = this.#availability()
    const reason = !available.cli && !available.data
      ? 'OpenCode не установлен в разрешённой среде'
      : 'OpenCode найден, но read-only native API/format не подтверждён для установленной версии'
    return [
      { name: 'session.read', supported: false, reason, limits: null },
      { name: 'session.watch', supported: false, reason, limits: null },
      { name: 'session.send', supported: false, reason: 'read-only: native prompt не поддержан', limits: null },
    ]
  }

  async listSessions(params, scope) {
    this.#binding(scope)
    const available = this.#availability()
    if (!available.cli && !available.data) fail('NOT_INSTALLED', 'OpenCode не установлен в разрешённой среде')
    fail('UNSUPPORTED', 'OpenCode read-only native API/format не подтверждён; native store не читается')
  }

  async getHistory(params, scope) {
    this.#binding(scope)
    fail('UNSUPPORTED', 'OpenCode read-only native API/format не подтверждён; native store не читается')
  }

  async watchSession(params, scope) {
    this.#binding(scope)
    fail('UNSUPPORTED', 'OpenCode watch/attach не подтверждён; fallback недоступен')
  }

  async sendMessage() { fail('UNSUPPORTED', 'OpenCode adapter read-only: native prompt не поддержан') }
  async resumeSession() { fail('UNSUPPORTED', 'OpenCode adapter read-only: native resume не поддержан') }
  async shutdown() { return { ok: true } }

  async handleRequest(method, params, scope) {
    switch (method) {
      case 'initialize': return this.initialize()
      case 'detect': return this.detect(scope)
      case 'listSessions': return this.listSessions(params, scope)
      case 'getHistory': return this.getHistory(params, scope)
      case 'watchSession': return this.watchSession(params, scope)
      case 'sendMessage': return this.sendMessage(params, scope)
      case 'resumeSession': return this.resumeSession(params, scope)
      case 'shutdown': return this.shutdown()
      default: fail('UNSUPPORTED', `метод ${method} не поддержан`)
    }
  }
}

export function createAdapter(options) { return new OpenCodeAdapter(options) }
