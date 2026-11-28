#!/usr/bin/env bash
# Сборка артефакта: dist/dsh-wsl-<версия>.tar.gz с VERSION внутри.
# В поставку идут только мок-скриншоты из allowlist: живые снимки содержат
# реальные id сессий, пути и тексты, поэтому любые другие PNG отбрасываются,
# а инвентарь архива сверяется с allowlist.
#
# Архив собирается и проверяется во временном каталоге внутри dist и только
# после успешной проверки (allowlist + скан секретов с OCR) публикуется под
# релизным именем. Так релизного файла не существует, пока он не проверен,
# и параллельный процесс не заберёт недоделанный архив. Любой отказ проверки
# (коды 1 и 2, сбой распаковки) убирает и прошлые опубликованные файлы:
# в dist не должно остаться ни архива, ни контрольной суммы.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="$(cat "$ROOT/VERSION")"
DIST="$ROOT/dist"
NAME="dsh-wsl-$VERSION"
SHOT_ALLOWLIST=(docs/stage4-ui.png docs/stage5-store.png docs/ui-polish.png)
ITEMS=(VERSION run.sh daemon frontend docs packaging profiles tools SPEC.md ROADMAP.md)

mkdir -p "$DIST"
STAGE="$(mktemp -d)"
# Рабочий каталог рядом с dist: mv в пределах одной ФС — атомарная публикация.
BUILD_DIR="$(mktemp -d "$DIST/.build-$NAME-XXXXXX")"
cleanup() { rm -rf "$STAGE" "$BUILD_DIR"; }
trap cleanup EXIT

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

# 1. Архив во временном каталоге, под релизным именем он ещё не существует.
CANDIDATE="$BUILD_DIR/$NAME.tar.gz"
tar -czf "$CANDIDATE" -C "$STAGE" .

# 2. Сверка allowlist по содержимому кандидата.
ACTUAL="$(tar -tzf "$CANDIDATE" | grep -E '\.png$' | sed 's|^\./||' | sort || true)"
EXPECTED="$(printf '%s\n' "${SHOT_ALLOWLIST[@]}" | sort)"
if [ "$ACTUAL" != "$EXPECTED" ]; then
  echo "ОШИБКА: PNG в архиве не совпадают с allowlist" >&2
  diff <(printf '%s\n' "$EXPECTED") <(printf '%s\n' "$ACTUAL") >&2 || true
  rm -rf "$BUILD_DIR"
  rm -f "$DIST/$NAME.tar.gz" "$DIST/$NAME.sha256"
  exit 1
fi
echo "PNG в архиве: $(printf '%s\n' "$ACTUAL" | grep -c .) (allowlist)"

# 3. Скан секретов по распакованному кандидату. Код снимаем напрямую,
# без пайпа: 0 — чисто, 1 — утечка, 2 — проверено не всё.
SCAN_LOG="$BUILD_DIR/scan.log"
VERIFY="$BUILD_DIR/unpacked"
mkdir -p "$VERIFY"
if ! tar -xzf "$CANDIDATE" -C "$VERIFY"; then
  echo "ОШИБКА: не удалось распаковать кандидата для проверки" >&2
  rm -rf "$BUILD_DIR"
  rm -f "$DIST/$NAME.tar.gz" "$DIST/$NAME.sha256"
  exit 1
fi
set +e
node "$ROOT/tools/scan-secrets.mjs" --ocr "$VERIFY" > "$SCAN_LOG" 2>&1
SCAN_CODE=$?
set -e
cat "$SCAN_LOG"
rm -rf "$VERIFY"
if [ "$SCAN_CODE" -ne 0 ]; then
  echo "ОШИБКА: скан секретов вернул $SCAN_CODE (0 — чисто, 1 — утечка, 2 — проверено не всё)" >&2
  rm -rf "$BUILD_DIR"
  # Отказ означает, что в dist не должно остаться ни архива, ни суммы —
  # в том числе от прошлой удачной сборки, иначе рядом лежит непроверенное.
  rm -f "$DIST/$NAME.tar.gz" "$DIST/$NAME.sha256"
  exit 1
fi
echo "скан секретов: код 0 (текст + OCR)"

# 4. Публикация с откатом. Сумма считается от кандидата до публикации,
# поэтому сбой sha256sum не оставляет архив без контрольной суммы; если не
# удался любой шаг, из dist убирается текущая версия целиком.
# Статус sha256sum проверяем явно: `|| true` маскировал бы ненулевой код,
# если утилита успела что-то напечатать, и публикация прошла бы с мусором.
SUM_FILE="$BUILD_DIR/sum.txt"
set +e
sha256sum "$CANDIDATE" > "$SUM_FILE" 2>/dev/null
SUM_CODE=$?
set -e
SUM_HEX="$(cut -d' ' -f1 "$SUM_FILE" 2>/dev/null)"
if [ "$SUM_CODE" -ne 0 ] || [ -z "$SUM_HEX" ]; then
  echo "ОШИБКА: не удалось посчитать контрольную сумму (sha256sum код $SUM_CODE)" >&2
  rm -rf "$BUILD_DIR"
  rm -f "$DIST/$NAME.tar.gz" "$DIST/$NAME.sha256"
  exit 1
fi
printf '%s  %s\n' "$SUM_HEX" "$NAME.tar.gz" > "$BUILD_DIR/$NAME.sha256"
rollback() {
  echo "ОШИБКА: не удалось опубликовать $NAME ($1)" >&2
  rm -f "$DIST/$NAME.tar.gz" "$DIST/$NAME.sha256"
  exit 1
}
mv -f "$CANDIDATE" "$DIST/$NAME.tar.gz" || rollback "mv архива"
mv -f "$BUILD_DIR/$NAME.sha256" "$DIST/$NAME.sha256" || rollback "mv контрольной суммы"
cat "$DIST/$NAME.sha256"
echo "артефакт: $DIST/$NAME.tar.gz"
