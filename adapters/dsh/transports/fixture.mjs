// Test-only транспорт для контрактных тестов Core: отдаёт заранее заданные
// кадры session/follow. Включается только HARNESSPORT_DSH_FOLLOW_FIXTURE.
// Prompt-хук (counter/mode) — также только тестовый env вне production allowlist.
import { appendFileSync } from 'node:fs'
import { AdapterError } from '../adapter.mjs'

export class FixtureWebTransport {
  #frames
  #promptCounter
  #promptMode

  constructor({ framesBySession = {}, promptCounter = null, promptMode = '' } = {}) {
    this.#frames = framesBySession
    this.#promptCounter = promptCounter
    this.#promptMode = promptMode
  }

  async listSessions() {
    return Object.keys(this.#frames).map(sessionId => ({ sessionId }))
  }

  async prompt(ref, text, requestId) {
    const counter = this.#promptCounter
    const mode = this.#promptMode
    if (!counter && !mode) {
      throw new AdapterError('UNSUPPORTED', 'fixture transport read-only')
    }
    if (counter) appendFileSync(counter, `prompt:${requestId ?? ''}\n`)
    if (mode === 'lost_reply') {
      // Счётчик уже записан; ответ потерян после приёма — исход неизвестен.
      throw new Error('fixture transport lost reply after prompt')
    }
    if (mode === 'rejected') {
      return {
        sessionId: ref?.native_session_id ?? null,
        requestId: requestId ?? null,
        accepted: false,
      }
    }
    return {
      sessionId: ref?.native_session_id ?? null,
      requestId: requestId ?? null,
      accepted: true,
    }
  }

  async watch(ref, { maxEvents = 100 } = {}) {
    return (this.#frames[ref?.native_session_id] ?? []).slice(0, maxEvents)
  }

  async close() {}
}
