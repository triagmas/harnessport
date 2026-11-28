#!/usr/bin/env bash
# Локальный прогон того же набора, что и CI: синтаксис + build-gate + ocr-scan.
# Коды выхода не маскируются: никаких пайпов через tail/grep, падение любого
# шага останавливает прогон (set -euo pipefail).
set -euo pipefail
cd "$(dirname "$0")/.."

step() {
  echo "== $*"
  "$@"
}

echo "== синтаксис"
while IFS= read -r file; do
  case "$file" in
    *.mjs) node --check "$file" ;;
    *.sh) bash -n "$file" ;;
  esac
done < <(git ls-files '*.mjs' '*.sh')

step node daemon/test/build-gate.mjs
step node daemon/test/ocr-scan.mjs

echo "CI-LOCAL OK"
