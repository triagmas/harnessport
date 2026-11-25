// Проверка генератора backend-индекса: фильтр dsh.client, metadata, реальная установка.
import { mkdirSync, writeFileSync, mkdtempSync, rmSync } from 'node:fs'
import { join } from 'node:path'
import { tmpdir, homedir } from 'node:os'
import { buildIndex, scanPackages, readPackage, isBackendPlugin } from '../../tools/catalog.mjs'

const ROOT = mkdtempSync(join(tmpdir(), 'dsh-wsl-catalog-'))
const REAL_ROOT = process.env.DSH_SDK_ROOT
  ?? join(homedir(), '.local/lib/node_modules/@deepseek-ai/dsh/node_modules/@deepseek-ai')
const results = []
const check = (name, ok, detail = '') => {
  results.push(ok)
  console.log(`${ok ? 'PASS' : 'FAIL'} ${name}${detail ? ' — ' + detail : ''}`)
}
process.on('exit', () => { try { rmSync(ROOT, { recursive: true, force: true }) } catch {} })

function pkg(dir, json) {
  const full = join(ROOT, dir)
  mkdirSync(full, { recursive: true })
  writeFileSync(join(full, 'package.json'), JSON.stringify(json, null, 2))
}

pkg('pkg-host', {
  name: 'pkg-host', version: '1.0.0',
  dsh: { bundle: { patch: './cordis.patch.yml' }, engines: { dsh: '>=0.2.0' } },
  engines: { node: '>=20' },
})
pkg('pkg-client', {
  name: 'pkg-client', version: '2.0.0',
  dsh: { bundle: { patch: './cordis.patch.yml' }, client: { entry: './client.js' } },
})
pkg('pkg-plain', { name: 'pkg-plain', version: '3.0.0' })
pkg('@scope/plugin-host', {
  name: '@scope/plugin-host', version: '0.5.0',
  dsh: { bundle: { patch: './cordis.patch.yml' } },
})

const fixtureIndex = buildIndex({ dirs: scanPackages(ROOT) })
const names = fixtureIndex.plugins.map(plugin => plugin.name)
check('индекс format 1', fixtureIndex.format === 1)
check('host-пакеты включены', names.includes('pkg-host') && names.includes('@scope/plugin-host'), names.join(', '))
check('пакет с dsh.client исключён', !names.includes('pkg-client'))
check('пакет без bundle исключён', !names.includes('pkg-plain'))
const host = fixtureIndex.plugins.find(plugin => plugin.name === 'pkg-host')
check('metadata category/labels', host?.metadata?.category === 'backend' && host?.metadata?.labels?.includes('no-ui'))
check('engines перенесены', host?.engines?.dsh === '>=0.2.0' && host?.engines?.node === '>=20', JSON.stringify(host?.engines))

if (process.env.CATALOG_REAL === '0') {
  check('реальная установка пропущена', true)
} else {
  const dirs = scanPackages(REAL_ROOT)
  const realIndex = buildIndex({ dirs })
  const all = dirs.map(dir => readPackage(dir)).filter(Boolean)
  const clients = all.filter(pkg => pkg.dsh?.client !== undefined).length
  const backend = all.filter(isBackendPlugin).length
  check('на реальной установке есть и клиентские, и backend', clients > 0 && backend > 0, `client=${clients} backend=${backend}`)
  check('клиентские не попали в индекс', realIndex.plugins.length === backend, `index=${realIndex.plugins.length} backend=${backend}`)
}

const passed = results.every(Boolean)
console.log(`\n${passed ? 'CATALOG OK' : 'CATALOG FAILED'} (${results.filter(Boolean).length}/${results.length})`)
process.exit(passed ? 0 : 1)
