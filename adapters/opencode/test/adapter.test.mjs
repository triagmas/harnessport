import test from 'node:test'
import assert from 'node:assert/strict'
import { createAdapter } from '../adapter.mjs'

const ENV = 'env-opencode'

test('OpenCode unavailable: typed detect/list, no native read', async () => {
  const adapter = createAdapter({ environmentId: ENV, installationId: 'opencode-install', dataRoot: '/nonexistent/opencode', cliPaths: [] })
  const detect = await adapter.detect({ environment_id: ENV })
  assert.ok(Array.isArray(detect))
  assert.equal(detect.find(c => c.name === 'session.read').supported, false)
  assert.match(detect.find(c => c.name === 'session.read').reason, /не установлен/)
  await assert.rejects(() => adapter.listSessions({}, { environment_id: ENV }), e => e.code === 'NOT_INSTALLED')
  await assert.rejects(() => adapter.listSessions({}, { environment_id: 'env-other' }), e => e.code === 'PERMISSION_REQUIRED')
  await assert.rejects(() => adapter.watchSession({}, { environment_id: ENV }), e => e.code === 'UNSUPPORTED')
})

test('OpenCode unbound detect: без scope пусто, scope.environment_id — доверенный binding', async () => {
  const adapter = createAdapter({ environmentId: null, dataRoot: '/nonexistent/opencode', cliPaths: [] })
  assert.deepEqual(await adapter.detect({}), [])
  const detect = await adapter.detect({ environment_id: ENV, installation_id: 'scope-install' })
  assert.equal(detect.find(c => c.name === 'session.read').supported, false)
  assert.match(detect.find(c => c.name === 'session.read').reason, /не установлен/)
  await assert.rejects(
    () => adapter.listSessions({}, { environment_id: ENV, installation_id: 'scope-install' }),
    error => error.code === 'NOT_INSTALLED',
  )
})
