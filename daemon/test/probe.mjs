// Этап 0, перехватчик: по умолчанию печатает только поля запроса, без содержимого.
// PROBE_FULL=1 печатает сырое тело — только для локального разбора, не в артефакты.
import { createServer } from 'node:http'

const port = Number(process.env.PROBE_PORT ?? 41731)
const full = process.env.PROBE_FULL === '1'

const summarize = body => {
  try {
    const b = JSON.parse(body)
    const roles = {}
    for (const m of b.messages ?? []) roles[m.role] = (roles[m.role] ?? 0) + 1
    return JSON.stringify({
      bytes: Buffer.byteLength(body), model: b.model, stream: b.stream,
      streamOptions: b.stream_options, messageRoles: roles,
      limitFields: ['max_tokens', 'max_completion_tokens'].filter(k => k in b),
      tools: { count: (b.tools ?? []).length, names: (b.tools ?? []).map(t => t.function?.name) },
      reasoningFields: Object.keys(b).filter(k => /reason/i.test(k)),
    })
  } catch { return `unparsed body: ${Buffer.byteLength(body)} bytes (PROBE_FULL=1 to print)` }
}

createServer((req, res) => {
  let body = ''
  req.on('data', chunk => { body += chunk })
  req.on('end', () => {
    console.log(`\n=== ${req.method} ${req.url} ===`)
    console.log(full ? body : summarize(body))
    if (req.method !== 'POST' || !req.url.endsWith('/chat/completions')) {
      res.writeHead(404).end()
      return
    }
    const chunk = (delta, finish = null) => 'data: ' + JSON.stringify({
      id: 'chatcmpl-probe', object: 'chat.completion.chunk', created: Math.floor(Date.now() / 1000),
      model: 'probe', choices: [{ index: 0, delta, finish_reason: finish }],
    }) + '\n\n'
    res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' })
    res.write(chunk({ role: 'assistant', content: 'pong' }))
    res.write(chunk({}, 'stop'))
    res.end('data: [DONE]\n\n')
  })
}).listen(port, '127.0.0.1', () => console.log(`probe listening on http://127.0.0.1:${port}/v1`))
