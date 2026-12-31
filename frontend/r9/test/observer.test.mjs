import test from 'node:test'
import assert from 'node:assert/strict'
import { createObserver } from '../observer.mjs'
import { createApi } from '../api.mjs'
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

test('detachForLogout uses stale-auth guard, is bounded, keeps state and only releases the exact handle', async () => {
  const state = stateFor(refA)
  let calls = 0
  const api = {
    attachSession: async (ref) => ok({ attachment_id: 'http-att-own', session_ref: ref }),
    pollAttachment: async () => ok({ events: [], closed: false }),
    detachAttachment: async (id) => { calls += 1; return ok({ detached: true, attachment_id: id }) },
  }
  const observer = createObserver({ api })
  await observer.attach(state, refA)
  const before = state.observer
  state.authEpoch += 1
  const skipped = await observer.detachForLogout(state)
  assert.equal(skipped.ok, false)
  assert.equal(skipped.skipped, 'stale-auth')
  assert.equal(skipped.attachmentId, 'http-att-own')
  assert.equal(calls, 0, 'stale auth must not detach with a newer bearer')
  assert.equal(observer.current, null)
  assert.equal(state.observer, before, 'logout detach must not restore or overwrite private UI')

  const state2 = stateFor(refA)
  let seenSignal = null
  let seenLogout = false
  const api2 = {
    attachSession: async (ref) => ok({ attachment_id: 'http-att-hang', session_ref: ref }),
    pollAttachment: async () => ok({ events: [], closed: false }),
    detachAttachment: (id, options) => {
      seenSignal = options.signal
      seenLogout = options.logoutDetach === true
      return new Promise((resolve, reject) => {
        options.signal.addEventListener('abort', () => {
          reject(Object.assign(new Error('aborted'), { name: 'AbortError' }))
        }, { once: true })
      })
    },
  }
  const observer2 = createObserver({ api: api2, detachTimeoutMs: 60 })
  await observer2.attach(state2, refA)
  const started = Date.now()
  const result = await observer2.detachForLogout(state2, { timeoutMs: 60 })
  const elapsed = Date.now() - started
  assert.equal(seenLogout, true)
  assert.equal(seenSignal.aborted, true)
  assert.equal(result.ok, false)
  assert.ok(elapsed < 1000, `logout detach must be bounded, took ${elapsed}ms`)
  assert.equal(state2.observer.status, 'attached')
  assert.equal(observer2.current, null)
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

function jsonResponse(status, body) {
  return {
    status,
    ok: status >= 200 && status < 300,
    type: 'basic',
    text: async () => (typeof body === 'string' ? body : JSON.stringify(body)),
  }
}
const tick = () => new Promise(resolve => setTimeout(resolve, 0))

test('fetch-level poll receives the combined abort signal and caller abort cancels it', async () => {
  const state = stateFor(refA)
  let pollSignal = null
  let pollRejected = false
  const calls = []
  const api = createApi({
    fetchImpl: (url, init) => {
      calls.push({ url, init })
      if (url === '/v1/sessions/attach') {
        return Promise.resolve(jsonResponse(200, { attachment_id: 'http-att-1', session_ref: refA, mode: 'observe' }))
      }
      if (url.includes('/poll')) {
        pollSignal = init.signal
        return new Promise((resolve, reject) => {
          init.signal.addEventListener('abort', () => {
            pollRejected = true
            reject(Object.assign(new Error('aborted'), { name: 'AbortError' }))
          })
        })
      }
      return Promise.resolve(jsonResponse(200, { detached: true }))
    },
  })
  assert.equal(api.setToken('synthetic-observer-token'), true)
  const observer = createObserver({ api })
  await observer.attach(state, refA)
  const caller = new AbortController()
  const pending = observer.pollOnce(state, { signal: caller.signal })
  await tick()
  assert.ok(pollSignal instanceof AbortSignal, 'poll fetch must receive a real AbortSignal')
  assert.equal(pollSignal.aborted, false)
  caller.abort()
  const result = await pending
  assert.equal(pollRejected, true)
  assert.equal(pollSignal.aborted, true)
  assert.equal(result.ok, false)
  assert.equal(result.kind, 'aborted')

  // Handle abort also reaches the fetch signal.
  let secondSignal = null
  let resolveSecond
  const api2 = {
    attachSession: async (ref) => ok({ attachment_id: 'http-att-2', session_ref: ref }),
    pollAttachment: async (id, { signal, maxEvents }) => {
      assert.equal(maxEvents, 20)
      secondSignal = signal
      return new Promise(resolve => { resolveSecond = resolve })
    },
    detachAttachment: async () => ok({ detached: true }),
  }
  const observer2 = createObserver({ api: api2 })
  const state2 = stateFor(refA)
  await observer2.attach(state2, refA)
  const pending2 = observer2.pollOnce(state2)
  await tick()
  observer2.abort()
  assert.equal(secondSignal.aborted, true)
  resolveSecond(ok({ events: [], closed: false }))
  const late = await pending2
  assert.equal(late.kind, 'stale')
  assert.equal(state2.observer.events.length, 0)
})

test('late old attach cleanup and old logout never detach with a newer token or overwrite a newer attach', async () => {
  const state = stateFor(refA)
  const calls = []
  let resolveA
  let resolveB
  const api = createApi({
    fetchImpl: (url, init) => {
      calls.push({ url, init })
      if (url === '/v1/sessions/attach') {
        return new Promise(resolve => {
          if (!resolveA) resolveA = resolve
          else resolveB = resolve
        })
      }
      if (url.includes('/detach')) return Promise.resolve(jsonResponse(200, { detached: true }))
      return Promise.resolve(jsonResponse(200, { events: [], closed: false }))
    },
  })
  assert.equal(api.setToken('synthetic-old-token'), true)
  const observer = createObserver({ api })
  const first = observer.attach(state, refA)
  await tick()
  selectSession(state, refB)
  const second = observer.attach(state, refB)
  await tick()
  resolveB(jsonResponse(200, { attachment_id: 'http-att-B', session_ref: refB, mode: 'observe' }))
  const bResult = await second
  assert.equal(bResult.ok, true)
  assert.equal(observer.current?.attachmentId, 'http-att-B')
  assert.equal(state.observer.attachmentId, 'http-att-B')
  resolveA(jsonResponse(200, { attachment_id: 'http-att-A', session_ref: refA, mode: 'observe' }))
  const aResult = await first
  assert.equal(aResult.ok, false)
  assert.equal(aResult.kind, 'stale')
  assert.equal(observer.current?.attachmentId, 'http-att-B')
  assert.equal(state.observer.attachmentId, 'http-att-B')
  const detaches = calls.filter(call => call.url.includes('/detach'))
  assert.equal(detaches.length, 1)
  assert.ok(detaches[0].url.includes('/http-att-A/'))
  assert.ok(!detaches.some(call => call.url.includes('http-att-B')))
  assert.ok(detaches[0].init.headers.Authorization.includes('synthetic-old-token'))

  // Logout/clearToken then new token while an old attach is pending: the old
  // response is stale and no release may be sent with the new bearer.
  const state2 = stateFor(refA)
  const calls2 = []
  let resolveOld
  const api2 = createApi({
    fetchImpl: (url, init) => {
      calls2.push({ url, init })
      if (url === '/v1/sessions/attach') {
        return new Promise(resolve => { resolveOld = resolve })
      }
      return Promise.resolve(jsonResponse(200, { detached: true }))
    },
  })
  assert.equal(api2.setToken('synthetic-old-token-2'), true)
  const observer2 = createObserver({ api: api2 })
  const oldAttach = observer2.attach(state2, refA)
  await tick()
  // Simulate logout reset: auth epoch bump, token cleared, new login token.
  state2.authEpoch += 1
  state2.selectionEpoch += 1
  api2.clearToken()
  assert.equal(api2.setToken('synthetic-new-token-3'), true)
  resolveOld(jsonResponse(200, { attachment_id: 'http-att-old', session_ref: refA, mode: 'observe' }))
  const oldResult = await oldAttach
  assert.equal(oldResult.ok, false)
  assert.equal(oldResult.kind, 'stale')
  assert.equal(calls2.filter(call => call.url.includes('/detach')).length, 0)
  assert.equal(observer2.current, null)
})

test('late poll/foreign cleanup after switch or logout does not clear or overwrite a newer handle', async () => {
  const state = stateFor(refA)
  let resolvePoll
  let resolveDetach
  const detaches = []
  const api = {
    attachSession: async (ref) => ok({
      attachment_id: ref.native_session_id === 'new-native' ? 'http-att-new' : 'http-att-old',
      session_ref: ref,
    }),
    pollAttachment: () => new Promise(resolve => { resolvePoll = resolve }),
    detachAttachment: (id) => {
      detaches.push(id)
      return new Promise(resolve => { resolveDetach = resolve })
    },
  }
  const observer = createObserver({ api })
  await observer.attach(state, refA)
  const pendingPoll = observer.pollOnce(state)
  // Newer attach replaces the old handle while the old poll is still pending.
  const refNew = { ...refA, native_session_id: 'new-native' }
  selectSession(state, refNew)
  const newAttachPending = observer.attach(state, refNew)
  await tick()
  assert.ok(detaches.includes('http-att-old'))
  resolveDetach(ok({ detached: true }))
  const newAttach = await newAttachPending
  assert.equal(newAttach.ok, true)
  resolvePoll(ok({ events: [{ session_ref: refB, kind: 'foreign' }], closed: false }))
  const latePoll = await pendingPoll
  assert.equal(latePoll.ok, false)
  assert.equal(latePoll.kind, 'stale')
  assert.equal(observer.current?.attachmentId, 'http-att-new')
  assert.equal(state.observer.attachmentId, 'http-att-new')
  assert.ok(!detaches.includes('http-att-new'))
  assert.ok(detaches.includes('http-att-old'))

  // Foreign event cleanup awaits detach; a newer attach during that await must
  // not be overwritten by the old error observer.
  const state2 = stateFor(refA)
  let foreignPollResolve
  let detachResolve
  let pollCount = 0
  const api2 = {
    attachSession: async (ref) => ok({
      attachment_id: pollCount === 0 ? 'http-att-1' : 'http-att-2',
      session_ref: ref,
    }),
    pollAttachment: () => new Promise(resolve => { foreignPollResolve = resolve }),
    detachAttachment: () => new Promise(resolve => { detachResolve = resolve }),
  }
  const observer2 = createObserver({ api: api2 })
  await observer2.attach(state2, refA)
  pollCount = 1
  const foreignPending = observer2.pollOnce(state2)
  await tick()
  foreignPollResolve(ok({ events: [{ session_ref: refB, kind: 'foreign' }], closed: false }))
  await tick()
  selectSession(state2, refB)
  // Start newer attach while old foreign detach is still awaiting.
  const newer = observer2.attach(state2, refB)
  await tick()
  detachResolve(ok({ detached: true }))
  const foreignResult = await foreignPending
  assert.equal(foreignResult.kind, 'stale')
  await newer
  assert.equal(observer2.current?.attachmentId, 'http-att-2')
  assert.equal(state2.observer.attachmentId, 'http-att-2')
  assert.notEqual(state2.observer.status, 'error')
})
