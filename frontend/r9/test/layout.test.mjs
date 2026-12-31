import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'

const css = readFileSync(new URL('../styles.css', import.meta.url), 'utf8')

function block(selectorPattern) {
  const match = new RegExp(`${selectorPattern}\\s*\\{([^}]*)\\}`, 'm').exec(css)
  return match ? match[1] : ''
}

test('desktop inspector is a fourth grid column that reserves space instead of overlaying', () => {
  const open = block('\\.r9-shell\\.inspector-open')
  assert.match(open, /grid-template-columns:\s*284px minmax\(0,\s*1fr\) 44px clamp\(280px,\s*32vw,\s*360px\)/)
  const collapsedOpen = block('\\.r9-shell\\.sidebar-collapsed\\.inspector-open')
  assert.match(collapsedOpen, /grid-template-columns:\s*0 minmax\(0,\s*1fr\) 44px clamp\(280px,\s*32vw,\s*360px\)/)
  const base = block('\\.inspector')
  assert.match(base, /position:\s*relative/)
  assert.match(base, /grid-column:\s*4/)
  assert.match(base, /margin:\s*8px 8px 8px 0/)
  assert.match(base, /min-width:\s*0/)
  assert.doesNotMatch(base, /position:\s*absolute/)
  assert.match(base, /overflow:\s*hidden/)
  assert.match(block('\\.inspector-body'), /overflow-y:\s*auto/)
})

test('mobile inspector is an absolute overlay and the grid stays three-column even when open', () => {
  const mobileStart = css.indexOf('@media (max-width: 900px)')
  assert.ok(mobileStart > 0)
  const mobile = css.slice(mobileStart, css.indexOf('@media (max-width: 600px)'))
  assert.match(mobile, /\.r9-shell\.inspector-open,\s*\.r9-shell\.sidebar-collapsed\.inspector-open/)
  assert.match(mobile, /grid-template-columns:\s*0 minmax\(0,\s*1fr\) 40px/)
  const inspectorRule = /\.inspector\s*\{([^}]*)\}/m.exec(mobile)
  assert.ok(inspectorRule, 'mobile inspector override must exist')
  assert.match(inspectorRule[1], /position:\s*absolute/)
  assert.match(inspectorRule[1], /right:\s*46px/)
  assert.match(inspectorRule[1], /width:\s*min\(336px,\s*calc\(100vw - 75px\)\)/)
  assert.match(inspectorRule[1], /grid-column:\s*auto/)
  assert.match(inspectorRule[1], /margin:\s*0/)
})
