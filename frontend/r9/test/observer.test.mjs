import test from 'node:test'
import assert from 'node:assert/strict'
import { createObserver } from '../observer.mjs'
import { makeInitialState, selectSession, sessionKey } from '../state.mjs'

const refA = {
  installation: { environment_id: 'env-a', engine_id: 'dsh', installation_id: 'inst-a' },
  native_session_id: 'same-native',
  project_id: 'proj-a',
}
const refB = {
  installation: { environment_id: 'env-a', engine_id: 'dsh', installation_id: 'inst-b' },
  native_session_id: 'same-native',
  project_id: 'proj-b',
}

function stateFor(ref) {
  const state = makeInitialState()
  selectSession(state, ref)
  return state
}

function ok(data) { return { ok: true, status: 200, data } }
function fail(status, code, message) { return { ok: false, status, error: { code, message } } }

test('attach/poll/detach uses only our scoped handle and bounded polls', async () => {
  const state = stateFor(refA)
  const calls = []
  const api = {
    attachSession: async (ref) => {
      calls.push(['attach', ref])
      return ok({ attachment_id: 'http-att-1', session_ref: ref, mode: 'observe', native: 'NOT_VERIFIED' })
    },
    pollAttachment: async (id, opts) => {
      calls.push(['poll', id, opts])
      if (calls.filter(call => call[0] === 'poll').length === 1) {
        return ok({ events: [{ session_ref: refA, kind: 'session' }], closed: false })
      }
      return ok({ events: [], closed: true })
    },
    detachAttachment: async (id) => {
      calls.push(['detach', id])
      return ok({ detached: true, attachment_id: id })
    },
  }
  const observer = createObserver({ api, maxPolls: 4, pollDelayMs: 0, sleep: async () => {} })
  const attached = await observer.attach(state, refA)
  assert.equal(attached.ok, true)
  assert.equal(state.observer.status, 'attached')
  assert.deepEqual(state.observer.events, [])
  const run = await observer.run(state)
  assert.equal(run.closed, true)
  assert.equal(state.observer.status, 'closed')
  assert.equal(state.observer.events.length, 1)
  assert.equal(state.observer.polls, 2)
  assert.equal(calls.filter(call => call[0] === 'poll').length, 2)
  assert.equal(calls.filter(call => call[0] === 'detach').length, 0)
  assert.equal(calls[0][1].installation.installation_id, 'inst-a')
  // After adapter closed, detach is an idempotent local no-op.
  const detached = await observer.detach(state)
  assert.equal(detached.detached, false)
  assert.equal(detached.alreadyDetached, true)
  assert.equal(calls.filter(call => call[0] === 'detach').length, 0)
})

test('detach releases only own handle and repeated detach is safe', async () => {
  const state = stateFor(refA)
  const detaches = []
  const api = {
    attachSession: async (ref) => ok({ attachment_id: 'http-att-own', session_ref: ref, mode: 'observe' }),
    pollAttachment: async () => ok({ events: [], closed: false }),
    detachAttachment: async (id) => { detaches.push(id); return ok({ detached: true, attachment_id: id }) },
  }
  const observer = createObserver({ api, maxPolls: 1, sleep: async () => {} })
  await observer.attach(state, refA)
  const first = await observer.detach(state)
  assert.equal(first.detached, true)
  assert.deepEqual(detaches, ['http-att-own'])
  assert.equal(state.observer.status, 'idle')
  const second = await observer.detach(state)
  assert.equal(second.detached, false)
  assert.equal(second.alreadyDetached, true)
  assert.equal(detaches.length, 1)
})

test('detach 404 is treated as already detached, not an error', async () => {
  const state = stateFor(refA)
  const api = {
    attachSession: async (ref) => ok({ attachment_id: 'http-att-gone', session_ref: ref }),
    pollAttachment: async () => ok({ events: [], closed: false }),
    detachAttachment: async () => fail(404, 'NOT_FOUND', 'attachment не найден'),
  }
  const observer = createObserver({ api })
  await observer.attach(state, refA)
  const result = await observer.detach(state)
  assert.equal(result.ok, true)
  assert.equal(result.alreadyDetached, true)
  assert.equal(state.observer.status, 'idle')
})

test('foreign attach response or foreign poll event is rejected and handle detached', async () => {
  const state = stateFor(refA)
  const calls = []
  const api = {
    attachSession: async (ref) => ok({ attachment_id: 'http-att-1', session_ref: refB }),
    pollAttachment: async () => ok({ events: [], closed: false }),
    detachAttachment: async (id) => { calls.push(id); return ok({ detached: true }) },
  }
  const observer = createObserver({ api })
  const attached = await observer.attach(state, refA)
  assert.equal(attached.ok, false)
  assert.equal(state.observer.status, 'error')
  assert.equal(attached.error.code, 'NOT_VERIFIED')
  assert.deepEqual(calls, ['http-att-1'])

  const state2 = stateFor(refA)
  const api2 = {
    attachSession: async (ref) => ok({ attachment_id: 'http-att-2', session_ref: ref }),
    pollAttachment: async () => ok({ events: [{ session_ref: refB, kind: 'session' }], closed: false }),
    detachAttachment: async (id) => { calls.push(id); return ok({ detached: true }) },
  }
  const observer2 = createObserver({ api: api2 })
  await observer2.attach(state2, refA)
  const poll = await observer2.pollOnce(state2)
  assert.equal(poll.ok, false)
  assert.equal(poll.kind, 'foreign')
  assert.equal(state2.observer.status, 'error')
  assert.equal(state2.observer.events.length, 0)
  assert.deepEqual(calls, ['http-att-1', 'http-att-2'])
})

test('stale attach response after switch releases its handle and does not pollute new view', async () => {
  const state = stateFor(refA)
  let resolveAttach
  const detaches = []
  const api = {
    attachSession: () => new Promise(resolve => { resolveAttach = resolve }),
    pollAttachment: async () => ok({ events: [], closed: true }),
    detachAttachment: async (id) => { detaches.push(id); return ok({ detached: true }) },
  }
  const observer = createObserver({ api })
  const pending = observer.attach(state, refA)
  selectSession(state, refB) // same native id, different installation
  resolveAttach(ok({ attachment_id: 'http-att-late', session_ref: refA }))
  const result = await pending
  assert.equal(result.kind, 'stale')
  assert.equal(state.selectedKey, sessionKey(refB))
  assert.equal(state.observer.status, 'idle')
  assert.equal(observer.current, null)
  assert.deepEqual(detaches, ['http-att-late'])
})

test('stale poll result after switch is ignored', async () => {
  const state = stateFor(refA)
  let resolvePoll
  const api = {
    attachSession: async (ref) => ok({ attachment_id: 'http-att-1', session_ref: ref }),
    pollAttachment: () => new Promise(resolve => { resolvePoll = resolve }),
    detachAttachment: async () => ok({ detached: true }),
  }
  const observer = createObserver({ api })
  await observer.attach(state, refA)
  const pending = observer.pollOnce(state)
  selectSession(state, refB)
  resolvePoll(ok({ events: [{ session_ref: refA, kind: 'session' }], closed: true }))
  const result = await pending
  assert.equal(result.kind, 'stale')
  assert.equal(state.selectedKey, sessionKey(refB))
  assert.equal(state.observer.events.length, 0)
})

test('bounded polling pauses after maxPolls without claiming closure', async () => {
  const state = stateFor(refA)
  let polls = 0
  const api = {
    attachSession: async (ref) => ok({ attachment_id: 'http-att-1', session_ref: ref }),
    pollAttachment: async () => { polls += 1; return ok({ events: [], closed: false }) },
    detachAttachment: async () => ok({ detached: true }),
  }
  const observer = createObserver({ api, maxPolls: 2, sleep: async () => {} })
  await observer.attach(state, refA)
  const result = await observer.run(state)
  assert.equal(result.bounded, true)
  assert.equal(polls, 2)
  assert.equal(state.observer.status, 'paused')
  assert.equal(state.observer.closed, false)
  const extra = await observer.pollOnce(state)
  assert.equal(extra.kind, 'bounded')
  assert.equal(polls, 2)
})
