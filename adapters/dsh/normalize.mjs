// Нормализация DSH-сущностей в v1 SessionRef/события. Без engine-specific
// полей наружу: Core видит только scoped identity и source of truth.

export function sessionRef({ environmentId, installationId = 'dsh-install', nativeSessionId, projectId = null }) {
  if (typeof environmentId !== 'string' || environmentId.length === 0) {
    throw new Error('sessionRef: environmentId обязателен')
  }
  if (typeof nativeSessionId !== 'string' || nativeSessionId.length === 0) {
    throw new Error('sessionRef: nativeSessionId обязателен')
  }
  return {
    installation: {
      environment_id: environmentId,
      engine_id: 'dsh',
      installation_id: installationId,
    },
    native_session_id: nativeSessionId,
    project_id: projectId ?? null,
  }
}

export function normalizeSessions(rawSessions, { environmentId, installationId, transport }) {
  const seen = new Map()
  for (const raw of rawSessions ?? []) {
    const nativeSessionId = raw.native_session_id ?? raw.sessionId ?? raw.id
    if (typeof nativeSessionId !== 'string' || nativeSessionId.length === 0) continue
    const projectId = raw.project_id ?? raw.projectId ?? null
    const ref = sessionRef({ environmentId, installationId, nativeSessionId, projectId })
    // Dedup только по доказанной identity: env/engine/installation/native id.
    const key = [ref.installation.environment_id, ref.installation.engine_id,
      ref.installation.installation_id, ref.native_session_id].join('/')
    if (!seen.has(key)) seen.set(key, { ...ref, transports: [transport] })
    else if (!seen.get(key).transports.includes(transport)) seen.get(key).transports.push(transport)
  }
  return [...seen.values()]
}

export const HISTORY_SCHEMA = 'harnessport.history.v1'

export function normalizeHistory(messages, { source = 'dsh', transport = 'sdk', sessionRef = null } = {}) {
  if (!Array.isArray(messages)) {
    const error = new Error(`DSH ${transport} history: ожидался массив сообщений`)
    error.code = 'INCOMPATIBLE_VERSION'
    throw error
  }
  return messages.map((message, index) => {
    if (message === null || typeof message !== 'object' || Array.isArray(message)) {
      const error = new Error('DSH history: сообщение должно быть объектом')
      error.code = 'INCOMPATIBLE_VERSION'
      throw error
    }
    const role = message.role === 'user' ? 'user' : message.role === 'assistant' ? 'assistant' : null
    if (!role) {
      const error = new Error('DSH history: role должен быть user|assistant')
      error.code = 'INCOMPATIBLE_VERSION'
      throw error
    }
    let blocks
    if (Array.isArray(message.blocks)) {
      blocks = message.blocks.map(block => {
        if (!block || typeof block !== 'object' || typeof block.type !== 'string' || block.type.length === 0) {
          const error = new Error('DSH history: block.type обязателен')
          error.code = 'INCOMPATIBLE_VERSION'
          throw error
        }
        if (block.type === 'text') {
          if (typeof block.text !== 'string' || block.text.length === 0) {
            const error = new Error('DSH history: text block должен быть непустой строкой')
            error.code = 'INCOMPATIBLE_VERSION'
            throw error
          }
          return { type: 'text', text: block.text }
        }
        return { ...block }
      })
    } else {
      const text = typeof message.text === 'string'
        ? message.text
        : Array.isArray(message.contentBlocks)
          ? message.contentBlocks.filter(block => block?.type === 'text').map(block => block.text).join('\n')
          : ''
      if (text.length === 0 && !message.contentBlocks?.length) {
        const error = new Error('DSH history: сообщение не содержит blocks/text')
        error.code = 'INCOMPATIBLE_VERSION'
        throw error
      }
      blocks = text.length > 0 ? [{ type: 'text', text }] : []
    }
    if (blocks.length === 0) {
      const error = new Error('DSH history: сообщение без блоков')
      error.code = 'INCOMPATIBLE_VERSION'
      throw error
    }
    const id = typeof message.id === 'string' && message.id.length > 0
      ? message.id
      : `${sessionRef?.native_session_id ?? 'dsh'}:${index}`
    return {
      id,
      role,
      blocks,
      ...(message.ordinal !== undefined ? { ordinal: message.ordinal } : { ordinal: index }),
      ...(message.parent_id !== undefined ? { parent_id: message.parent_id } : {}),
      ...(message.timestamp !== undefined ? { timestamp: message.timestamp } : {}),
    }
  })
}

export function normalizeEvent(method, params, { sessionNumber = 0 } = {}) {
  const type = String(method ?? 'event')
  return {
    type: 'engine.event',
    payload: {
      type: 'message',
      session_ref: params?.sessionRef ?? null,
      native_event: type,
      sequence: sessionNumber,
    },
  }
}

/** Нормализует кадры session/follow в v1-события (bounded watch, не R6). */
export function normalizeWatchFrames(frames, { sessionRef: ref = null, transport = 'web' } = {}) {
  const events = []
  for (const frame of frames ?? []) {
    const event = frame?.event ?? frame
    const type = String(event?.type ?? frame?.type ?? 'event')
    if (type === 'turn/start') {
      events.push({ type: 'turn', state: 'started', session_ref: ref, transport })
      continue
    }
    if (type === 'turn/end') {
      events.push({ type: 'turn', state: 'ended', session_ref: ref, transport })
      continue
    }
    const text = typeof event?.text === 'string'
      ? event.text
      : Array.isArray(event?.content) ? event.content.filter(part => part?.type === 'text').map(part => part.text).join('\n') : ''
    if (text.length > 0) {
      events.push({
        type: type.includes('thinking') ? 'thinking' : 'message',
        role: event?.role === 'user' ? 'user' : 'assistant',
        blocks: [{ type: 'text', text }],
        session_ref: ref,
        transport,
      })
    }
  }
  return events
}
