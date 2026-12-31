import test from 'node:test'
import assert from 'node:assert/strict'
import {
  ensureRequestId,
  logicalRequestKey,
  refreshActivity,
  refreshApprovals,
  refreshSelectedTask,
  refreshTasks,
  submitCurrentTask,
  taskVisibleForRef,
  upsertTask,
} from '../tasks.mjs'
import {
  canSendTask,
  makeInitialState,
  selectSession,
  sessionKey,
} from '../state.mjs'

const refA = {
  installation: { environment_id: 'env-a', engine_id: 'dsh', installation_id: 'inst-a' },
  native_session_id: 'shared',
  project_id: 'proj-a',
}
const refB = {
  installation: { environment_id: 'env-a', engine_id: 'dsh', installation_id: 'inst-b' },
  native_session_id: 'shared',
  project_id: 'proj-b',
}
const entryA = {
  key: sessionKey(refA), ref: refA,
  capabilities: [{ name: 'session.send', supported: true }],
}

function stateWithSession(ref = refA, text = 'hello') {
  const state = makeInitialState()
  selectSession(state, ref)
  state.draft = text
  state.inventory.entries = [entryA]
  return state
}

function record({ state = 'unknown', requestId = 'req-1', ref = refA, taskId = 'task-1', error = null } = {}) {
  return {
    task: { task_id: taskId, request_id: requestId, session_ref: ref },
    state,
    result: state === 'completed' ? { accepted: true, requestId } : null,
    error_code: error ? 'NOT_VERIFIED' : null,
    error_message: error,
    cancel_requested: false,
    created_at: '2026-12-31T00:00:00Z',
    updated_at: '2026-12-31T00:00:00Z',
  }
}

function ok(data, status = 200) { return { ok: true, status, data } }
function fail(status, code, message, data) { return { ok: false, status, error: { code, message }, data } }

test('stable request_id per logical request and different per installation/text', () => {
  const state = makeInitialState()
  selectSession(state, refA)
  const id1 = ensureRequestId(state, refA, 'hello', () => 'fixed-1')
  const id2 = ensureRequestId(state, refA, 'hello', () => 'fixed-2')
  assert.equal(id1, 'fixed-1')
  assert.equal(id2, 'fixed-1')
  assert.equal(logicalRequestKey(refA, 'hello') === logicalRequestKey(refB, 'hello'), false)
  const id3 = ensureRequestId(state, refB, 'hello', () => 'fixed-3')
  assert.equal(id3, 'fixed-3')
})

test('task submission uses exact identity and true terminal completion only', async () => {
  const state = stateWithSession()
  const calls = []
  const api = {
    createTask: async (payload) => {
      calls.push(payload)
      return ok(record({ state: 'completed', requestId: payload.requestId }), 202)
    },
  }
  const result = await submitCurrentTask(api, state, { entry: entryA, idFactory: () => 'req-complete' })
  assert.equal(calls.length, 1)
  assert.deepEqual(calls[0], { sessionRef: refA, text: 'hello', requestId: 'req-complete' })
  assert.equal(result.ok, true)
  assert.equal(result.kind, 'terminal')
  assert.equal(result.status, 'completed')
  assert.equal(state.draft, '')
  assert.equal(state.selectedTask.state, 'completed')
  assert.equal(state.tasks.length, 1)
})

test('accepted-only unknown HTTP202 blocks repeat and never redispatches', async () => {
  const state = stateWithSession()
  let calls = 0
  const api = {
    createTask: async (payload) => {
      calls += 1
      return ok(record({ state: 'unknown', requestId: payload.requestId, error: 'accepted only: no completion path' }), 202)
    },
  }
  const first = await submitCurrentTask(api, state, { entry: entryA, idFactory: () => 'req-unknown' })
  assert.equal(calls, 1)
  assert.equal(first.ok, false)
  assert.equal(first.kind, 'unknown')
  assert.equal(first.status, 'unknown')
  assert.equal(state.blockedRequests[sessionKey(refA)].requestId, 'req-unknown')
  assert.equal(state.selectedTask.state, 'unknown')
  const second = await submitCurrentTask(api, state, { entry: entryA, idFactory: () => 'req-other' })
  assert.equal(second.kind, 'blocked')
  assert.equal(calls, 1)
  assert.equal(canSendTask(state, entryA).allowed, false)
})

test('accepted:false 502 with unknown TaskRecord also blocks and does not show completion', async () => {
  const state = stateWithSession()
  let calls = 0
  const api = {
    createTask: async (payload) => {
      calls += 1
      return fail(502, 'NOT_VERIFIED', 'adapter correlation failed', record({ state: 'unknown', requestId: payload.requestId }))
    },
  }
  const result = await submitCurrentTask(api, state, { entry: entryA, idFactory: () => 'req-false' })
  assert.equal(calls, 1)
  assert.equal(result.ok, false)
  assert.equal(result.kind, 'unknown')
  assert.equal(state.blockedRequests[sessionKey(refA)].requestId, 'req-false')
  assert.equal(canSendTask(state, entryA).allowed, false)
})

test('explicit failed 502 is verified terminal failure and does not auto-retry', async () => {
  const state = stateWithSession()
  let calls = 0
  const api = {
    createTask: async (payload) => {
      calls += 1
      return fail(502, 'ENGINE_ERROR', 'adapter reported failed', record({ state: 'failed', requestId: payload.requestId, error: 'adapter reported failed' }))
    },
  }
  const result = await submitCurrentTask(api, state, { entry: entryA, idFactory: () => 'req-failed' })
  assert.equal(calls, 1)
  assert.equal(result.status, 'failed')
  assert.equal(state.lastSubmit.status, 'failed')
  assert.equal(calls, 1)
})

test('disconnected outcome blocks repeat', async () => {
  const state = stateWithSession()
  let calls = 0
  const api = {
    createTask: async (payload) => {
      calls += 1
      return ok(record({ state: 'disconnected', requestId: payload.requestId }), 502)
    },
  }
  const result = await submitCurrentTask(api, state, { entry: entryA, idFactory: () => 'req-disconnected' })
  assert.equal(calls, 1)
  assert.equal(result.kind, 'disconnected')
  assert.equal(state.blockedRequests[sessionKey(refA)].requestId, 'req-disconnected')
  assert.equal(canSendTask(state, entryA).allowed, false)
})

test('denied 403 shows reason, stops and never reaches a second submission', async () => {
  const state = stateWithSession()
  let calls = 0
  const api = {
    createTask: async () => {
      calls += 1
      return fail(403, 'PERMISSION_REQUIRED', 'нет scoped grant session.send')
    },
  }
  const result = await submitCurrentTask(api, state, { entry: entryA, idFactory: () => 'req-denied' })
  assert.equal(calls, 1)
  assert.equal(result.kind, 'denied')
  assert.match(state.knownDenied[sessionKey(refA)], /session\.send/)
  assert.equal(canSendTask(state, entryA).allowed, false)
  const second = await submitCurrentTask(api, state, { entry: entryA })
  assert.equal(second.kind, 'blocked')
  assert.equal(calls, 1)
})

test('missing session.send capability sends zero requests', async () => {
  const state = stateWithSession()
  let calls = 0
  const api = { createTask: async () => { calls += 1; return ok(record(), 202) } }
  const result = await submitCurrentTask(api, state, {
    entry: { key: sessionKey(refA), ref: refA, capabilities: [{ name: 'session.send', supported: false, reason: 'disabled' }] },
  })
  assert.equal(result.kind, 'blocked')
  assert.equal(calls, 0)
  assert.equal(state.tasks.length, 0)
})

test('network timeout is structured unknown and blocks automatic retry', async () => {
  const state = stateWithSession()
  let calls = 0
  const api = {
    createTask: async () => {
      calls += 1
      return { ok: false, status: 0, kind: 'timeout', error: { code: 'TIMEOUT', message: 'timeout' } }
    },
  }
  const result = await submitCurrentTask(api, state, { entry: entryA, idFactory: () => 'req-timeout' })
  assert.equal(calls, 1)
  assert.equal(result.kind, 'unknown')
  assert.equal(state.blockedRequests[sessionKey(refA)].requestId, 'req-timeout')
  assert.equal(canSendTask(state, entryA).allowed, false)
})

test('foreign/unsafe TaskRecord is never shown or completed', async () => {
  const state = stateWithSession()
  const api = {
    createTask: async (payload) => ok(record({ state: 'completed', requestId: payload.requestId, ref: refB }), 202),
  }
  const result = await submitCurrentTask(api, state, { entry: entryA, idFactory: () => 'req-foreign' })
  assert.equal(result.ok, false)
  assert.equal(result.kind, 'unknown')
  assert.equal(state.selectedTask, null)
  assert.equal(state.tasks.length, 0)
  assert.equal(state.blockedRequests[sessionKey(refA)].requestId, 'req-foreign')
})

test('401 clears session data and reports auth', async () => {
  const state = stateWithSession()
  const api = { createTask: async () => fail(401, 'NOT_AUTHENTICATED', 'nope') }
  const result = await submitCurrentTask(api, state, { entry: entryA, idFactory: () => 'req-auth' })
  assert.equal(result.kind, 'auth')
  assert.equal(state.selectedRef, null)
  assert.equal(state.history.messages.length, 0)
})

test('stale response after switching installation is ignored', async () => {
  const state = stateWithSession(refA)
  let resolveRequest
  const api = {
    createTask: () => new Promise(resolve => { resolveRequest = resolve }),
  }
  const pending = submitCurrentTask(api, state, { entry: entryA, idFactory: () => 'req-stale' })
  // Switch to another installation with the same native_session_id.
  const entryB = { key: sessionKey(refB), ref: refB, capabilities: [{ name: 'session.send', supported: true }] }
  selectSession(state, refB)
  state.draft = 'hello B'
  state.inventory.entries = [entryA, entryB]
  resolveRequest(ok(record({ state: 'completed', requestId: 'req-stale', ref: refA }), 202))
  const result = await pending
  assert.equal(result.kind, 'stale')
  assert.equal(state.selectedKey, sessionKey(refB))
  assert.equal(state.selectedTask, null)
  assert.equal(state.tasks.length, 0)
})

test('task list/get and approvals/questions filter exact full SessionRef', async () => {
  const state = stateWithSession(refA)
  state.inventory.entries = [entryA]
  const allowedKeys = new Set([sessionKey(refA)])
  const tasks = [
    record({ state: 'completed', requestId: 'r1', ref: refA, taskId: 't1' }),
    record({ state: 'completed', requestId: 'r2', ref: refB, taskId: 't2' }),
  ]
  const api = {
    listTasks: async () => ok({ items: tasks }),
    approvals: async () => ok({ items: [
      { id: 'a1', kind: 'approval', session_ref: refA, action: 'fixture', state: 'pending', native_applied: false },
      { id: 'a2', kind: 'approval', session_ref: refB, action: 'foreign', state: 'pending', native_applied: false },
    ] }),
    questions: async () => ok({ items: [
      { id: 'q1', kind: 'question', session_ref: refA, action: 'fixture yes/no', state: 'pending', native_applied: false },
    ] }),
  }
  const list = await refreshTasks(api, state, { allowedKeys })
  assert.equal(list.ok, true)
  assert.equal(state.tasks.length, 1)
  assert.equal(state.tasks[0].task.session_ref.installation.installation_id, 'inst-a')
  assert.equal(taskVisibleForRef(state.tasks[0], refA), true)
  assert.equal(taskVisibleForRef(state.tasks[0], refB), false)
  await refreshApprovals(api, state)
  assert.equal(state.approvals.items.length, 1)
  assert.equal(state.approvals.items[0].id, 'a1')
  assert.equal(state.questions.items.length, 1)
})

test('activity events only show exact selected session_ref', async () => {
  const state = stateWithSession(refA)
  const api = {
    refreshEvents: async ({ environmentId, installationId, sessionId, limit }) => {
      assert.deepEqual({ environmentId, installationId, sessionId, limit }, { environmentId: 'env-a', installationId: 'inst-a', sessionId: 'shared', limit: 50 })
      return ok({
        events: [
          { event_id: 'e1', session_ref: refA },
          { event_id: 'e2', session_ref: refB },
          { event_id: 'e3' },
        ],
        cursor: 3,
        gap: false,
        denied: false,
      })
    },
  }
  await refreshActivity(api, state)
  assert.equal(state.activity.events.length, 1)
  assert.equal(state.activity.events[0].event_id, 'e1')
  assert.equal(state.activity.cursor, 3)
})

test('upsertTask deduplicates by task id', () => {
  const first = record({ taskId: 't1', requestId: 'r1' })
  const second = record({ taskId: 't2', requestId: 'r2' })
  const updated = record({ taskId: 't1', requestId: 'r1', state: 'completed' })
  const list = upsertTask(upsertTask([], first), second)
  assert.equal(list.length, 2)
  const list2 = upsertTask(list, updated)
  assert.equal(list2.length, 2)
  assert.equal(list2[0].state, 'completed')
})

const entryB = {
  key: sessionKey(refB), ref: refB,
  capabilities: [{ name: 'session.send', supported: true }],
}

function deferred() {
  let resolve
  const promise = new Promise(done => { resolve = done })
  return { promise, resolve }
}

test('pending is marked before dispatch; same payload stays blocked across switch/unknown while different payload is allowed', async () => {
  const state = stateWithSession(refA, 'same')
  state.inventory.entries = [entryA, entryB]
  const calls = []
  const ids = ['req-one', 'req-two', 'req-three']
  const first = deferred()
  const api = {
    createTask: (payload) => {
      calls.push({ ...payload, snapshot: { submitting: state.submitting, selected: state.selectedKey } })
      if (payload.requestId === 'req-one') return first.promise
      return Promise.resolve(ok(record({ state: 'completed', requestId: payload.requestId, ref: state.selectedRef, taskId: `task-${payload.requestId}` })))
    },
  }
  const p1 = submitCurrentTask(api, state, { entry: entryA, idFactory: () => ids.shift() })
  // Marked before the network await, even before the promise resolves.
  assert.equal(calls.length, 1)
  assert.equal(calls[0].requestId, 'req-one')
  assert.equal(calls[0].snapshot.submitting, true)
  assert.equal(Object.values(state.logicalRequests)[0].status, 'pending')
  assert.equal(state.submitting, true)
  const double = await submitCurrentTask(api, state, { entry: entryA, idFactory: () => ids.shift() })
  assert.equal(double.ok, false)
  assert.equal(calls.length, 1)
  assert.equal(state.requestId, 'req-one')

  // Switch to B while A is still pending; B can send its own task.
  selectSession(state, refB)
  state.draft = 'same'
  const bResult = await submitCurrentTask(api, state, { entry: entryB, idFactory: () => ids.shift() })
  assert.equal(bResult.ok, true)
  assert.equal(calls[1].requestId, 'req-two')
  assert.equal(calls[1].sessionRef.installation.installation_id, 'inst-b')

  // Old A request resolves with a network error after switch.
  first.resolve({ ok: false, status: 0, kind: 'network', error: { code: 'NETWORK', message: 'lost' } })
  const aResult = await p1
  assert.equal(aResult.ok, false)
  assert.equal(aResult.kind, 'stale')
  assert.equal(state.selectedKey, sessionKey(refB))

  selectSession(state, refA)
  state.draft = 'same'
  const blocked = await submitCurrentTask(api, state, { entry: entryA, idFactory: () => ids.shift() })
  assert.equal(blocked.ok, false)
  assert.equal(blocked.kind, 'blocked')
  assert.equal(calls.length, 2)
  assert.equal(ids.length, 1, 'static request ID must not be consumed or dispatched again')

  // A genuinely different payload is allowed with a new request ID.
  state.draft = 'different'
  const allowed = await submitCurrentTask(api, state, { entry: entryA, idFactory: () => ids.shift() })
  assert.equal(allowed.ok, true)
  assert.equal(calls.length, 3)
  assert.equal(calls[2].requestId, 'req-three')
  assert.equal(calls[2].text, 'different')

  // Retyping the original unresolved payload is still blocked.
  state.draft = 'same'
  assert.equal(canSendTask(state, entryA).allowed, false)
  const again = await submitCurrentTask(api, state, { entry: entryA, idFactory: () => ids.shift() })
  assert.equal(again.ok, false)
  assert.equal(calls.length, 3)
})

test('aborting and retyping keeps the same unresolved payload fail-closed with one dispatch', async () => {
  const state = stateWithSession(refA, 'hello')
  const calls = []
  const api = {
    createTask: (payload, { signal } = {}) => {
      calls.push(payload)
      return new Promise((resolve, reject) => {
        signal?.addEventListener('abort', () => {
          reject(Object.assign(new Error('aborted'), { name: 'AbortError' }))
        }, { once: true })
      })
    },
  }
  const controller = new AbortController()
  const pending = submitCurrentTask(api, state, {
    entry: entryA, signal: controller.signal, idFactory: () => 'req-abort',
  })
  assert.equal(calls.length, 1)
  controller.abort()
  const aborted = await pending
  assert.equal(aborted.ok, false)
  assert.equal(aborted.kind, 'aborted')
  assert.equal(state.submitting, false)
  assert.equal(Object.values(state.logicalRequests)[0].status, 'unknown')
  state.draft = 'hello'
  const second = await submitCurrentTask(api, state, { entry: entryA, idFactory: () => 'req-new' })
  assert.equal(second.ok, false)
  assert.equal(second.kind, 'blocked')
  assert.equal(calls.length, 1)
  assert.equal(calls[0].requestId, 'req-abort')
})

test('exact task records reconcile only verified terminal states; pending/unknown/foreign keep blocking', async () => {
  const state = stateWithSession(refA, 'hello')
  state.inventory.entries = [entryA, entryB]
  const ids = ['req-one', 'req-two']
  let resolveSubmit
  const api = {
    createTask: () => new Promise(resolve => { resolveSubmit = resolve }),
    listTasks: async () => ok({ items: [] }),
    getTask: async () => ok(null),
  }
  const pending = submitCurrentTask(api, state, { entry: entryA, idFactory: () => ids.shift() })
  resolveSubmit({ ok: false, status: 0, kind: 'network', error: { code: 'NETWORK', message: 'lost' } })
  await pending
  selectSession(state, refB)
  selectSession(state, refA)
  state.draft = 'hello'
  assert.equal(canSendTask(state, entryA).allowed, false)

  // Unknown record with exact identity stays unresolved.
  const unknownApi = {
    ...api,
    listTasks: async () => ok({ items: [record({ state: 'unknown', requestId: 'req-one', ref: refA, taskId: 'task-1' })] }),
  }
  await refreshTasks(unknownApi, state, { allowedKeys: new Set([sessionKey(refA), sessionKey(refB)]) })
  assert.equal(canSendTask(state, entryA).allowed, false)

  // Foreign identity with the same request_id does not reconcile.
  const foreignApi = {
    ...api,
    listTasks: async () => ok({ items: [record({ state: 'completed', requestId: 'req-one', ref: refB, taskId: 'task-2' })] }),
  }
  await refreshTasks(foreignApi, state, { allowedKeys: new Set([sessionKey(refA), sessionKey(refB)]) })
  assert.equal(canSendTask(state, entryA).allowed, false)

  // Pending exact task is still not completion.
  const pendingApi = {
    ...api,
    listTasks: async () => ok({ items: [record({ state: 'working', requestId: 'req-one', ref: refA, taskId: 'task-3' })] }),
  }
  await refreshTasks(pendingApi, state, { allowedKeys: new Set([sessionKey(refA), sessionKey(refB)]) })
  assert.equal(canSendTask(state, entryA).allowed, false)

  // Verified terminal exact task resolves the unresolved payload.
  const terminalRecord = record({ state: 'completed', requestId: 'req-one', ref: refA, taskId: 'task-4' })
  const terminalApi = {
    ...api,
    listTasks: async () => ok({ items: [terminalRecord] }),
  }
  const refreshed = await refreshTasks(terminalApi, state, { allowedKeys: new Set([sessionKey(refA), sessionKey(refB)]) })
  assert.equal(refreshed.ok, true)
  assert.equal(canSendTask(state, entryA).allowed, true)
  assert.equal(state.tasks[0].task.task_id, 'task-4')
  assert.equal(state.selectedTask.task.task_id, 'task-4')
})

test('refreshSelectedTask reconciles only an exact terminal TaskRecord', async () => {
  const state = stateWithSession(refA, 'hello')
  const ids = ['req-one']
  const api = {
    createTask: () => Promise.resolve({ ok: false, status: 0, kind: 'network', error: { code: 'NETWORK', message: 'lost' } }),
    getTask: async () => ok(null),
  }
  await submitCurrentTask(api, state, { entry: entryA, idFactory: () => ids.shift() })
  state.draft = 'hello'
  assert.equal(canSendTask(state, entryA).allowed, false)
  const pendingApi = { ...api, getTask: async () => ok(record({ state: 'accepted', requestId: 'req-one', ref: refA, taskId: 'task-1' })) }
  const pending = await refreshSelectedTask(pendingApi, state, 'task-1')
  assert.equal(pending.ok, true)
  assert.equal(canSendTask(state, entryA).allowed, false)
  const foreignApi = { ...api, getTask: async () => ok(record({ state: 'completed', requestId: 'req-one', ref: refB, taskId: 'task-2' })) }
  const foreign = await refreshSelectedTask(foreignApi, state, 'task-2')
  assert.equal(foreign.ok, false)
  assert.equal(canSendTask(state, entryA).allowed, false)
  const terminalApi = { ...api, getTask: async () => ok(record({ state: 'failed', requestId: 'req-one', ref: refA, taskId: 'task-3' })) }
  const terminal = await refreshSelectedTask(terminalApi, state, 'task-3')
  assert.equal(terminal.ok, true)
  assert.equal(canSendTask(state, entryA).allowed, true)
})
