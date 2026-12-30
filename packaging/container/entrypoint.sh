#!/bin/sh
# Always loopback inside the container; host access requires an explicitly
# approved network namespace sharing override or a separate trusted connector.
# The daemon refuses any non-loopback --bind (ensure_loopback).
set -eu
exec /usr/local/bin/harnessportd \
  --bind "${HARNESSPORT_BIND:-127.0.0.1:41801}" \
  --state "${HARNESSPORT_STATE:-/var/lib/harnessport}" \
  "$@"
