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

export function normalizeHistory(messages, { source = 'dsh', transport = 'sdk' } = {}) {
  return (messages ?? []).flatMap(message => {
    if (message === null || typeof message !== 'object') return []
    const role = message.role === 'user' ? 'user' : 'assistant'
    const text = typeof message.text === 'string'
      ? message.text
      : Array.isArray(message.contentBlocks)
        ? message.contentBlocks.filter(block => block?.type === 'text').map(block => block.text).join('\n')
        : ''
    if (text.length === 0) return []
    return [{
      type: 'message',
      role,
      blocks: [{ type: 'text', text }],
      source,
      transport,
    }]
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
