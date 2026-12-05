import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, writeFileSync, chmodSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { DshSdkTransport } from '../transports/sdk.mjs'

const FAKE = `#!/usr/bin/env node
import { createInterface } from 'node:readline'
const rl = createInterface({ input: process.stdin })
rl.on('line', line => {
  const request = JSON.parse(line)
  const reply = value => process.stdout.write(JSON.stringify({ jsonrpc: '2.0', id: request.id, result: value }) + '\\n')
  if (request.method === 'initialize') reply({ sessionId: 'native-1', model: 'test' })
  else if (request.method === 'session/resume') reply({ resumed: true })
  else if (request.method === 'session/prompt') { reply({ sessionId: 'native-1' }); process.stdout.write(JSON.stringify({ jsonrpc: '2.0', method: 'session/event', params: { sessionId: 'native-1', text: 'reply' } }) + '\\n') }
  else reply({})
})
`

test('SDK transport initializes and prompts without real dsh', async () => {
  const dir = mkdtempSync(join(tmpdir(), 'hp-dsh-sdk-'))
  const bin = join(dir, 'fake-dsh.mjs')
  writeFileSync(bin, FAKE)
  chmodSync(bin, 0o755)
  const transport = new DshSdkTransport({ bin, cwd: dir })
  try {
    const result = await transport.prompt({ native_session_id: 'native-1' }, 'hi')
    assert.equal(result.sessionId, 'native-1')
    assert.equal(transport.available(), true)
  } finally {
    await transport.stop()
    rmSync(dir, { recursive: true, force: true })
  }
})
