#!/usr/bin/env bash
# Готовит синтетический токен для ручных проверок запуска.
# Настоящий токен web-профиля (~/.dsh/*/web-token) копировать нельзя:
# в Windows-каталогах DrvFs игнорирует chmod, и файл получает 0777.
# Использование: bash tools/synthetic-token.sh <каталог>
set -euo pipefail
DIR="${1:-$(mktemp -d /tmp/harnessport-check-XXXXXX)}"
mkdir -p "$DIR"
chmod 700 "$DIR"
# Токен-заглушка: 64 hex-символа, как настоящий, но ни к чему не привязан.
head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n' > "$DIR/web-token"
chmod 600 "$DIR/web-token"
printf '%s\n' "$DIR"
