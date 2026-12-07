import { createServer } from 'node:http'

const sessions = [{ id: 'ses_mock', projectID: 'prj_mock', title: 'Mock', time: { created: 1, updated: 2 } }]
const large = process.env.MOCK_LARGE === '1' ? 'x'.repeat(1200000) : 'hi'
const messages = [
  { id: 'm1', type: 'user', text: 'hello', time: { created: 3 } },
  { id: 'm2', type: 'assistant', agent: 'build', model: { providerID: 'p', modelID: 'm' }, time: { created: 4 }, content: [{ type: 'text', text: large }] },
]
const server = createServer((req, res) => {
  res.setHeader('content-type', 'application/json')
  if (req.url === '/api/project') return res.end(JSON.stringify([{ id: 'prj_mock', canonical: '/mock', name: 'mock' }]))
  if (req.url.startsWith('/api/session?')) return res.end(JSON.stringify({ data: sessions, cursor: { next: null } }))
  if (req.url === '/api/session/ses_mock') return res.end(JSON.stringify(sessions[0]))
  if (req.url.startsWith('/api/session/ses_mock/message')) return res.end(JSON.stringify({ data: messages, cursor: { next: null } }))
  res.statusCode = 404; res.end('{}')
})
server.listen(0, '127.0.0.1', () => process.stdout.write(`${server.address().port}\n`))
process.on('SIGTERM', () => process.exit(0))
