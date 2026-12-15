#!/bin/sh
# Всегда loopback внутри контейнера; доступ снаружи — только через явно
# разрешённую сеть контейнера (см. docs/R8A_CONTAINERS.md), не 0.0.0.0.
set -eu
exec /usr/local/bin/harnessportd \
  --bind "${HARNESSPORT_BIND:-127.0.0.1:41801}" \
  --state "${HARNESSPORT_STATE:-/var/lib/harnessport}" \
  "$@"
