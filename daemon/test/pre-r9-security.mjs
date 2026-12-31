// P1-2: побайтово-безопасное сравнение секретов и строгие проверки write-запросов.
import assert from 'node:assert/strict'
import { Readable } from 'node:stream'
import {
  bearerCredential,
  DEFAULT_WRITE_BODY_LIMIT,
  isApprovedOrigin,
  isJsonContentType,
  readBoundedJson,
  sameToken,
} from '../src/security.mjs'

const results = []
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

check('sameToken: ASCII равенство и неравенство', () => {
  assert.equal(sameToken('abc123', 'abc123'), true)
  assert.equal(sameToken('abc123', 'abc124'), false)
  assert.equal(sameToken('', ''), true)
  assert.equal(sameToken(null, 'x'), false)
  assert.equal(sameToken('x', undefined), false)
  assert.equal(sameToken(123, '123'), false)
})

check('sameToken: Unicode одинаковой JS-длины, но разной UTF-8 длины не бросает', () => {
  // 'é' в UTF-8 — 2 байта, 'a' — 1 байт; JS .length у обеих строк 32.
  const unicode = 'é'.repeat(32)
  const ascii = 'a'.repeat(32)
  assert.equal(unicode.length, ascii.length)
  assert.notEqual(Buffer.byteLength(unicode, 'utf8'), Buffer.byteLength(ascii, 'utf8'))
  assert.equal(sameToken(unicode, ascii), false)
  assert.equal(sameToken('é'.repeat(32), 'é'.repeat(32)), true)
  // Смешанные многобайтовые символы ( surrogate pair / emoji ) тоже.
  const emoji = '😀'.repeat(16)
  assert.equal(sameToken(emoji, ascii), false)
  assert.equal(sameToken(emoji, emoji), true)
})

check('isApprovedOrigin: только точное совпадение из списка', () => {
  const origins = ['http://127.0.0.1:41800', 'http://localhost:41800']
  assert.equal(isApprovedOrigin({ headers: { origin: 'http://127.0.0.1:41800' } }, origins), true)
  assert.equal(isApprovedOrigin({ headers: { origin: 'http://127.0.0.1:41800.evil' } }, origins), false)
  assert.equal(isApprovedOrigin({ headers: { origin: 'http://127.0.0.1:4180' } }, origins), false)
  assert.equal(isApprovedOrigin({ headers: { origin: 'null' } }, origins), false)
  assert.equal(isApprovedOrigin({ headers: {} }, origins), false)
  assert.equal(isApprovedOrigin({ headers: { origin: ['http://127.0.0.1:41800'] } }, origins), false)
})

check('bearerCredential: только точная схема Bearer', () => {
  assert.equal(bearerCredential({ headers: { authorization: 'Bearer abc' } }), 'abc')
  assert.equal(bearerCredential({ headers: { authorization: 'bearer abc' } }), null)
  assert.equal(bearerCredential({ headers: { authorization: 'Basic abc' } }), null)
  assert.equal(bearerCredential({ headers: { authorization: 'Bearer' } }), null)
  assert.equal(bearerCredential({ headers: {} }), null)
})

check('isJsonContentType: media type application/json с параметрами', () => {
  assert.equal(isJsonContentType({ headers: { 'content-type': 'application/json' } }), true)
  assert.equal(isJsonContentType({ headers: { 'content-type': ' Application/JSON ; charset=utf-8' } }), true)
  assert.equal(isJsonContentType({ headers: { 'content-type': 'application/json-seq' } }), false)
  assert.equal(isJsonContentType({ headers: { 'content-type': 'text/json' } }), false)
  assert.equal(isJsonContentType({ headers: { 'content-type': 'text/plain' } }), false)
  assert.equal(isJsonContentType({ headers: {} }), false)
})

await checkAsync('readBoundedJson: валидный JSON в пределах лимита', async () => {
  const req = new Readable({ read() {} })
  const promise = readBoundedJson(req, { limit: 64, timeoutMs: 500 })
  req.push(Buffer.from('{"a":'))
  req.push(Buffer.from('1}'))
  req.push(null)
  const result = await promise
  assert.equal(result.ok, true)
  assert.deepEqual(result.value, { a: 1 })
})

await checkAsync('readBoundedJson: лимит, пустое тело, битый JSON', async () => {
  const makeReq = chunks => {
    const req = new Readable({ read() {} })
    for (const chunk of chunks) req.push(chunk)
    req.push(null)
    return req
  }
  const tooBig = await readBoundedJson(makeReq([Buffer.from('x'.repeat(65))]), { limit: 64, timeoutMs: 500 })
  assert.equal(tooBig.ok, false)
  assert.equal(tooBig.status, 413)
  const empty = await readBoundedJson(makeReq([]), { limit: 64, timeoutMs: 500 })
  assert.equal(empty.status, 400)
  const malformed = await readBoundedJson(makeReq([Buffer.from('{')]), { limit: 64, timeoutMs: 500 })
  assert.equal(malformed.status, 400)
  assert.equal(DEFAULT_WRITE_BODY_LIMIT, 64 * 1024)
})

const failed = results.filter(ok => !ok).length
if (failed > 0) {
  console.log(`FAILED ${failed}/${results.length}`)
  process.exit(1)
}
console.log(`OK ${results.length}/${results.length}`)
