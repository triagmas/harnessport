#!/usr/bin/env bash
# Сборка артефакта: dist/dsh-wsl-<версия>.tar.gz с VERSION внутри.
# В поставку идут только мок-скриншоты из allowlist: живые снимки содержат
# реальные id сессий, пути и тексты, поэтому любые другие PNG отбрасываются,
# а инвентарь архива сверяется с allowlist.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="$(cat "$ROOT/VERSION")"
DIST="$ROOT/dist"
NAME="dsh-wsl-$VERSION"
SHOT_ALLOWLIST=(docs/stage4-ui.png docs/stage5-store.png docs/ui-polish.png)
ITEMS=(VERSION run.sh daemon frontend docs packaging profiles tools SPEC.md ROADMAP.md)

mkdir -p "$DIST"
STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

for item in "${ITEMS[@]}"; do
  [ -e "$ROOT/$item" ] || { echo "нет $item" >&2; exit 1; }
  cp -a "$ROOT/$item" "$STAGE/"
done

# Выкидываем все PNG и служебные каталоги, затем кладём только allowlist.
find "$STAGE" -name '*.png' -delete
find "$STAGE" -name 'node_modules' -type d -prune -exec rm -rf {} +
find "$STAGE" -name '*.log' -delete
for shot in "${SHOT_ALLOWLIST[@]}"; do
  [ -f "$ROOT/$shot" ] || { echo "нет скриншота $shot" >&2; exit 1; }
  mkdir -p "$STAGE/$(dirname "$shot")"
  cp -a "$ROOT/$shot" "$STAGE/$shot"
done

tar -czf "$DIST/$NAME.tar.gz" -C "$STAGE" .

ACTUAL="$(tar -tzf "$DIST/$NAME.tar.gz" | grep -E '\.png$' | sed 's|^\./||' | sort || true)"
EXPECTED="$(printf '%s\n' "${SHOT_ALLOWLIST[@]}" | sort)"
if [ "$ACTUAL" != "$EXPECTED" ]; then
  echo "ОШИБКА: PNG в архиве не совпадают с allowlist" >&2
  diff <(printf '%s\n' "$EXPECTED") <(printf '%s\n' "$ACTUAL") >&2 || true
  rm -f "$DIST/$NAME.tar.gz"
  exit 1
fi
echo "PNG в архиве: $(printf '%s\n' "$ACTUAL" | grep -c .) (allowlist)"

# Проверка на утечки прямо по собранному архиву: распаковываем и сканируем
# с OCR. Код сканера не пропускаем через пайп (там был бы статус tail):
# 0 — чисто, 1 — утечка, 2 — проверка неполная; 1 и 2 прерывают сборку.
SCAN_LOG="$STAGE/scan.log"
VERIFY="$(mktemp -d)"
trap 'rm -rf "$STAGE" "$VERIFY"' EXIT
tar -xzf "$DIST/$NAME.tar.gz" -C "$VERIFY"
set +e
node "$ROOT/tools/scan-secrets.mjs" --ocr "$VERIFY" > "$SCAN_LOG" 2>&1
SCAN_CODE=$?
set -e
cat "$SCAN_LOG"
if [ "$SCAN_CODE" -ne 0 ]; then
  rm -f "$DIST/$NAME.tar.gz" "$DIST/$NAME.sha256"
  echo "ОШИБКА: скан секретов вернул $SCAN_CODE (0 — чисто, 1 — утечка, 2 — проверено не всё)" >&2
  exit 1
fi
echo "скан секретов: код 0 (текст + OCR)"

sha256sum "$DIST/$NAME.tar.gz" > "$DIST/$NAME.sha256"
cat "$DIST/$NAME.sha256"
echo "артефакт: $DIST/$NAME.tar.gz"
