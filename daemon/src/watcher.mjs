// Жизненный цикл web_watch на одном WS-сокете: поколения, отмена поздних
// webAuth/openMux и закрытие mux/subscription без утечек.

/**
 * @param {object} deps
 * @param {() => Promise<string>} deps.webAuth
 * @param {(base: string, cookie: string, opts: object) => Promise<object>} deps.openMux
 * @param {(message: object) => void} deps.send
 * @param {string} deps.webBase
 */
export function createWatchSession({ webAuth, openMux, send, webBase }) {
  let closed = false
  let generation = 0
  let watcher = null

  const closeWatcher = current => {
    if (!current) return
    try { current.controller.abort() } catch {}
    try { current.subscription?.close?.() } catch {}
    try { current.mux?.close?.() } catch {}
    current.mux = null
    current.subscription = null
  }

  function start(sessionId) {
    if (closed) return
    const currentGeneration = ++generation
    const controller = new AbortController()
    const previous = watcher
    watcher = null
    if (previous) closeWatcher(previous)
    const current = {
      controller,
      mux: null,
      subscription: null,
      close() { closeWatcher(current) },
    }
    watcher = current
    const isCurrent = () => !closed && currentGeneration === generation
    ;(async () => {
      try {
        const cookie = await webAuth()
        if (!isCurrent()) return
        const mux = await openMux(webBase, cookie, { signal: controller.signal })
        current.mux = mux
        if (!isCurrent()) {
          try { mux.close?.() } catch {}
          current.mux = null
          return
        }
        // Поток session/follow после завершения хода не закрывается, поэтому
        // web_end сами не придёт: закрытием считаем turn/end. Флаг сбрасывается
        // на новом turn/start — иначе второй ход в той же подписке остался бы
        // без web_end. Если поток закроется сам, дубль для последнего хода
        // подавляется тем же флагом.
        let ended = false
        const endOnce = () => {
          if (!isCurrent() || ended) return
          ended = true
          send({ type: 'web_end' })
        }
        let subscription
        try {
          subscription = mux.stream('session/follow', {
            args: { request: { address: { kind: 'session', sessionId }, assistantStream: true } },
          }, {
            onItem: frame => {
              if (!isCurrent()) return
              send({ type: 'web_frame', frame })
              if (frame?.type !== 'event') return
              if (frame.event?.type === 'turn/start') ended = false
              else if (frame.event?.type === 'turn/end') endOnce()
            },
            onError: error => {
              if (!isCurrent()) return
              send({ type: 'error', code: 'WEB_STREAM', message: error.message })
            },
            onEnd: endOnce,
          })
        } catch (error) {
          current.close()
          if (isCurrent()) send({ type: 'error', code: 'WEB_STREAM', message: error.message })
          return
        }
        current.subscription = subscription
        if (!isCurrent()) current.close()
      } catch (error) {
        if (!isCurrent()) return
        send({ type: 'error', code: 'WEB_STREAM', message: error.message })
      }
    })()
  }

  function close() {
    if (closed) return
    closed = true
    generation += 1
    const current = watcher
    watcher = null
    if (current) closeWatcher(current)
  }

  return { start, close }
}
