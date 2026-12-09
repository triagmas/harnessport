import { test } from 'node:test'
import assert from 'node:assert/strict'
import { execFileSync } from 'node:child_process'
import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'

const scanner = join(dirname(fileURLToPath(import.meta.url)), 'scan-secrets.mjs')

test('nested target/ is scanned; only repository-root target/ is skipped', () => {
  const root = mkdtempSync(join(tmpdir(), 'harnessport-scan-'))
  try {
    const nested = join(root, 'fixture', 'target')
    mkdirSync(nested, { recursive: true })
    writeFileSync(join(nested, 'leak.txt'), ['sk', 'abcdefghijklmnopqrstuvwxyz012345'].join('-') + '\n')
    const output = execFileSync(process.execPath, [scanner, root], { encoding: 'utf8' })
    assert.match(output, /fixture[\/\\]target[\/\\]leak\.txt/)
    assert.match(output, /ШАБЛОН/)
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})
