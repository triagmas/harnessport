// Белый список полей JSON-RPC для логов: содержимое сообщений и тексты ошибок
// не пишутся. Полная строка — только при PROBE_FULL=1.
export function summarizeRpc(msg) {
  if (msg.method === 'session.event') {
    return { method: 'session.event', eventType: msg.params?.event?.type, seq: msg.params?.event?.seq }
  }
  if (msg.method === 'session.status') return { method: 'session.status', status: msg.params?.status }
  if (msg.method) return { method: msg.method, id: msg.id }
  const out = { id: msg.id }
  const info = msg.result?.serverInfo
  if (info) out.result = { serverInfo: { name: info.name, version: info.version } }
  else if (msg.result?.messageId) out.result = { messageId: msg.result.messageId }
  else if (msg.result) out.result = { keys: Object.keys(msg.result) }
  if (msg.error) out.error = { code: msg.error.code }
  return out
}
