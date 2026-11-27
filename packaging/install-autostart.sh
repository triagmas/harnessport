#!/usr/bin/env bash
# Автозапуск HarnessPort: юнит собирается из абсолютного пути репозитория.
# --dry-run [файл] — только сгенерировать и проверить юнит, без systemctl.
# Прежнее имя юнита dsh-wsl.service поддерживается: если он включён,
# скрипт его выключает и ставит harnessport.service.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
TEMPLATE="$(dirname "$0")/harnessport.service.in"

if [ "${1:-}" = "--dry-run" ]; then
  OUT="${2:-$PWD/harnessport.service}"
  sed "s|@ROOT@|$ROOT|g" "$TEMPLATE" > "$OUT"
  chmod 644 "$OUT" 2>/dev/null || true
  systemd-analyze verify "$OUT"
  echo "юнит проверен: $OUT (root=$ROOT)"
  exit 0
fi

UNIT_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user"
mkdir -p "$UNIT_DIR"

# Старый юнит мог остаться с прежним именем — гасим его, чтобы не было двух.
if systemctl --user list-unit-files 2>/dev/null | grep -q '^dsh-wsl\.service'; then
  systemctl --user disable --now dsh-wsl.service 2>/dev/null || true
  rm -f "$UNIT_DIR/dsh-wsl.service"
  echo "старый юнит dsh-wsl.service выключен"
fi

sed "s|@ROOT@|$ROOT|g" "$TEMPLATE" > "$UNIT_DIR/harnessport.service"
chmod 644 "$UNIT_DIR/harnessport.service"
systemctl --user daemon-reload
systemctl --user enable --now harnessport.service
systemctl --user --no-pager status harnessport.service | head -5
