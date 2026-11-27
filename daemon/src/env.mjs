// Переменные окружения HarnessPort.
// Новые имена — HARNESSPORT_*, старые DSH_WSL_* принимаются как алиасы,
// чтобы существующие установки и скрипты продолжали работать.
import { existsSync } from 'node:fs'
import { join } from 'node:path'

export function env(name, fallback) {
  const fresh = process.env[`HARNESSPORT_${name}`]
  const legacy = process.env[`DSH_WSL_${name}`]
  // Пустое значение считается незаданным и не перебивает алиас.
  const value = fresh !== undefined && fresh !== '' ? fresh : legacy
  return value === undefined || value === '' ? fallback : value
}

export const LEGACY_PROFILE = 'dsh-wsl'
export const NEW_PROFILE = 'harnessport'

// Имя профиля DSH: новое harnessport, но если такого профиля нет,
// а старый dsh-wsl установлен — работаем со старым.
export function resolveProfile(dshHome) {
  const explicit = env('PROFILE', null)
  if (explicit) return explicit
  const profiles = join(dshHome, 'profiles')
  if (existsSync(join(profiles, NEW_PROFILE))) return NEW_PROFILE
  if (existsSync(join(profiles, LEGACY_PROFILE))) return LEGACY_PROFILE
  return NEW_PROFILE
}

export const PROFILE = resolveProfile(process.env.DSH_HOME ?? join(process.env.HOME ?? '', '.dsh'))

// Каталог состояния: ~/.dsh/harnessport. Если нового каталога ещё нет,
// а старый ~/.dsh/dsh-wsl существует — берём старый, чтобы не потерять
// токен и настройки после переименования.
export function stateDir(home) {
  const explicit = env('HOME', null)
  if (explicit) return explicit
  const fresh = join(home, '.dsh', 'harnessport')
  const legacy = join(home, '.dsh', 'dsh-wsl')
  if (!existsSync(fresh) && existsSync(legacy)) return legacy
  return fresh
}
