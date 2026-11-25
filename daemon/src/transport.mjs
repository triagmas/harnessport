/**
 * Вендоренная копия JsonRpcLineTransport из @deepseek-ai/dsh-sdk-protocol
 * (MIT), файл src/transport.ts, версия установки DSH 0.2.2-rc.3.
 *
 * Типы TypeScript удалены, поведение сохранено один-в-один: построчный
 * JSON-RPC 2.0, кадр с id+method — запрос, с id — ответ, с method — уведомление;
 * битые строки игнорируются, сбои обработчика уходят кадром -32603.
 *
 * npm-версия пакета — 0.0.1-rc.1, установленная — 0.2.2-rc.3; переносить
 * .d.ts без реализации нельзя, поэтому здесь JS-копия рантайма.
 */
import { randomUUID } from 'node:crypto'
import { StringDecoder } from 'node:string_decoder'

/** Версия DSH, с которой снята эта копия. Проверяется при старте демона. */
export const VENDORED_FROM = '0.2.2-rc.3'

/** Ошибка ответа JSON-RPC: сохраняет проводные code и data. */
export class JsonRpcResponseError extends Error {
  constructor(code, message, data) {
    super(message)
    this.name = 'JsonRpcResponseError'
    this.code = code
    this.data = data
  }
}

/** Построчный JSON-RPC поверх потоков, которыми владеет вызывающий. */
export class JsonRpcLineTransport {
  constructor(input, output) {
    this.input = input
    this.output = output
    this.buffer = ''
    this.failure = undefined
    this.decoder = new StringDecoder('utf8')
    this.started = false
    this.requestHandler = undefined
    this.notificationHandler = undefined
    this.pending = new Map()
  }

  /** Подписать слушатели входа и начать читать кадры. Идемпотентно. */
  start() {
    if (this.started) return
    this.started = true
    this.input.on('data', this.onData)
    this.input.on('error', this.onInputError)
    this.input.on('end', this.onInputEnd)
  }

  /** Снять слушатели и отклонить ожидающие и будущие запросы. */
  close() {
    this.input.off('data', this.onData)
    this.input.off('error', this.onInputError)
    this.input.off('end', this.onInputEnd)
    this.failPending(new Error('JSON-RPC transport closed'))
  }

  onRequest(handler) { this.requestHandler = handler }
  onNotification(handler) { this.notificationHandler = handler }

  request(method, params, signal) {
    if (this.failure !== undefined) return Promise.reject(this.failure)
    const id = `req_${randomUUID().replaceAll('-', '')}`
    const message = { jsonrpc: '2.0', id, method, params }
    return new Promise((resolve, reject) => {
      let detach = () => {}
      if (signal !== undefined) {
        if (signal.aborted) { reject(abortError(signal.reason)); return }
        const onAbort = () => { this.pending.delete(id); reject(abortError(signal.reason)) }
        signal.addEventListener('abort', onAbort, { once: true })
        detach = () => { signal.removeEventListener('abort', onAbort) }
      }
      this.pending.set(id, {
        resolve: value => { detach(); resolve(value) },
        reject: error => { detach(); reject(error) },
      })
      try { this.write(message) } catch (error) {
        this.pending.delete(id)
        detach()
        reject(error instanceof Error ? error : new Error(String(error)))
      }
    })
  }

  notify(method, params) {
    this.write(params === undefined ? { jsonrpc: '2.0', method } : { jsonrpc: '2.0', method, params })
  }

  /** Дождаться колбэков записи; пустой барьер не пишет байтов. */
  flush() {
    return new Promise((resolve, reject) => {
      this.output.write('', error => { if (error) reject(error); else resolve() })
    })
  }

  onData = chunk => {
    this.buffer += typeof chunk === 'string' ? chunk : this.decoder.write(chunk)
    this.drainLines()
  }

  drainLines() {
    for (;;) {
      const newline = this.buffer.indexOf('\n')
      if (newline < 0) break
      const line = this.buffer.slice(0, newline).trim()
      this.buffer = this.buffer.slice(newline + 1)
      if (!line) continue
      void this.handleLine(line)
    }
  }

  onInputError = error => { this.failPending(error) }

  onInputEnd = () => {
    this.buffer += this.decoder.end()
    this.drainLines()
    this.failPending(new Error('JSON-RPC input closed'))
  }

  async handleLine(line) {
    let message
    try { message = JSON.parse(line) } catch { return }
    if (!message || typeof message !== 'object') return
    const frame = message
    const id = frame.id
    const method = frame.method
    if ((typeof id === 'string' || typeof id === 'number') && typeof method === 'string') {
      await this.handleIncomingRequest(id, method, objectParams(frame.params))
      return
    }
    if (typeof id === 'string' || typeof id === 'number') {
      this.handleIncomingResponse(id, frame)
      return
    }
    if (typeof method === 'string') this.notificationHandler?.(method, objectParams(frame.params))
  }

  async handleIncomingRequest(id, method, params) {
    const handler = this.requestHandler
    if (!handler) { this.writeError(id, -32601, `method not found: ${method}`); return }
    try {
      const result = await handler(method, params)
      this.write({ jsonrpc: '2.0', id, result })
    } catch (error) {
      this.writeError(id, -32603, error instanceof Error ? error.message : String(error))
    }
  }

  handleIncomingResponse(id, frame) {
    const pending = this.pending.get(id)
    if (!pending) return
    this.pending.delete(id)
    if (frame.error && typeof frame.error === 'object') {
      const error = frame.error
      pending.reject(new JsonRpcResponseError(
        typeof error.code === 'number' ? error.code : undefined,
        typeof error.message === 'string' ? error.message : 'JSON-RPC error',
        error.data,
      ))
      return
    }
    pending.resolve(frame.result)
  }

  writeError(id, code, message) { this.write({ jsonrpc: '2.0', id, error: { code, message } }) }

  write(message) { this.output.write(`${JSON.stringify(message)}\n`) }

  failPending(error) {
    this.failure ??= error
    const pending = [...this.pending.values()]
    this.pending.clear()
    for (const waiter of pending) waiter.reject(error)
  }
}

/** Привести params к plain object: массивы и скаляры схлопываются в {}. */
function objectParams(params) {
  return params && typeof params === 'object' && !Array.isArray(params) ? params : {}
}

/** Нормализовать причину отмены в Error. */
function abortError(reason) {
  return reason instanceof Error ? reason : new Error(`JSON-RPC request aborted: ${String(reason)}`)
}
