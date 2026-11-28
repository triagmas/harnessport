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
# Собираем локальные OID, кроме удалений (нулевой sha): коммит из detached
# HEAD, который пушат в новую ветку, может быть недостижим из refs.
pushes=()
while read -r local_ref local_sha remote_ref remote_sha; do
  [ -z "${local_sha:-}" ] && continue
  case "$local_sha" in 0000000000000000000000000000000000000000) continue ;; esac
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
