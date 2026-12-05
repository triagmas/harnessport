// Test-only транспорт для контрактных тестов Core: отдаёт заранее заданные
// кадры session/follow. Включается только HARNESSPORT_DSH_FOLLOW_FIXTURE.
import { AdapterError } from '../adapter.mjs'

export class FixtureWebTransport {
  #frames

  constructor({ framesBySession = {} } = {}) {
    this.#frames = framesBySession
  }

  async listSessions() {
    return Object.keys(this.#frames).map(sessionId => ({ sessionId }))
  }

  async prompt() {
    throw new AdapterError('UNSUPPORTED', 'fixture transport read-only')
  }

  async watch(ref, { maxEvents = 100 } = {}) {
    return (this.#frames[ref?.native_session_id] ?? []).slice(0, maxEvents)
  }

  async close() {}
}
