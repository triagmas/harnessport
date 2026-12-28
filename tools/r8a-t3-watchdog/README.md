# F:-only external watchdog for R8a T3

`f_only_watchdog.py` is a preparation tool for the next approved T3 run. It is
external to the bounded command and does not call WSL, Docker, Podman, registry,
or any C: path. It only persists and monitors paths that resolve under `--f-root`
(default `/mnt/f`).

## What it enforces

- **Cadence:** `--interval-ms 1..1000` (default 500; T3 plan uses 250). Every
  sample start-to-start interval above 1000 ms or above `--max-sample-gap-ms`
  fails closed as a monitoring failure.
- **Host free space:** `--host-free-hard-floor-bytes` (default 4 GiB) and
  `--host-free-reserve-bytes` (default 512 MiB). Abort fires below
  `hard_floor + reserve`, before the hard floor itself; below hard floor is a
  hard breach.
- **Artifact budget:** `--artifact` roots (repeatable, required) with baseline
  taken at preflight; `--artifact-hard-max-bytes` (default 4 GiB) and
  `--artifact-reserve-bytes` (default 256 MiB). Abort fires above
  `hard_max - reserve` on total or growth bytes; hard max is also a breach.
  Tracked paths must stay under `--f-root` at every sample.
- **VHDX sizes/growth:** `--vhdx` files (repeatable, required; T3 uses
  `/mnt/f/WSL/r8a-runtime/ext4.vhdx`) with baseline sizes; growth abort above
  `--vhdx-growth-hard-max-bytes - --vhdx-reserve-bytes` (defaults 512 MiB and
  64 MiB); optional `--vhdx-absolute-hard-max-bytes` with the same reserve.
  Missing/unreadable/non-regular/symlink VHDX is a monitoring failure.
- **Monitoring loss:** any sample exception (statvfs, VHDX, artifact walk,
  evidence write) or monitor-thread stall beyond `--max-sample-gap-ms` aborts
  fail-closed with exit code 11.
- **Actual process stop:** the bounded command runs in its own session/process
  group. On abort/failure the watchdog terminates the child tree (SIGTERM, grace
  `--child-grace-ms`, SIGKILL; tracks descendants by PID + `/proc` starttime,
  including descendants that call `setsid`). Then it runs the JSON-argv
  `--stop-command-json` hook, which is mandatory for T3 and must stop
  test-owned processes outside the host child tree (inside `r8a-runtime`).
- **Rollback evidence:** `--rollback-command-json` runs after stop on every
  abort/failure; stdout/stderr, exit code, timeout, hashes and timestamps are
  written to `rollback.json` and `rollback-command.stdout|stderr`. Use
  `--require-hooks` for T3 so missing hooks are a config error.
- **Evidence:** `timeseries.jsonl` (each sample flushed+fsynced),
  `events.jsonl`, atomically updated `last-state.json`, `summary.json`,
  `stop.json`, `rollback.json`, `exit-code.txt`, child stdout/stderr and hook
  stdout/stderr all live under the new F: `--log-dir`.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | bounded command finished 0, monitoring healthy, no breaches; hooks not invoked |
| 2 | configuration/path/argument error, or fatal watchdog error before run |
| 10 | resource threshold/reserve breach (host free, artifact, VHDX growth/size) |
| 11 | monitoring failure/loss/stale/interval violation |
| 12 | cancelled (SIGINT/SIGTERM or `--cancel-file` appeared) |
| 13 | bounded command failed nonzero or could not start |
| 14 | child tree or stop hook failed/timed out; child survivors remain |
| 15 | rollback hook nonzero/timed out/failed |

`summary.json` preserves both `primary_exit_code` (0/10/11/12/13) and
`final_exit_code` (14/15 override if cleanup failed), plus peaks, breaches,
monitor error, child/stop/rollback evidence.

## T3 invocation template (future separate approval only)

Do not run this in T3a. Future approved T3 supplies the runner/stop/rollback
argv; the exact hook bodies are defined in the revised T3 plan. Example shape:

```text
python3 "/mnt/f/_Project/DSH WSL/tools/r8a-t3-watchdog/f_only_watchdog.py" \
  --f-root /mnt/f \
  --log-dir LOG_DIR/watchdog \
  --state-file LOG_DIR/watchdog/last-state.json \
  --interval-ms 250 --max-sample-gap-ms 1500 \
  --vhdx /mnt/f/WSL/r8a-runtime/ext4.vhdx \
  --artifact LOG_DIR \
  --artifact RUN_OWNED_F_TEMP_DIR \
  --host-free-hard-floor-bytes 4294967296 --host-free-reserve-bytes 536870912 \
  --artifact-hard-max-bytes 4294967296 --artifact-reserve-bytes 268435456 \
  --vhdx-growth-hard-max-bytes 536870912 --vhdx-reserve-bytes 67108864 \
  --command-json '["...", "bounded-runner", "..."]' \
  --stop-command-json '["...", "stop-test-owned-processes", "..."]' \
  --rollback-command-json '["...", "ordered-rollback", "..."]' \
  --require-hooks
```

`LOG_DIR` must not exist before start. Point `--artifact` only at run-owned
output/temp roots (not large pre-existing trees); large pre-existing trees are
covered by the host free floor/VHDX growth and are verified by SHA-256, not
walked every sample. If an artifact walk would push a sample interval over
1000 ms, the watchdog fails closed (exit 11) rather than continuing blind.

## Limitations

- A SIGKILL/power loss of the watchdog itself cannot execute hooks; an outer
  approved runner must supervise it and preserve the last-state/timeseries.
- Sampling is bounded, not a kernel cgroup quota; the emergency reserve is the
  headroom for stop/rollback between sample and hard limit.
- Hooks are JSON argv arrays (no shell). Hook scripts must themselves be
  bounded, isolated to test-owned resources, and must never kill baseline
  containerd or unrelated processes.
- No WSL/Docker/Podman was started while implementing or testing this tool;
  synthetic tests use only F:-local Python helpers and mock stop/rollback hooks.

## Synthetic test evidence

`test_f_only_watchdog.py` (8 tests, all PASS, run 2026-12-28):
`docs/reviews/2026-12-28-r8a-t3a-watchdog-tests.txt`. Latest retained run
directories under `/mnt/f/_tmp/r8a-t3a-watchdog-tests/` include measured peaks
and exit codes (artifact reserve 351,000 < 400,000 hard; VHDX growth 270,000 <
300,000 hard; max observed sample interval ~40.1 ms; cancellation 12; monitoring
loss 11; rollback failure 15; success 0 with no abort hooks).
