# R8a T3a preparation report — isolation, baseline runtimes, F:-only watchdog

**Date:** 2026-12-28 (Asia/Vladivostok). **Scope:** preparatory work only.
**No WSL distro, Docker, Podman, registry pull, C: access, package install,
product source edit, global `.wslconfig` change, data deletion, hook disable or
force-push was performed.** Issue #18 remains **OPEN**. Real remediation of the
WSL blockers and the T3 rerun are **not authorized by this task**; a separate
owner decision is required.

## Status matrix

| Item | Result |
|---|---|
| First T3 attempt (2026-12-24) | **FAIL / BLOCKED** at mandatory pre-dockerd isolation preflight; dockerd/pull/API not run |
| Attempt-1 logs/results preserved | **PASS** — original bytes + sha256 manifest under `docs/reviews/2026-12-28-r8a-t3-attempt1/` and raw source retained |
| Binary reuse check without rebuild | **PASS** — worktree HEAD/tree/clean, SHA-256 and byte-identical copy verified; no cargo run |
| External F:-only watchdog implementation | **PASS** — implemented in `tools/r8a-t3-watchdog/f_only_watchdog.py` |
| Watchdog synthetic tests | **PASS** — 8/8 tests, rc 0, 2.906 s; evidence retained |
| Revised T3 plan | **PASS** — Rev 2 created; original plan retained with pointer |
| `/etc/wsl.conf` isolation change | **PREPARED / NOT RUN / NOT VERIFIED** (no WSL access in T3a) |
| WSLg/shared mounts/sockets after targeted restart | **NOT VERIFIED / NOT RUN** |
| Baseline containerd/Docker separation solution | **PREPARED / NOT RUN / NOT VERIFIED** |
| Separate VM on F: alternative | **PROPOSED / NOT DEPLOYED** |
| T3 rerun, T4–T5, R8b, R9, Windows gate | **NOT AUTHORIZED / NOT STARTED** |

## 1. Updated plan and attempt-1 preservation

- Superseding plan:
  `docs/superpowers/plans/2026-12-28-r8a-t3-docker-runtime-rev2.md` (Rev 2).
  Original plan retained, with a revision note pointing to Rev 2.
- Preserved evidence: `docs/reviews/2026-12-28-r8a-t3-attempt1/` (14 files incl.
  README and `SHA256SUMS`); raw originals remain in
  `/mnt/f/_tmp/r8a-t3-docker-2026-12-24-01/`. The 8.6 MB built binary is not
  duplicated in git (already preserved in the build worktree and raw LOG_DIR).
- First failed preflight checks: 9p drvfs mounts `/mnt/c..i` and
  `/usr/lib/wsl/drivers`; `/mnt/wslg` + WSLg mounts/sockets; WSLInterop binfmt
  and `/run/WSL` sockets; `/etc/wsl.conf` only `[boot] systemd=true`; baseline
  `containerd.service` active/enabled and pre-existing `/var/lib/docker` not
  covered by original preflight. Docker/Podman services were inactive/disabled,
  no `/var/run/docker.sock`, no image/test resources created.
- Accepted audit correction in plan and evidence: build disk usage was sampled
  only before/after, not continuously; final size does not demonstrate floor
  compliance. Every future bounded stage must run under the F:-only watchdog.

## 2. Exact revised `/etc/wsl.conf` plan (future separate approval; not applied)

Target **only** `/r8a-runtime`'s `/etc/wsl.conf`; candidate exact content:

```ini
[boot]
systemd=true

[automount]
enabled=false
mountFsTab=false

[interop]
enabled=false
appendWindowsPath=false
```

- Backup exact current bytes to F: `LOG_DIR/wsl.conf.orig` and
  `/var/lib/harnessport/t3a/wsl.conf.orig` (0600), verify SHA-256 first.
- Atomic write candidate; no `/etc/fstab` edit; no global `.wslconfig`; no other
  distro; no `wsl --shutdown`; only `WSL_EXE --terminate r8a-runtime` then
  targeted start as root for verification.
- Verification (all recorded to F:): systemd PID 1 healthy and baseline units
  unchanged; `findmnt`/`/proc/mounts` no 9p/drvfs/plan9/virtiofs and no
  `/mnt/c..i`, `/mnt/wsl`, `/mnt/wslg`, `/mnt/wslg/*`, `/usr/lib/wsl/drivers`,
  `/tmp/.X11-unix`; fstab ignored; no WSLInterop binfmt, `/run/WSL`, interop or
  WSLg/Pulse/wayland/X11 sockets; `ss -lx`/`ss -ltnup` only expected systemd/dbus
  loopback sockets, no Docker/Podman sockets/listeners; actual path-isolation
  negative tests.
- **Go/no-go:** local-only remediation is acceptable only if all above pass. If
  WSLg or shared mounts/sockets remain, local `/etc/wsl.conf` is insufficient:
  stop, do not weaken preflight or unmount host-shared infrastructure, present
  the F: VM proposal for owner decision. Rollback: restore original bytes,
  verify SHA, targeted terminate/start verification, return `r8a-runtime` to
  Stopped; no other files removed.
- Separate VM alternative (proposed, not deployed): dedicated Linux VM on F:
  (Hyper-V Gen2 or approved QEMU if needed), VM disk/config/checkpoints on F:,
  no host drive sharing/WSLg/interop/9p, isolated or offline network with pinned
  image, Docker/containerd inside VM under separate approval, same T3
  verification and watchdog monitoring of F: VM VHDX, stop/delete only owned VM
  with approval. Requires owner confirmation of hypervisor and network policy.

## 3. Existing containerd/Docker baseline solution (prepared; not run)

Baseline is preserved, never stopped/disabled/deleted/pruned: system
`containerd.service` active/enabled and its process/data; Docker/Podman
service/socket inactive/disabled; existing `/var/lib/docker` (engine-id,
buildkit dirs; containers empty), `/var/lib/containers`, `/etc/docker` and
`/etc/containerd` untouched. Preflight snapshots states, PIDs/starttimes,
engine-id hash, inventories and paths; baseline drift aborts.

Test-owned runtime uses only new paths:
- state/data `/var/lib/harnessport/t3/{containerd-root,containerd-config.toml,docker-data,docker-cli-config,logs,state,bin}`;
- sockets/runtime `/run/harnessport-t3/{containerd.sock,docker.sock,containerd-state,docker-exec,containerd.pid,dockerd.pid}`;
- workspace `/var/lib/harnessport/t3-workspace/{readonly,writable}`.
- Test-owned `containerd` is started directly with explicit run-owned
  config/root/state/address; test-owned `dockerd` directly with
  `--host=unix:///run/harnessport-t3/docker.sock`, run-owned data-root/exec-root/
  pidfile, `--containerd=/run/harnessport-t3/containerd.sock`,
  `--bridge=none --iptables=false --ip-forward=false --ip-masq=false`; no system
  `docker.service`/`docker.socket`, no `/var/run/docker.sock`, no TCP listener.
  API endpoint and negative-socket test use the test-owned socket.
- Rollback order: capture logs → exact owned container/image cleanup via test
  socket → stop test-owned harnessportd/dockerd/containerd by verified PID →
  verify baseline containerd/data/Docker/Podman unchanged → remove only exact
  new test dirs → terminate distro last/restore wsl.conf only if approved;
  ambiguity fails closed without deletion.

## 4. F:-only watchdog — implementation and synthetic tests

Artefacts: `tools/r8a-t3-watchdog/f_only_watchdog.py`,
`tools/r8a-t3-watchdog/test_f_only_watchdog.py`,
`tools/r8a-t3-watchdog/README.md`, test log
`docs/reviews/2026-12-28-r8a-t3a-watchdog-tests.txt` (sha256
`395e1c93261bd2f78e0b715aab269cdf6c6b0a3ef2e7c43fbb18e0e31e24e6f3`).
Environment: Linux Python `3.14.4`; all synthetic paths under
`/mnt/f/_tmp/r8a-t3a-watchdog-tests/`; no WSL/Docker/Podman/C: touched.

Implemented:
- sample cadence 1..1000 ms (T3 config 250 ms, `max-sample-gap` 1500 ms);
  observed sample gap >1000 ms / monitor stall / sample or evidence failure
  fails closed (exit 11);
- tracks F: free bytes (`statvfs`), VHDX absolute size + growth per file
  (baseline captured preflight), artifact total/new bytes (baseline captured);
- emergency reserves trigger before hard limits: free floor 4 GiB + reserve
  512 MiB; artifact hard 4 GiB - reserve 256 MiB; VHDX growth hard 512 MiB -
  reserve 64 MiB; optional absolute VHDX cap; hard breaches also abort (10);
- stops actual processes: child process group/session, tracked descendants by
  `/proc` PID+starttime including setsid, then JSON-argv stop hook for
  in-distro test-owned processes, then rollback hook; bounded timeouts and
  stdout/stderr/exit/hash evidence; ambiguity/nonzero hook maps to exit 14/15;
- preserves every-sample `timeseries.jsonl` flushed+fsynced, `events.jsonl`,
  atomic `last-state.json`, `summary.json` (measured peaks/breaches/primary and
  final exit codes), `stop.json`, `rollback.json`, `exit-code.txt`, child and
  hook stdout/stderr;
- documented exit codes: 0 success, 2 config, 10 threshold/reserve, 11
  monitoring, 12 cancellation, 13 child failure, 14 stop failure, 15 rollback
  failure.

Test command and result:

```text
python3 -m unittest -v tools/r8a-t3-watchdog/test_f_only_watchdog.py
Ran 8 tests in 2.906s — OK (rc 0)
```

Coverage/results (latest retained synthetic run dirs):
- unit: interval >1000 rejected config rc 2; free floor/reserve/hard, artifact
  reserve/hard, VHDX growth reserve/hard and absolute reserve math; stale-gap
  predicate;
- artifact reserve breach: baseline 1,000 B; hard max 400,000 B; reserve
  100,000 B; child wrote 350,000 B. Peak measured `artifact_total=351,000` B
  (>300,000 trigger, <400,000 hard), exit 10; child+grandchild+in-distro
  synthetic process stopped, survivors 0; stop/rollback executed true rc0;
  max sample interval 40.097 ms; timeseries contains breaching sample;
- VHDX growth reserve breach: baseline 200,000 B; hard 300,000 B; reserve
  50,000 B; child appended 270,000 B. Peak growth `270,000` B (>250,000
  trigger, <300,000 hard), exit 10; processes stopped; rollback evidence;
- monitoring loss: synthetic VHDX renamed (preserved as `.moved`), next sample
  raised monitor error; exit 11; monitor_error recorded; stop/rollback executed,
  child/grandchild/in-distro stopped;
- cancellation: SIGTERM to watchdog; exit 12; stop/rollback executed; processes
  stopped; rollback marker preserved;
- rollback failure: rollback hook exit 7; primary 12, final exit 15;
  `rollback_failed=true`, rollback stdout/exit recorded;
- child failure: child exit 3; exit 13; stop/rollback executed; child stdout
  preserved in log dir;
- success: exit 0; stop/rollback NOT executed; child stdout preserved; max
  observed interval 40.105 ms; no abort process killed;
- invocation constraints: all persisted/monitored paths validated under
  `/mnt/f`; `--require-hooks` enforces hooks for future T3; reserved emergency
  headroom is explicit; SIGKILL/power loss of watchdog itself remains a
  documented limitation requiring outer supervision.

## 5. Binary reuse check (no rebuild)

Evidence: `docs/reviews/2026-12-28-r8a-t3-binary-reuse.txt`.
- `BUILD_SHA = 2e04a626d5c6b37a19ff21b67da1fa27cf1fbaf1`.
- Build worktree HEAD equals `BUILD_SHA`; tree
  `eabf0522f02e3162bb9adb54875db0d90e3ac01e` equals commit tree; status clean;
  diff against `BUILD_SHA` empty.
- Worktree binary and LOG_DIR copy are byte-identical, size `8,593,376`,
  SHA-256 `40c53b8faaa3e882ecf5918bc3ff96a0ef7e903e317bbbc2f482ad792fc30cff`;
  `binary-sha.txt`, `build-meta.txt`, `build-release.log` hashes match preserved
  copies; build log shows offline locked release build at 2026-12-24 47.64 s.
- Binary does not embed BUILD_SHA string; provenance is exact clean worktree +
  recorded SHA/build log + byte-identical copy. **Reuse is approved in the
  prepared plan without cargo invocation if preflight rechecks all of these;
  mismatch = abort, no rebuild.**

## 6. Exact future changes list (for separate approval; none done in T3a)

1. Preserve baseline: no edits/deletions to `/etc/fstab`, global `.wslconfig`,
   `/var/lib/docker`, `/var/lib/containers`, `/var/lib/containerd`,
   `/etc/docker`, `/etc/containerd`, existing worktrees/stash/logs, any product
   source; no hooks disable/force-push.
2. WSL isolation only after approval: backup `/etc/wsl.conf` (F: + in-distro
   0600), replace only `r8a-runtime:/etc/wsl.conf` with exact candidate, save
   candidate sha, targeted `wsl --terminate r8a-runtime`, targeted start/read-
   only verification, strict go/no-go; optional restore original on rollback.
3. Test-owned runtime only: create exact new dirs/sockets/PID files under
   `/var/lib/harnessport/t3*` and `/run/harnessport-t3`; copy reused binary;
   start test-owned containerd+dockerd with explicit flags; use test socket/
   data root/state; never start system Docker unit; never modify baseline
   containerd/data. Pull pinned image only if absent in test data root.
4. Watchdog: new F: LOG_DIR; invoke `f_only_watchdog.py` with
   `--require-hooks`, interval 250 ms, exact VHDX
   `/mnt/f/WSL/r8a-runtime/ext4.vhdx`, artifact roots = LOG_DIR/run-owned F:
   dirs, limits/reserves above, bounded command runner, test-owned-PID stop hook
   and ordered rollback hook; preserve timeseries/peaks/exit codes/hook output.
5. Optional rollback of isolation change: restore original `/etc/wsl.conf`
   bytes, verify hash, targeted restart, terminate distro to Stopped; no other
   files removed.
6. Optional VM alternative only if approved: provision separate VM on F: per
   §2; not deployed now.

## 7. Rollback summary

- T3a itself: changes are only new docs/tooling/evidence plus a new worktree/
  branch; existing main `.gitignore`, stash, build worktree, attempt logs and
  product code remain untouched. Revert/close branch or PR restores docs-only
  diff; no data was deleted.
- Future T3 failure: watchdog abort (exit 10/11/12/13/14/15) executes child-tree
  stop, in-distro test-owned stop hook, and ordered rollback hook; logs first,
  exact ID resolution, only owned resources removed, test daemons stopped by
  verified PIDs, baseline containerd/data verified unchanged, distro
  terminated last, `/etc/wsl.conf` restored only if approved. Ownership
  ambiguity = fail closed, no deletion, report residual state.

## 8. Remaining risks / unverified

- WSL isolation outcome after `/etc/wsl.conf` change is unverified; WSLg and
  `/mnt/wsl` may persist (host-shared); strict gate likely forces VM proposal.
- No real runtime execution in T3a: WSL remediation, baseline runtime startup,
  image pull, API sandbox cycle, watchdog on real WSL/VHDX are NOT VERIFIED.
- Linux distro disk cannot be scanned directly from host ext4; VHDX growth and
  F: budgets are proxies; in-distro free-space floor still needs checks inside
  the approved run.
- Watchdog cannot act after its own SIGKILL/power loss; outer supervisor needed.
  Sampling intervals/reserves reduce but do not eliminate between-sample spikes;
  a kernel cgroup/quota is not provided by this script.
- Baseline containerd remains active; coexistence and resource contention with
  test-owned containerd are unverified; data isolation relies on explicit
  run-owned paths and pre/post baseline verification.
- VM alternative availability/hypervisor, network policy and rollback path are
  unverified; not deployed.
- Issue #18 stays OPEN; T3 real run/T4–T5/R8b/R9 not started; production
  certification/Windows/Docker/Podman claims remain NOT VERIFIED.
