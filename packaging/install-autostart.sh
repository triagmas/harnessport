#!/usr/bin/env bash
# Автозапуск dsh-wsl: юнит собирается из абсолютного пути репозитория.
# --dry-run [файл] — только сгенерировать и проверить юнит, без systemctl.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TEMPLATE="$(dirname "$0")/dsh-wsl.service.in"

if [ "${1:-}" = "--dry-run" ]; then
  OUT="${2:-$PWD/dsh-wsl.service}"
  sed "s|@ROOT@|$ROOT|g" "$TEMPLATE" > "$OUT"
  chmod 644 "$OUT"
  systemd-analyze verify "$OUT"
  echo "юнит проверен: $OUT (root=$ROOT)"
  exit 0
fi

UNIT_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
mkdir -p "$UNIT_DIR"
sed "s|@ROOT@|$ROOT|g" "$TEMPLATE" > "$UNIT_DIR/dsh-wsl.service"
chmod 644 "$UNIT_DIR/dsh-wsl.service"
systemctl --user daemon-reload
systemctl --user enable --now dsh-wsl.service
systemctl --user --no-pager status dsh-wsl.service | head -5
