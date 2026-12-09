import { createServer } from 'node:http'

const sessionID = 'ses_live'
const frame = (id, type, data) => `id: ${id}\nevent: ${type}\ndata: ${JSON.stringify({ id, type, created: Date.now() / 1000, data: { sessionID, ...data } })}\n\n`
const timer = setTimeout(() => { console.error('attach-server heartbeat timeout'); process.exit(0) }, 25000)
timer.unref()
const server = createServer((req, res) => {
  if (req.url.startsWith('/api/event')) {
    res.writeHead(200, { 'content-type': 'text/event-stream', 'cache-control': 'no-cache' })
    res.write(frame('evt_core_1', 'session.tool.called', { id: 'call_core', input: {}, executed: true }))
    res.write(frame('evt_core_2', 'permission.asked', { id: 'perm_core', action: 'bash', resources: ['x'] }))
    if (process.env.MOCK_TERMINAL === '1') res.end()
    return
  }
  if (req.url === '/api/project') { res.end('[]'); return }
  if (process.env.MOCK_DETECT === '1' && req.url.startsWith('/api/session?')) {
    res.setHeader('content-type', 'application/json')
    res.end(JSON.stringify({ data: [{ id: 'ses_live', projectID: 'prj_live', time: { created: 1, updated: 2 } }], cursor: { next: null } }))
    return
  }
  res.statusCode = 404; res.end('{}')
})
server.listen(0, '127.0.0.1', () => process.stdout.write(`${server.address().port}\n`))
process.on('SIGTERM', () => process.exit(0))
