// Генератор индекса backend-плагинов DSH (format 1).
// Правило фильтра: в индекс попадает только пакет с dsh.bundle.patch и без
// dsh.client. Пакеты с dsh.client — UI-половины, их отдаёт отдельный фронтенд-каталог.
import { readFileSync, readdirSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'

/** Каталоги пакетов: плоские плюс один уровень scoped-каталогов (@scope/*). */
export function scanPackages(root) {
  const dirs = []
  for (const entry of readdirSync(root, { withFileTypes: true })) {
    if (!entry.isDirectory()) continue
    const dir = join(root, entry.name)
    if (entry.name.startsWith('@')) {
      for (const child of readdirSync(dir, { withFileTypes: true })) {
        if (child.isDirectory()) dirs.push(join(dir, child.name))
      }
      continue
    }
    dirs.push(dir)
  }
  return dirs
}

export function readPackage(dir) {
  try { return JSON.parse(readFileSync(join(dir, 'package.json'), 'utf8')) } catch { return undefined }
}

/** Критерий backend-выборки: host-вставка есть, client-половины нет. */
export function isBackendPlugin(pkg) {
  return Boolean(pkg?.dsh?.bundle?.patch) && pkg?.dsh?.client === undefined
}

export function buildIndex({ dirs, source = 'local' }) {
  const plugins = []
  for (const dir of dirs) {
    const pkg = readPackage(dir)
    if (!isBackendPlugin(pkg)) continue
    const engines = {}
    const dshEngine = pkg.dsh?.engines?.dsh ?? pkg.engines?.dsh
    if (dshEngine) engines.dsh = dshEngine
    if (pkg.engines?.node) engines.node = pkg.engines.node
    plugins.push({
      name: pkg.name,
      title: pkg.dsh?.title ?? pkg.name,
      versions: [{ version: pkg.version ?? '0.0.0', source }],
      metadata: { category: 'backend', labels: ['no-ui'] },
      ...(Object.keys(engines).length ? { engines } : {}),
    })
  }
  return {
    format: 1,
    generatedAt: new Date().toISOString(),
    plugins: plugins.sort((a, b) => a.name.localeCompare(b.name)),
  }
}

if (import.meta.main) {
  const [root, out] = process.argv.slice(2)
  if (!root || !out) {
    console.error('usage: node tools/catalog.mjs <node_modules-root> <index.json>')
    process.exit(2)
  }
  const index = buildIndex({ dirs: scanPackages(root) })
  writeFileSync(out, JSON.stringify(index, null, 2) + '\n')
  console.log(`plugins: ${index.plugins.length} -> ${out}`)
}
