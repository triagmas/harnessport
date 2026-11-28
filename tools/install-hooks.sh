#!/usr/bin/env bash
# Ставит pre-push, который блокирует пуш при утечке секретов или неполной
# проверке. Проверки: рабочее дерево (с OCR скриншотов) и вся история
# (включая удалённые PNG через OCR). Код 1 и код 2 останавливают пуш.
set -euo pipefail
cd "$(dirname "$0")/.."
HOOK=".git/hooks/pre-push"

if [ ! -d .git ]; then
  echo "нет .git — установка хука не требуется" >&2
  exit 1
fi

cat > "$HOOK" <<'HOOK_BODY'
#!/usr/bin/env bash
# Прогон проверок перед пушем. Коды сканеров не маскируются: 1 (утечка) и
# 2 (проверено не всё) останавливают пуш.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

# stdin хука: <local ref> <local sha> <remote ref> <remote sha>.
# Собираем локальные OID, кроме удалений (нулевой sha нужной длины): коммит из
# detached HEAD, который пушат в новую ветку, может быть недостижим из refs.
# Длина OID зависит от формата объектов репозитория (sha1/sha256).
object_format="$(git rev-parse --show-object-format 2>/dev/null || echo sha1)"
case "$object_format" in
  sha1) oid_len=40 ;;
  sha256) oid_len=64 ;;
  *)
    echo "pre-push: неизвестный формат объектов '$object_format' — проверка остановлена" >&2
    exit 1
    ;;
esac
zero_oid="$(printf '%*s' "$oid_len" '' | tr ' ' '0')"
pushes=()
while read -r local_ref local_sha remote_ref remote_sha; do
  # Пустая строка — конец ввода, это нормально.
  [ -z "${local_sha:-}" ] && continue
  if [ "$local_sha" = "$zero_oid" ]; then
    continue
  fi
  # Всё, что не полный OID текущего формата, — неожиданный ввод: лучше
  # остановить пуш, чем молча пропустить коммит без проверки.
  if ! printf '%s' "$local_sha" | grep -qE "^[0-9a-f]{$oid_len}$"; then
    echo "pre-push: неожиданный OID '$local_sha' (формат $object_format) — проверка остановлена" >&2
    exit 1
  fi
  pushes+=("$local_sha")
done

echo "pre-push: скан рабочего дерева"
node tools/scan-secrets.mjs --ocr
echo "pre-push: скан истории (с OCR)"
node tools/scan-history.mjs --ocr ${pushes[@]+"${pushes[@]}"}
echo "pre-push: утечек нет"
HOOK_BODY
chmod +x "$HOOK"
echo "pre-push установлен: $HOOK"
