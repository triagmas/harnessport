#!/usr/bin/env bash
# Запуск HarnessPort одной командой: демон + UI, подключение к WSL web-профилю.
# Только локально; внешние адреса не используются.
set -euo pipefail
cd "$(dirname "$0")"
VERSION="$(cat VERSION 2>/dev/null || echo unknown)"
if [ "${1:-}" = "--version" ]; then
  echo "harnessport $VERSION"
  exit 0
fi

# Новые имена HARNESSPORT_*, старые DSH_WSL_* принимаются как алиасы.
alias_env() {
  local name="$1" fallback="${2:-}"
  local value
  value="$(eval "printf '%s' \"\${HARNESSPORT_$name:-\${DSH_WSL_$name:-}}\"")"
  printf '%s' "${value:-$fallback}"
}
PORT="$(alias_env PORT 41800)"
STATE="$(alias_env HOME "$HOME/.dsh/harnessport")"
TOKEN_FILE="${DSH_WEB_TOKEN_FILE:-$STATE/web-token}"
WEB_BASE="${DSH_WEB_BASE:-http://127.0.0.1:3080}"

if [ ! -f "$TOKEN_FILE" ]; then
  echo "Нет токена web-профиля: $TOKEN_FILE" >&2
  echo "Положи токен в файл с правами 0600 или задай DSH_WEB_TOKEN_FILE." >&2
  exit 1
fi
MODE="$(stat -c '%a' "$TOKEN_FILE")"
if [ "${MODE: -2}" != "00" ]; then
  echo "Файл токена $TOKEN_FILE имеет права $MODE, нужен 0600." >&2
  exit 1
fi

if command -v ss >/dev/null 2>&1 && ss -ltn 2>/dev/null | grep -q ":$PORT "; then
  echo "Порт $PORT уже занят — останови прошлый запуск." >&2
  exit 1
fi

mkdir -p "$STATE"
LOG="$STATE/daemon.log"
: > "$LOG"

HARNESSPORT_PORT="$PORT" HARNESSPORT_HOME="$STATE" DSH_WEB_BASE="$WEB_BASE" DSH_WEB_TOKEN_FILE="$TOKEN_FILE" \
  node daemon/src/server.mjs >> "$LOG" 2>&1 &
PID=$!
[ -n "${HARNESSPORT_PID_FILE:-${DSH_WSL_PID_FILE:-}}" ] && printf '%s' "$PID" > "${HARNESSPORT_PID_FILE:-$DSH_WSL_PID_FILE}"
TAIL_PID=''
OPENED_PID=''
cleanup() {
  [ -n "$TAIL_PID" ] && kill "$TAIL_PID" 2>/dev/null || true
  [ -n "$OPENED_PID" ] && kill "$OPENED_PID" 2>/dev/null || true
  kill "$PID" 2>/dev/null || true
}
trap cleanup INT TERM EXIT

# Адрес собираем из порта в логе и токена из файла: сам токен в лог не пишется.
URL=''
for _ in $(seq 1 100); do
  PORT_IN_LOG="$(grep -o 'listening http://127\.0\.0\.1:[0-9]*/' "$LOG" | tail -1 | grep -o '[0-9]*' | tail -1 || true)"
  if [ -n "$PORT_IN_LOG" ] && [ -f "$STATE/token" ]; then
    URL="http://127.0.0.1:$PORT_IN_LOG/?token=$(cat "$STATE/token")"
    break
  fi
  if ! kill -0 "$PID" 2>/dev/null; then
    echo "Демон не запустился:" >&2
    cat "$LOG" >&2
    exit 1
  fi
  sleep 0.1
done
if [ -z "$URL" ]; then
  echo "Демон не выдал URL за 10 секунд, смотри $LOG" >&2
  exit 1
fi

if ! curl -s -o /dev/null --max-time 2 "$WEB_BASE/"; then
  echo "Внимание: web-профиль недоступен по $WEB_BASE — запусти dsh web." >&2
fi

OPEN_URL="$URL&auto=1"
# Токен не печатаем и не передаём в argv: адрес кладём в файл 0600,
# опенерам отдаём путь к файлу или ярлык .url, а не сам адрес.
URL_FILE="$STATE/ui-url"
SHORTCUT="$STATE/ui.url"
mkdir -p "$STATE"
( umask 077; printf '%s\n' "$OPEN_URL" > "$URL_FILE" )
( umask 077; printf '[InternetShortcut]\nURL=%s\n' "$OPEN_URL" > "$SHORTCUT" )
echo "UI: адрес с токеном в $URL_FILE (в консоль не печатается)"
echo "Логи: $LOG"
echo "Подключение: web-профиль $WEB_BASE"
echo "Режим: локальный, внешние адреса не используются."
echo "Версия: $VERSION"

OPENED=''
if [ -n "${HARNESSPORT_OPENER:-${HARNESSPORT_OPENER:-}}" ]; then
  OPENER="${HARNESSPORT_OPENER:-$HARNESSPORT_OPENER}"
  # Опенер получает путь к файлу с адресом, а не адрес: токен не попадает в argv.
  "$OPENER" "$URL_FILE" >/dev/null 2>&1 &
  OPENED_PID=$!
  PID_FILE="${HARNESSPORT_OPENER_PID_FILE:-${HARNESSPORT_OPENER_PID_FILE:-}}"
  [ -n "$PID_FILE" ] && printf '%s' "$OPENED_PID" > "$PID_FILE"
  OPENED="$OPENER"
elif [ "${HARNESSPORT_NO_OPEN:-${HARNESSPORT_NO_OPEN:-0}}" != "1" ]; then
  for opener in wslview xdg-open explorer.exe /mnt/c/Windows/explorer.exe; do
    if command -v "$opener" >/dev/null 2>&1; then
      # Ярлык .url тоже не содержит токена в argv.
      "$opener" "$SHORTCUT" >/dev/null 2>&1 &
      OPENED_PID=$!
      OPENED="$opener"
      break
    fi
  done
fi
if [ -n "$OPENED" ]; then
  echo "Опенер: $OPENED"
else
  echo "Опенер не найден — открой URL вручную."
fi

tail -f "$LOG" &
TAIL_PID=$!
wait "$PID"
