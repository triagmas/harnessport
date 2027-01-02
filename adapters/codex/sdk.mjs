// Codex read-only bounded native history. Codex CLI sessions are JSONL/JSONL.zst
// rollout files under ~/.codex/sessions/YYYY/MM/DD/.
import { closeSync, createReadStream, existsSync, fstatSync, opendirSync, openSync, readSync, realpathSync, statSync } from 'node:fs'
import { homedir } from 'node:os'
import { join, resolve, sep } from 'node:path'
import { createZstdDecompress, zstdDecompressSync } from 'node:zlib'
import { createHash } from 'node:crypto'

export const LIMITS = {
  max_files: 5000,
  max_dirs: 2000,
  max_depth: 6,
  max_entries_scanned: 50000,
  max_file_bytes: 64 * 1024 * 1024,
  max_expanded_bytes: 128 * 1024 * 1024,
  max_header_bytes: 64 * 1024,
  max_scan_bytes: 512 * 1024 * 1024,
  max_records: 20000,
  max_line_bytes: 1024 * 1024,
  max_messages: 5000,
  max_cursor_events: 1000,
}

export class CodexError extends Error {
  constructor(code, message) { super(message); this.name = 'CodexError'; this.code = code }
}

export class CodexSource {
  #root
  #realRoot = null
  #limits
  #opendir
  #skipped
  #scanInfo = { truncated: false, reason: null }

  constructor({ sessionsRoot, limits = {}, opendir = opendirSync }) {
    this.#root = resolve(sessionsRoot)
    this.#limits = { ...LIMITS, ...limits }
    this.#opendir = opendir
    this.#skipped = { malformed: 0, symlink: 0, oversized: 0, nested: 0, unsupported: 0 }
  }

  skipped() { return { ...this.#skipped } }

  scanInfo() { return { ...this.#scanInfo } }

  #assertReady() {
    if (!existsSync(this.#root)) throw new CodexError('NOT_INSTALLED', `каталог Codex sessions не найден: ${this.#root}`)
    this.#realRoot ??= realpathSync(this.#root)
  }

  #contained(path) {
    const real = realpathSync(path)
    const prefix = this.#realRoot.endsWith(sep) ? this.#realRoot : this.#realRoot + sep
    return real.startsWith(prefix)
  }

  #readRaw(path, stat) {
    const compressed = path.endsWith('.zst')
    if (stat.size > this.#limits.max_file_bytes) {
      this.#skipped.oversized += 1
      return null
    }
    const fd = openSync(path, 'r')
    let buffer
    try {
      const before = fstatSync(fd)
      if (!before.isFile() || before.dev !== stat.dev || before.ino !== stat.ino
        || before.size !== stat.size || before.size > this.#limits.max_file_bytes) {
        throw new CodexError('SESSION_NOT_FOUND', 'файл Codex изменён/превышает лимит')
      }
      buffer = Buffer.alloc(before.size)
      let offset = 0
      while (offset < buffer.length) {
        const read = readSync(fd, buffer, offset, buffer.length - offset, offset)
        if (read <= 0) break
        offset += read
      }
      const after = fstatSync(fd)
      if (offset !== buffer.length || after.size !== before.size || after.mtimeMs !== before.mtimeMs) {
        throw new CodexError('SESSION_NOT_FOUND', 'файл Codex изменён во время чтения')
      }
    } finally { closeSync(fd) }
    if (compressed) {
      try {
        buffer = zstdDecompressSync(buffer, { maxOutputLength: this.#limits.max_expanded_bytes })
      } catch {
        throw new CodexError('ENGINE_ERROR', 'не удалось распаковать Codex JSONL.zst (лимит/повреждение)')
      }
    }
    return buffer.toString('utf8')
  }

  // Discovery читает только header; полный rollout и zstd-body не разворачиваются.
  async #zstdHeader(path, stat) {
    let fd
    try { fd = openSync(path, 'r') } catch { throw new CodexError('SESSION_NOT_FOUND', 'Codex zstd не открывается') }
    let before
    try { before = fstatSync(fd) } catch (error) { closeSync(fd); throw new CodexError('SESSION_NOT_FOUND', 'Codex zstd fstat не удался') }
    if (!before.isFile() || before.dev !== stat.dev || before.ino !== stat.ino
      || before.size !== stat.size || before.size > this.#limits.max_file_bytes) {
      closeSync(fd)
      throw new CodexError('SESSION_NOT_FOUND', 'Codex zstd файл изменён/превышает лимит')
    }
    if (before.size === 0) { closeSync(fd); return null }
    let reader = null
    let decoder = null
    try {
      reader = createReadStream(path, { fd, start: 0, end: before.size - 1, autoClose: true })
      decoder = createZstdDecompress()
    } catch (error) {
      if (reader) reader.destroy()
      else { try { closeSync(fd) } catch {} }
      throw new CodexError('ENGINE_ERROR', 'Codex zstd stream не создан')
    }
    const chunks = []
    let total = 0
    let timer
    const deadline = new Promise((_, reject) => {
      timer = setTimeout(() => reject(new CodexError('ENGINE_ERROR', 'таймаут чтения Codex zstd header')), 5000)
    })
    reader.on('error', error => decoder.destroy(error))
    const consume = (async () => {
      for await (const chunk of reader.pipe(decoder)) {
        const newline = chunk.indexOf(10)
        const usable = newline >= 0 ? chunk.subarray(0, newline) : chunk
        total += usable.length
        if (total > this.#limits.max_header_bytes) {
          throw new CodexError('UNSUPPORTED', 'Codex header превышает лимит')
        }
        chunks.push(usable)
        if (newline >= 0) return Buffer.concat(chunks).toString('utf8')
      }
      return Buffer.concat(chunks).toString('utf8')
    })()
    try {
      return await Promise.race([consume, deadline])
    } finally {
      clearTimeout(timer)
      reader.destroy()
      decoder.destroy()
    }
  }

  async #header(path, stat) {
    if (path.endsWith('.zst')) {
      const line = await this.#zstdHeader(path, stat)
      return line === null ? null : this.#parseHeaderLine(line)
    }
    const fd = openSync(path, 'r')
    try {
      const before = fstatSync(fd)
      if (!before.isFile() || before.dev !== stat.dev || before.ino !== stat.ino
        || before.size !== stat.size || before.size > this.#limits.max_file_bytes) return null
      const length = Math.min(before.size, this.#limits.max_header_bytes)
      const buffer = Buffer.alloc(length)
      readSync(fd, buffer, 0, length, 0)
      const newline = buffer.indexOf(10)
      const line = buffer.subarray(0, newline === -1 ? buffer.length : newline).toString('utf8')
      return this.#parseHeaderLine(line)
    } finally { closeSync(fd) }
  }

  #parseHeaderLine(line) {
    if (Buffer.byteLength(line, 'utf8') > this.#limits.max_line_bytes) { this.#skipped.unsupported += 1; return null }
    let header
    try { header = JSON.parse(line) } catch { this.#skipped.malformed += 1; return null }
    if (header?.type !== 'session_meta' || typeof header.payload?.id !== 'string') {
      this.#skipped.malformed += 1
      return null
    }
    return header
  }

  #parseFull(path, stat) {
    const text = this.#readRaw(path, stat)
    if (text === null) return null
    const lines = text.split('\n')
    if (lines.length && lines[lines.length - 1] === '') lines.pop()
    if (lines.length === 0 || lines.length > this.#limits.max_records) {
      this.#skipped.unsupported += 1
      return null
    }
    const records = []
    for (const line of lines) {
      if (Buffer.byteLength(line, 'utf8') > this.#limits.max_line_bytes) {
        this.#skipped.unsupported += 1
        return null
      }
      try { records.push(JSON.parse(line)) } catch {
        this.#skipped.malformed += 1
        return null
      }
    }
    const header = records[0]
    if (header?.type !== 'session_meta' || typeof header.payload?.id !== 'string') {
      this.#skipped.malformed += 1
      return null
    }
    return { records, header }
  }

  async list() {
    this.#assertReady()
    this.#skipped = { malformed: 0, symlink: 0, oversized: 0, nested: 0, unsupported: 0 }
    this.#scanInfo = { truncated: false, reason: null }
    const files = []
    const state = { dirs: 0, entries: 0, candidates: 0, bytes: 0 }
    let stop = false
    const walk = async (dir, depth) => {
      if (stop) return
      if (state.dirs >= this.#limits.max_dirs) throw new CodexError('ENGINE_ERROR', 'превышен лимит каталогов Codex')
      state.dirs += 1
      const handle = this.#opendir(dir)
      try {
        for (;;) {
          if (stop) break
          const entry = handle.readSync()
          if (!entry) break
          state.entries += 1
          if (state.entries > this.#limits.max_entries_scanned) throw new CodexError('ENGINE_ERROR', 'превышен лимит записей Codex')
          if (entry.isSymbolicLink()) { this.#skipped.symlink += 1; continue }
          const path = join(dir, entry.name)
          if (entry.isDirectory()) {
            if (depth >= this.#limits.max_depth) { this.#skipped.nested += 1; continue }
            if (this.#contained(path)) await walk(path, depth + 1)
            continue
          }
          if (!entry.isFile() || !/^rollout-.*\.jsonl(\.zst)?$/.test(entry.name)) continue
          state.candidates += 1
          if (state.candidates > this.#limits.max_files) throw new CodexError('ENGINE_ERROR', 'превышен лимит файлов Codex')
          const real = realpathSync(path)
          if (!this.#contained(real)) continue
          const stat = statSync(real)
          if (!stat.isFile() || stat.size > this.#limits.max_file_bytes) {
            this.#skipped.oversized += 1
            continue
          }
          if (state.bytes + stat.size > this.#limits.max_scan_bytes) {
            // Явный partial discovery: не читаем header за пределами бюджета
            // и не притворяемся, что список полон.
            this.#scanInfo = { truncated: true, reason: 'max_scan_bytes' }
            stop = true
            break
          }
          state.bytes += stat.size
          const header = await this.#header(real, stat)
          if (!header) continue
          const meta = header.payload
          files.push({
            path: real, id: meta.id, cwd: typeof meta.cwd === 'string' ? meta.cwd : '',
            created: header.timestamp ?? null, modified: new Date(stat.mtimeMs).toISOString(),
            model: null, cli_version: meta.cli_version ?? null, parent_thread_id: meta.parent_thread_id ?? null,
            size: stat.size, dev: stat.dev, ino: stat.ino, birthtime_ms: stat.birthtimeMs,
          })
        }
      } finally { handle.closeSync() }
    }
    await walk(this.#realRoot, 0)
    const seen = new Map()
    for (const file of files) {
      if (!file.id || !file.id.trim()) { this.#skipped.malformed += 1; continue }
      if (seen.has(file.id)) {
        this.#skipped.unsupported += 1
        seen.get(file.id).duplicate = true
        file.duplicate = true
      } else seen.set(file.id, file)
    }
    return [...seen.values()].filter(file => !file.duplicate)
  }

  async #info(id) {
    const files = await this.list()
    const matches = files.filter(file => file.id === id)
    if (matches.length === 0) {
      if (this.#scanInfo.truncated) {
        throw new CodexError('ENGINE_ERROR', `Codex session ${id} не проверена: discovery ограничена (${this.#scanInfo.reason})`)
      }
      throw new CodexError('SESSION_NOT_FOUND', `Codex session ${id} не найдена`)
    }
    if (matches.length > 1) throw new CodexError('ENGINE_ERROR', `Codex session ${id} неоднозначна: несколько файлов`)
    return matches[0]
  }

  async #load(id) {
    const info = await this.#info(id)
    const real = realpathSync(info.path)
    if (real !== info.path || !this.#contained(real)) {
      throw new CodexError('SESSION_NOT_FOUND', `Codex session ${id}: путь изменён`)
    }
    const stat = statSync(real)
    if (stat.dev !== info.dev || stat.ino !== info.ino || stat.size !== info.size) {
      throw new CodexError('SESSION_NOT_FOUND', `Codex session ${id}: identity изменена`)
    }
    const parsed = this.#parseFull(real, stat)
    if (!parsed || parsed.header.payload.id !== id) {
      throw new CodexError('SESSION_NOT_FOUND', `Codex session ${id}: файл изменён/повреждён`)
    }
    return { info, records: parsed.records }
  }

  #project(sessionId, record, index) {
    const payload = record?.payload
    if (record?.type !== 'response_item' || payload?.type !== 'message') return null
    if (payload.role !== 'user' && payload.role !== 'assistant') return null
    if (!Array.isArray(payload.content)) throw new CodexError('ENGINE_ERROR', 'Codex message.content не массив')
    const blocks = []
    for (const block of payload.content) {
      if (!['text', 'input_text', 'output_text'].includes(block?.type)) continue
      if (typeof block.text !== 'string') throw new CodexError('ENGINE_ERROR', 'Codex text block некорректен')
      blocks.push({ type: 'text', text: block.text })
    }
    return { id: `${sessionId}:${index}`, ordinal: index, role: payload.role, blocks, timestamp: record.timestamp ?? null }
  }

  async history(id) {
    const { info, records } = await this.#load(id)
    const messages = []
    let model = null
    for (let i = 0; i < records.length; i += 1) {
      const record = records[i]
      if (record.type === 'turn_context' && typeof record.payload?.model === 'string') model = record.payload.model
      const projected = this.#project(info.id, record, i)
      if (projected) messages.push(projected)
    }
    if (messages.length > this.#limits.max_messages) throw new CodexError('UNSUPPORTED', 'превышен лимит сообщений Codex')
    return { info, messages, model, parent_thread_id: info.parent_thread_id, cli_version: info.cli_version }
  }

  async watch(id, cursor, maxEvents) {
    const { info, records } = await this.#load(id)
    const anchor = `${info.dev}:${info.ino}:${Math.round(info.birthtime_ms)}:${info.id}`
    let decoded = null
    if (cursor && cursor.length > 4096) throw new CodexError('CURSOR_GAP', 'Codex cursor превышает лимит')
    if (cursor) {
      try { decoded = JSON.parse(Buffer.from(cursor, 'base64url').toString('utf8')) } catch { decoded = null }
      if (!decoded || decoded.anchor !== anchor || typeof decoded.prefix !== 'string'
        || !Number.isSafeInteger(decoded.ordinal) || decoded.ordinal < 0
        || decoded.ordinal >= records.length) {
        throw new CodexError('CURSOR_GAP', 'Codex cursor не найден: нужен reset')
      }
    }
    const start = decoded ? decoded.ordinal + 1 : 0
    if (start > records.length) throw new CodexError('CURSOR_GAP', 'Codex cursor за пределами истории')
    const prefixHash = (end) => {
      const hash = createHash('sha256')
      for (let i = 0; i < end; i += 1) hash.update(JSON.stringify(records[i]))
      return hash.digest('hex')
    }
    if (decoded && decoded.prefix !== prefixHash(decoded.ordinal + 1)) {
      throw new CodexError('CURSOR_GAP', 'Codex prefix изменён')
    }
    const events = []
    let last = decoded ? decoded.ordinal : -1
    for (let i = start; i < records.length; i += 1) {
      const projected = this.#project(info.id, records[i], i)
      if (projected) events.push({ type: 'message', ...projected })
      last = i
      if (events.length >= maxEvents) break
    }
    const next = last >= 0 ? Buffer.from(JSON.stringify({ ordinal: last, anchor, prefix: prefixHash(last + 1) }), 'utf8').toString('base64url') : null
    return { events, cursor: next, anchor, crc: prefixHash(last + 1) }
  }
}
