// Этап 0, клиент: спавнит dsh --profile dsh-wsl, посылает initialize и session/prompt,
// печатает входящие строки по белому списку полей (см. summarize.mjs).
// Успех: пришёл result initialize и хотя бы один session.event.
import { spawn } from 'node:child_process'
import { randomUUID } from 'node:crypto'
import { createInterface } from 'node:readline'
import { summarizeRpc } from './summarize.mjs'

// Не DSH_PROFILE: внутри сессии DSH эта переменная уже равна `web`, и клиент
// молча загрузил бы чужой профиль.
const profile = process.env.PROBE_PROFILE ?? 'dsh-wsl'
const provider = process.env.PROBE_PROVIDER ?? 'dsh-wsl-gw'
const model = process.env.PROBE_MODEL ?? 'dsh-wsl-test'
const sessionId = randomUUID()

const child = spawn('dsh', ['--profile', profile], { stdio: ['pipe', 'pipe', 'inherit'] })
const send = msg => child.stdin.write(JSON.stringify(msg) + '\n')
let prompted = false
let sawEvent = false
const finish = (code, why) => {
  console.log(`\n[result] ${why}`)
  child.kill('SIGTERM')
  process.exit(code)
}
setTimeout(() => finish(1, 'TIMEOUT 120s'), 120_000).unref()

send({
  jsonrpc: '2.0', id: 1, method: 'initialize',
  params: { cwd: process.cwd(), provider, model, approvalRequests: true, capabilities: { userQuestions: true } },
})

createInterface({ input: child.stdout }).on('line', line => {
  let msg
  try { msg = JSON.parse(line) } catch { return }
  console.log(process.env.PROBE_FULL === '1' ? line : JSON.stringify(summarizeRpc(msg)))
  if (msg.id === 1 && msg.error) return finish(1, 'INITIALIZE REJECTED code=' + msg.error.code)
  if (msg.id === 1 && msg.result) {
    send({ jsonrpc: '2.0', id: 2, method: 'session/prompt',
      params: { sessionId, contentBlocks: [{ type: 'text', text: 'Ответь ровно: pong' }] } })
    prompted = true
  }
  if (msg.id === 2 && msg.error) return finish(1, 'PROMPT REJECTED code=' + msg.error.code)
  if (msg.method === 'approval/request') send({ jsonrpc: '2.0', id: msg.id, result: { outcome: 'rejected' } })
  if (msg.method === 'user-question/ask') send({ jsonrpc: '2.0', id: msg.id, result: { cancelled: true } })
  if (msg.method === 'session.event' && msg.params?.sessionId === sessionId) sawEvent = true
  if (msg.method === 'session.status' && prompted && msg.params?.sessionId === sessionId && msg.params.status === 'idle') {
    send({ jsonrpc: '2.0', id: 99, method: 'shutdown' })
    setTimeout(() => finish(sawEvent ? 0 : 1, sawEvent ? 'initialize OK, session.event OK, idle' : 'initialize OK, NO session.event'), 500)
  }
})
child.on('exit', code => { if (code !== 0) finish(1, 'dsh exited with ' + code) })
