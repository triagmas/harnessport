# F:-only watchdog, supervisor and hooks for R8a T3 (Closures #1–#2)

These are preparation tools for the next separately approved T3 run. They do not
call WSL, Docker, Podman, registry or C:; every persisted/monitored path is
resolved under `--f-root` (default `/mnt/f`). Synthetic tests use only F:-local
mock helpers and processes.

| File | Role |
|---|---|
| `f_only_watchdog.py` | Low-level guard: bounded async evidence, heartbeat, child stop, stop/rollback hooks, F: budgets, guest metrics |
| `t3_supervisor.py` | Outer runner: new RUN_DIR, single end-to-end guard, independent heartbeat monitor, guest probe loop, emergency fallback |
| `t3_stage_runner.py` | Guarded child: ordered bounded stages, no shell, stage timeouts, escaped-process detection |
| `t3_hooks.py` | Concrete `stop`/`rollback` hooks: ownership validation, ordered cleanup, fail-closed residuals |
| `test_f_only_watchdog.py` | Original 8 synthetic tests (retained) |
| `test_r8a_t3_closure1.py` | 61 synthetic regressions: 28 for Closure #1 and 33 for Closure #2 (review 8142232832 + path-cleanup/mount-safety/deletion-gate/preflight corrections) |

## Watchdog behavior (implemented, synthetically tested)

- **Bounded sampling/sink/heartbeat:** samples at `--interval-ms 1..1000`; a
  sample gap above 1000 ms or `--max-sample-gap-ms`, sample exception, or
  evidence sink failure aborts fail-closed. Evidence (`timeseries.jsonl`,
  `events.jsonl`) is written by a bounded daemon writer thread with a finite
  queue; the controller/monitor never hold a shared lock across F: I/O. State
  and summary JSON writes are timeout-bounded best-effort. A separate heartbeat
  thread writes `LOG_DIR/heartbeat.json` for the outer supervisor.
- **Cleanup independent of evidence:** child-tree stop, stop hook and rollback
  hook are guaranteed from normal abort paths and the fatal handler even if an
  event/evidence call or a hook post-Popen step raises. Hook execution is
  bounded, shell-free and kills its own timed-out process group.
- **Pre-Popen cancellation:** SIGINT/SIGTERM, cancel file or an evidence failure
  observed before Popen prevents child spawn (exit 12/11); cleanup hooks still
  run. A tracked synthetic test verifies no child startup marker appears.
- **No false success on escaped work:** the watchdog enables Linux
  `PR_SET_CHILD_SUBREAPER`, tracks stage descendants, and on exit 0 detects
  reparented/escaped work. It stops that work and returns nonzero (13, or 14 if
  not stopped) with hooks instead of reporting success.
- **F: budgets (single immutable baseline):** host free floor+reserve, artifact
  total/new max+reserve, VHDX growth max+reserve, optional VHDX absolute max.
  VHDX **logical size** (`st_size`) and **allocated storage** (`st_blocks*512`)
  are tracked and capped separately. The supervisor starts one guard for the
  whole run; the stage runner executes all stages (including binary copy and
  between-stage work) inside that one guard, with no per-stage baseline reset.
  The guard cleanly targets `GUARD_DIR` under the run root, while run artifacts
  such as the binary copy are inside the monitored artifact root.
- **Monitoring through cleanup (Closure #2):** the monitor thread no longer
  returns on an initial threshold, guest-metric loss, host-channel loss or
  evidence error; it keeps sampling host/VHDX/artifact channels through child
  stop and both hooks. Lost channels are recorded explicitly as
  `degraded_channels` (`state: "unknown"`) with `null` metric fields rather than
  silently ending monitoring; guest loss never disables healthy host sampling.
  Breaches/monitor loss during cleanup are recorded as `cleanup_breaches` /
  `cleanup_monitor_error`, `cleanup_sample_count` counts samples taken during
  cleanup, and the hardest cleanup breach (`cleanup_hardest_breach`, hard over
  reserve) is used for the final reason. A clean final sample cannot hide a
  transient cleanup spike, and no PASS is reported.
- **Guest metrics (in-distro floor/usage):** optional `--guest-metrics-file`
  plus `--require-guest-metrics` (T3 sets both). The supervisor runs the
  approved guest probe argv periodically and writes a fresh atomic JSON
  snapshot (`ready`, optional `distro_state`, `guest_free_bytes`,
  `guest_run_bytes`); missing/stale/malformed metrics or ready loss fail closed
  as monitoring errors (a bounded 3×20 ms retry tolerates transient F:/drvfs
  atomic-replace ENOENT; a truly missing/stale snapshot still fails). The probe
  is configured with `guest_probe.read_only: true` and **must never start/boot a
  stopped distro**; only a successful probe JSON may carry `distro_state` from
  the closed set `running/stopped/starting/unknown`, and only an explicit
  `distro_state: "stopped"` counts as observed stopped (probe timeout, nonzero
  exit, parse/schema error or arbitrary `ready:false` error never reports
  `stopped`). Guest free floor+reserve and guest run-owned growth max+reserve
  are evaluated per sample; baseline is the first ready snapshot and is never
  reset.
- **Bounded guest-restart transition (R2 targeted restart):** the runner may
  declare `guest_restart_marker` on the restart stage; it writes an atomic
  `r8a-t3-guest-restart/v1` marker before the stage can terminate the distro.
  With `--guest-restart-marker`, `--guest-restart-timeout-ms` (default 60 s)
  and `--guest-restart-max-count` (default 1), ready=false is accepted only
  while that bounded transition is in progress, and only if the probe keeps
  writing fresh ready=false snapshots. Host free/artifact/VHDX monitoring stays
  active and the original baseline is not reset; a host breach still aborts 10
  during the stopped interval. The original guest baseline is retained, so
  cumulative guest growth after ready→stopped→ready is measured against the
  first ready snapshot. Ready returning true after an observed stopped sample
  completes the transition **only if the deadline has not passed**; the
  deadline is checked before recovery, so a late ready sample after timeout is
  a fail-closed timeout (not success). Timeout, marker disappearance/mutation,
  invalid marker, excess restart count, stale metrics, or ready=false after
  completion (without a new declared transition) fail closed as monitoring
  errors. After completion the stale marker cannot authorize a later
  unannounced stop.
- **Bounded R5 terminal guest transition (separate from R2, Closure #2):** the
  rollback hook writes the one-shot `--guest-stop-marker` immediately before
  the final terminate step. With `--run-id`, `--guest-stop-marker`, and
  `--guest-stop-timeout-ms` (default 60 s), the marker must be schema
  `r8a-t3-guest-terminal/v1`, run-bound, phase `final_distro_termination`, with
  a request_id; a pre-existing marker is rejected at startup, and early marker
  during an active R2 restart, changed/missing/invalid marker, excess count,
  timeout, lost probe, arbitrary ready=false errors, or ready=true after
  verified stopped all fail closed. Fresh ready=false is accepted only inside
  that bounded transition and only when `distro_state == "stopped"` is
  explicitly observed; this is **not** equivalent to lost-probe/error. After
  normal child exit 0 with the marker present, the watchdog boundedly waits for
  the monitor to verify stopped and refuses success unless the terminal state is
  `verified_stopped` and the final sample is explicitly ready=false/stopped.
  Host monitoring stays active through normal completion, and the R5 hook does
  not authorize any R2 restart.
- **Hooks:** `--stop-command-json` runs before `--rollback-command-json`;
  both are mandatory with `--require-hooks`. Hook stdout/stderr, exit code,
  timeout, hashes and time are recorded; hook failure/timeout forces exit
  14/15 while rollback is still attempted.
- **Evidence:** `timeseries.jsonl`, `events.jsonl`, atomic best-effort
  `last-state.json`, `summary.json`, `stop.json`, `rollback.json`,
  `exit-code.txt`, `heartbeat.json`, child/hook logs under the new guard log
  dir. Cancellation or fatal errors never discard the requirement to record
  cleanup outcome.

### Polling is a backstop, not a hard quota

The watchdog is an F:-only polling/stop guard. Sampling (even at 1 s, and the
T3 250 ms setting) can miss a transient breach between samples, and filesystem
writes can overshoot between observation and SIGKILL. It therefore **does not
prove** that a 4 GiB floor held “throughout” or that peak growth stayed under a
cap. The emergency reserves (free 512 MiB, artifact 256 MiB, VHDX 64 MiB,
guest free 256 MiB / growth 64 MiB) are headroom for bounded stop/rollback,
not a proof of compliance. For any stage with a true hard limit, the approved
run must provide an enforceable quota (where available) or reserved headroom
backed by a known write bound; if that cannot be established, the stage must not
run and the plan marks the limit **NOT ENFORCED / BLOCKED**.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | guarded child completed 0, no escaped work/breach, hooks not invoked |
| 2 | configuration/path/argument error or fatal pre-child error |
| 10 | resource threshold/reserve breach (host, artifact, VHDX logical/allocated, guest) |
| 11 | monitoring failure/loss/stale/interval/evidence/guest metrics |
| 12 | cancelled (SIGINT/SIGTERM or `--cancel-file`) |
| 13 | guarded command failed nonzero, could not start, or escaped stage work |
| 14 | child tree or stop hook failed/timed out; child survivors remain |
| 15 | rollback hook failed/timed out |
| 16 | supervisor intervention (heartbeat loss/hang or watchdog stop/rollback failure); one bounded emergency pass, residual report, no restart |

`summary.json` records both primary and final codes (14/15 override cleanup
failure), peaks, breaches, `cleanup_breaches`/`cleanup_hardest_breach`,
`cleanup_sample_count`, `cleanup_monitor_error`, `cleanup_verified`, child/
stop/rollback evidence, `guest_restart` and `guest_terminal` states,
guest/VHDX logical+allocated metrics, and `schema` = `r8a-t3-watchdog/v2`. A
fatal cleanup exception is never reported as complete: failed stop/rollback
records and `fatal_cleanup_errors` force a nonzero failed-cleanup outcome and
the supervisor intervenes rather than accepting a matching exit=2 summary.

## Supervisor / stage runner / hook contracts

The future T3 config is a run-owned JSON file under F:; no real command is
executed by T3a. Example shapes (mock argv in tests only):

- **Supervisor config** (`schema: r8a-t3-supervisor/v1`): `run_id`, `run_dir`
  (must be new; created by supervisor), `guard_dir` (new strict subdir of run
  dir; guard log dir), `heartbeat_max_age_ms`, `poll_interval_ms`, optional
  `max_run_ms`; `watchdog.argv` + `heartbeat_file` + `summary_file`;
  `guest_probe.argv` + `read_only: true` + `interval_ms` + `timeout_ms` +
  `metrics_file`; `emergency.stop_argv` + `rollback_argv` + timeouts. The
  watchdog argv passes one end-to-end guard around `t3_stage_runner.py` with
  `--artifact RUN_DIR`, run_id, and the guest stop marker. On stale/missing
  heartbeat, hang, or abnormal watchdog exit (14/15, missing/mismatched
  summary, **or any summary where `cleanup_verified` is not true / stop or
  rollback is not verified success, including a matching exit=2 fatal summary
  with unverified stop**), the supervisor kills only the watchdog process group
  and its PID+starttime-validated heartbeat child, then runs one bounded
  emergency stop→rollback pass, reports residuals, and never restarts the
  watchdog.
- **Stage runner config** (`schema: r8a-t3-stages/v1`): `run_id`, `run_dir`,
  ordered `stages` of `{name, argv, timeout_ms}` and optional
  `guest_restart_marker` (new F: path, written atomically before that stage;
  the restart stage must wait for post-restart guest readiness/verification
  before succeeding). It runs without a shell, stops at first timeout/nonzero,
  records `stage-results.json`, and uses a child subreaper to detect/stop
  detached stage descendants; escaped work makes the runner exit nonzero. The
  supervisor/watchdog argv must pass the same `--guest-restart-marker` plus
  bounded timeout/count; dry-run lists declared markers.
- **Hooks config** (`schema: r8a-t3-hooks/v1`): `run_id`, `run_marker`
  (required token in every owned process cmdline), `run_dir`, ownership
  manifest `schema: r8a-t3-ownership/v2` with pinned
  `{run_id, daemon:{id,endpoint}, container:{id,image_id,labels}}` (full
  64-hex container ID, `sha256:<64-hex>` image ID, run-owned `unix:///`
  endpoint) plus a read-only `verify_command` whose JSON output must match
  those pins exactly, include `daemon`, `run_id`, and an explicit
  `container_state` in `present/removed/never_created`; `stop` section with
  `api_stop_commands` and optional local `owned_processes`; `rollback` section
  with ordered `preserve_evidence_commands`, `cleanup_commands`, structured
  fixed `test_path_cleanup` object (`{"root": ..., "paths": [exact three
  current-run paths]}`, no external command/argv; `root` is `/` inside the
  real guest or an existing non-symlink F: sandbox directory for synthetic
  tests; the operation strictly validates mountinfo fields/separator, refuses mounts
  at/beneath targets via mountinfo and fd mount-id checks, and fails closed if
  mountinfo/fdinfo is unavailable/malformed/truncated; config
  validation rejects unknown keys/extra commands, wildcard/glob,
  relative paths, `..`, duplicates, any target other than the exact set
  `/var/lib/harnessport/t3`, `/var/lib/harnessport/t3-workspace`,
  `/run/harnessport-t3`, and non-F: non-`/` roots), `stop_stages`,
  `terminate_commands`, optional `verify_terminated_commands`, optional
  `guest_stop_marker`, and timeouts.

Hook semantics:

- **stop** only runs ownership-verified freeze/stop API mutations and stops
  locally owned workload processes. Local records require PID + `/proc`
  starttime + `run_marker` in cmdline + optional cgroup `unit`/`scope`; mismatches
  fail closed and never signal baseline containerd/unrelated processes. Stop
  never deletes containers/images or daemons. Empty stop/owned lists never
  confirm a stop: stop must either execute a real stop action or explicitly
  verify the owned container as `removed`/`never_created` (else
  `stop_no_operation_configured_or_verified_absent_state`).
- **rollback** runs in fixed order: preserve evidence → verify pinned
  daemon/ownership and run-bound stop confirmation (`stop-status.json` schema
  `r8a-t3-stop-status/v1`, hook=stop, matching run_id, success and
  stop_confirmed) → clean exact owned container/image while daemon is alive →
  stop test-owned daemon stages in listed order (`harnessportd`, `dockerd`,
  `containerd`) → run the built-in fixed `test_path_cleanup` operation over the
  exact current-run paths → terminate daemon/distro last. The fixed operation
  never executes external argv: it walks components with `O_NOFOLLOW`/dirfd,
  `lstat`s every entry and refuses any symlink component/entry without
  traversing (fail closed/residual), removes only the three exact paths, runs
  only after container cleanup and all test-daemon stages are confirmed, runs
  from guest root `/` in real T3 or an F: sandbox root in synthetic tests, and
  is skipped with a residual otherwise; it refuses any mount point at or
  beneath a target (strict schema validation then pre-scan of
  `/proc/self/mountinfo`, plus every opened directory's fdinfo `mnt_id` must
  equal the root mount id) and fails closed if mountinfo/fdinfo is
  unavailable, truncated or malformed (required numeric IDs, absolute
  root/mountpoint, options, `-` separator, exactly three post-separator fields,
  valid octal escapes). The terminate phase contains no path
  deletion. **Deletion prerequisites cannot be bypassed by config/empty
  lists:** destructive rollback requires non-empty preserve commands
  (`preserve_evidence_commands_missing`), never accepts
  `require_stop_confirmation:false` (config error/residual, cleanup skipped),
  and requires non-empty `stop_stages` where every stage has a real stop
  operation and confirmed ownership **before the first cleanup argv**:
  stage argv is validated with `validate_cmd_list` (so `commands:[[]]` is
  rejected), and ownership is confirmed by validated live
  `owned_processes` records or a successful executed
  `verify_ownership_command` result; empty, no-op, invalid-argv or
  unverified-ownership stages prevent all cleanup argv before deletion. Failed evidence preservation,
  unconfirmed stop, wrong daemon/partial ID, or ambiguous ownership **inhibit
  all deletion** (container cleanup and test path cleanup); non-destructive
  stop/terminate still run as safe emergency shutdown, residuals are recorded,
  and exit is nonzero. Verified `removed`/`never_created` container state is
  explicit (not ambiguity) and skips repeat container/image deletion. The
  terminate phase writes the terminal marker only for final termination and
  never contains test path deletion. A mutex (`hook.lock`) prevents concurrent
  hook passes.

## T3 invocation (future separate approval only)

Do not run these commands in T3a. Under approval, `t3_supervisor.py` is the
single entry point: it creates the new RUN_DIR, writes the fresh guest probe
snapshot, launches the one watchdog around `t3_stage_runner.py` with a separate
new `GUARD_DIR` log directory, and supplies `t3_hooks.py stop|rollback` as the
watchdog hooks and supervisor emergency fallback. The attempt-1 `LOG_DIR` is
never reused or overwritten. `--artifact` is the run root (which includes the
binary copy/logs); large pre-existing F: trees are covered by host free/VHDX
metrics and hashes, not walked each sample.

## Limitations

- A SIGKILL/power loss of the supervisor itself cannot execute fallback; this
  remains an explicitly reported residual risk. The supervisor handles watchdog
  heartbeat loss/hang and abnormal exit with one bounded emergency pass.
- Polling is a backstop, not an enforceable kernel quota; see the hard-limit
  caveat above. Guest metrics are only as good as the approved probe and its
  freshness bound; initial ready=false is allowed only within
  `--guest-ready-grace-ms`, then fails closed. After the guest first reports
  ready, ready=false is accepted only within one explicitly declared bounded
  restart transition (host monitoring stays active, baseline is not reset) or
  within the validated bounded R5 terminal transition that explicitly observes
  `distro_state=stopped` (lost probe or arbitrary error is not stopped). A real
  R2 restart therefore shows ready→stopped→ready under the same guard and a
  normal R5 shows ready→stopped; any unannounced ready loss, transition
  timeout, unverified stop, or restart beyond the declared count fails closed.
- A blocked F: writer cannot block controller cleanup (async evidence/bounded
  writes), but evidence may be delayed/lost; the guard reports this as
  monitoring/evidence failure when observed.
- Hook ownership validation is local `/proc` based for local records; remote
  (future in-distro) stages must use `verify_ownership_command` plus exact
  manifest records and bounded commands supplied by the approved run config.
  No real WSL/Docker/Podman/registry action was run or verified in T3a.

## Synthetic test evidence (Closures #1–#2)

Run on F:-only mocks:
`python3 -m unittest test_f_only_watchdog.py test_r8a_t3_closure1.py -v` →
**69 tests, OK**, 43.950 s. Full log retained at
`/mnt/f/_tmp/closure2-all-tests.log` and
`docs/reviews/2026-12-28-r8a-t3a-closure2-tests.txt`; test run directories are
retained under `/mnt/f/_tmp/r8a-t3a-watchdog-tests/` (`closure1-*` and
`closure2-*`). This is original 8 + 28 Closure #1 + 33 Closure #2 regressions:
Closure #2 covers continuous host sampling/cleanup samples on initial reserve
breach with a transient hard-limit spike and no PASS, guest/host/VHDX channel
loss recorded as explicit unknown/degraded metrics while healthy channels keep
sampling, bounded R5 terminal transition verified stopped / timeout / invalid /
early-during-R2 / unverified-after-exit-0 failures, a full synthetic
supervisor→watchdog→stage-runner→hooks normal cycle with R2
ready→stopped→ready plus R5 ready→stopped returning 0 with no emergency or
repeat teardown, read-only probe contract and probe errors not observed as
stopped, failed preserve/wrong daemon/partial ID/stale stop record → zero
delete calls with safe stop still running, verified removed/never-created
skipping deletion, separate test-path cleanup gated on stop confirmation,
fatal cleanup exception not claimed complete, and supervisor rejection of a
matching exit=2 summary with unverified cleanup, plus fixed symlink-safe exact-path cleanup (F: sandbox root), rejection of invalid/extra/wildcard/baseline/traversal configs, symlink component/entry refusal with outside targets intact, mount-crossing refusal via synthetic mountinfo (below/exact target and unavailable mountinfo fail closed), malformed/truncated/NUL-containing mountinfo records failing closed without deletion (including the 5-field truncated record, invalid separator/IDs/escapes, and NUL in source/options/fstype), removal only after confirmed daemon stages, no-op stop rejection and explicit verified-absent stop acceptance, rejection of `require_stop_confirmation:false`, missing preserve commands and empty/no-op daemon confirmations with zero cleanup argv and intact path sentinels, preflight rejection of `commands:[[]]` and failed stage ownership verification before any cleanup argv with sentinels intact, and corrected full-cycle assertion. Real
WSL/Docker/VHDX/API behavior remains NOT VERIFIED.
