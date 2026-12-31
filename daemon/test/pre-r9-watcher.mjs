// P2-2: поколения web_watch, поздние webAuth/openMux, закрытие mux/subscription.
import assert from 'node:assert/strict'
import { createWatchSession } from '../src/watcher.mjs'

const results = []
const flush = async (rounds = 6) => {
  for (let index = 0; index < rounds; index += 1) await new Promise(resolve => setImmediate(resolve))
}
const deferred = () => {
  let resolve
  let reject
  const promise = new Promise((res, rej) => { resolve = res; reject = rej })
  return { promise, resolve, reject }
}
const check = (name, fn) => {
  try {
    fn()
    results.push(true)
    console.log(`PASS ${name}`)
  } catch (error) {
    results.push(false)
    console.log(`FAIL ${name} — ${error.message}`)
  }
}
const checkAsync = async (name, fn) => {
  try {
    await fn()
    results.push(true)
    console.log(`PASS ${name}`)
  } catch (error) {
    results.push(false)
    console.log(`FAIL ${name} — ${error.message}`)
  }
}

function makeHarness({ authResolvers = [], muxResolvers = [], openMuxImpl, streamThrows = false } = {}) {
  const state = {
    sent: [],
    openCalls: [],
    muxes: [],
    streamCalls: [],
    subscriptions: [],
  }
  let authIndex = 0
  let muxIndex = 0
  const webAuth = () => {
    const resolver = authResolvers[authIndex++]
    return resolver ? resolver.promise : Promise.resolve(`cookie-${authIndex}`)
  }
  const openMux = async (base, cookie, opts) => {
    state.openCalls.push({ base, cookie, signal: opts?.signal })
    if (openMuxImpl) return openMuxImpl(base, cookie, opts)
    const resolver = muxResolvers[muxIndex++]
    return resolver ? resolver.promise : Promise.resolve(makeMux())
  }
  const send = message => state.sent.push(message)
  const session = createWatchSession({ webAuth, openMux, send, webBase: 'http://web.test' })
  function makeMux() {
    const mux = {
      closed: 0,
      close() { this.closed += 1 },
      stream(endpoint, payload, handlers) {
        state.streamCalls.push({ endpoint, payload, handlers })
        if (streamThrows) throw new Error('stream boom')
        const subscription = { closed: 0, close() { this.closed += 1 } }
        mux.handlers = handlers
        mux.subscription = subscription
        state.subscriptions.push(subscription)
        return subscription
      },
    }
    state.muxes.push(mux)
    return mux
  }
  return { session, state, makeMux }
}

await checkAsync('late openMux from replaced generation is closed and never streamed', async () => {
  const authA = deferred()
  const authB = deferred()
  const muxA = deferred()
  const muxB = deferred()
  const h = makeHarness({ authResolvers: [authA, authB], muxResolvers: [muxA, muxB] })
  h.session.start('s-a')
  authA.resolve('cookie-a')
  await flush()
  assert.equal(h.state.openCalls.length, 1, 'first generation waiting on openMux')
  h.session.start('s-b')
  authB.resolve('cookie-b')
  await flush()
  assert.equal(h.state.openCalls.length, 2, 'two openMux calls in flight')
  assert.equal(h.state.openCalls[1].cookie, 'cookie-b')
  assert.equal(h.state.openCalls[1].signal.aborted, false)
  const oldMux = h.makeMux()
  muxA.resolve(oldMux)
  await flush()
  assert.equal(oldMux.closed, 1, 'stale mux closed')
  assert.equal(h.state.streamCalls.length, 0, 'stale mux never streamed')
  assert.equal(h.state.sent.length, 0, 'no frames/errors from stale generation')
  const newMux = h.makeMux()
  muxB.resolve(newMux)
  await flush()
  assert.equal(newMux.closed, 0)
  assert.equal(h.state.streamCalls.length, 1)
  newMux.handlers.onItem({ type: 'event', event: { type: 'turn/start' } })
  newMux.handlers.onItem({ type: 'event', event: { type: 'assistant/message' } })
  newMux.handlers.onItem({ type: 'event', event: { type: 'turn/end' } })
  newMux.handlers.onItem({ type: 'event', event: { type: 'turn/end' } })
  newMux.handlers.onEnd()
  const frames = h.state.sent.filter(item => item.type === 'web_frame')
  const ends = h.state.sent.filter(item => item.type === 'web_end')
  assert.equal(frames.length, 4)
  assert.equal(ends.length, 1, 'web_end ровно один на turn/end + onEnd')

  // Следующее поколение закрывает активный mux/subscription; старые callback'и инертны.
  h.session.start('s-c')
  await flush()
  assert.equal(newMux.closed, 1, 'previous active mux closed on replacement')
  assert.equal(newMux.subscription.closed, 1, 'previous subscription closed')
  newMux.handlers.onItem({ type: 'event', event: { type: 'turn/start' } })
  newMux.handlers.onError(new Error('old error'))
  assert.equal(h.state.sent.filter(item => item.type === 'web_frame').length, 4, 'stale callbacks ignored')
  assert.equal(h.state.sent.filter(item => item.type === 'error').length, 0, 'stale error ignored')
})

await checkAsync('close during pending auth or mux leaves no open stream and closes late mux', async () => {
  const authA = deferred()
  const h = makeHarness({ authResolvers: [authA] })
  h.session.start('s-a')
  h.session.close()
  authA.resolve('cookie-a')
  await flush()
  assert.equal(h.state.openCalls.length, 0, 'closed before auth should not open mux')

  const authD = deferred()
  const muxD = deferred()
  const h2 = makeHarness({ authResolvers: [authD], muxResolvers: [muxD] })
  h2.session.start('s-d')
  authD.resolve('cookie-d')
  await flush()
  assert.equal(h2.state.openCalls.length, 1, 'openMux started')
  h2.session.close()
  const lateMux = h2.makeMux()
  muxD.resolve(lateMux)
  await flush()
  assert.equal(lateMux.closed, 1, 'late mux closed after close')
  assert.equal(h2.state.streamCalls.length, 0, 'closed session never streams')
  assert.equal(h2.state.sent.length, 0, 'closed session sends nothing')
  h2.session.start('s-after-close')
  await flush()
  assert.equal(h2.state.openCalls.length, 1, 'start after close is inert')
})

await checkAsync('webAuth rejection on stale generation is suppressed, current reports error', async () => {
  const authA = deferred()
  const authB = deferred()
  const h = makeHarness({ authResolvers: [authA, authB] })
  h.session.start('s-a')
  h.session.start('s-b')
  authA.reject(new Error('old auth failed'))
  await flush()
  assert.equal(h.state.sent.length, 0, 'stale auth error suppressed')
  authB.reject(new Error('current auth failed'))
  await flush()
  assert.equal(h.state.sent.length, 1)
  assert.equal(h.state.sent[0].code, 'WEB_STREAM')
  assert.match(h.state.sent[0].message, /current auth failed/)
})

await checkAsync('mux.stream throwing closes mux and reports typed error once', async () => {
  const h = makeHarness({ streamThrows: true })
  h.session.start('s-throw')
  await flush()
  assert.equal(h.state.muxes.length, 1)
  assert.equal(h.state.muxes[0].closed, 1, 'mux closed when stream setup throws')
  assert.equal(h.state.sent.length, 1)
  assert.equal(h.state.sent[0].code, 'WEB_STREAM')
  assert.match(h.state.sent[0].message, /stream boom/)
})

const failed = results.filter(ok => !ok).length
if (failed > 0) {
  console.log(`FAILED ${failed}/${results.length}`)
  process.exit(1)
}
console.log(`OK ${results.length}/${results.length}`)
