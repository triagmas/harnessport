import { createServer } from 'node:http'

const sessionID = 'ses_live'
const frame = (id, type, data) => `id: ${id}\nevent: ${type}\ndata: ${JSON.stringify({ id, type, created: Date.now() / 1000, data: { sessionID, ...data } })}\n\n`
const server = createServer((req, res) => {
  if (req.url.startsWith('/api/event')) {
    res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' })
    res.write(frame('evt_core_1', 'session.tool.called', { id: 'call_core', input: {}, executed: true }))
    res.write(frame('evt_core_2', 'permission.asked', { id: 'perm_core', action: 'bash', resources: ['x'] }))
    return
  }
  if (req.url === '/api/project') { res.end('[]'); return }
  res.statusCode = 404; res.end('{}')
})
server.listen(0, '127.0.0.1', () => process.stdout.write(`${server.address().port}\n`))
process.on('SIGTERM', () => process.exit(0))
