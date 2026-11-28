#!/usr/bin/env bash
# Устанавливает локальный pre-push хук, который прогоняет tools/ci.sh.
# Нужно потому, что GitHub Actions на этом аккаунте не запускаются
# (billing), а гейт сборки должен проверяться до пуша.
set -euo pipefail
cd "$(dirname "$0")/.."
HOOK=".git/hooks/pre-push"

if [ ! -d .git ]; then
  echo "нет .git — установка хука не требуется" >&2
  exit 1
fi

cat > "$HOOK" <<'HOOK_BODY'
#!/usr/bin/env bash
# Прогон CI-набора перед пушем. Коды выхода не маскируются.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
bash tools/ci.sh
HOOK_BODY
chmod +x "$HOOK"
echo "pre-push установлен: $HOOK"
