# R8a T3 — Real Docker Runtime Run in `r8a-runtime` (Rev 2, T3a preparation)

> **Status: PROPOSED / HOLD — T3a PREPARATION ONLY, NOT EXECUTED.**
> This revision follows the first T3 attempt FAIL/BLOCKED at mandatory
> pre-dockerd isolation preflight and the accepted disk-budget audit finding.
> No WSL, Docker, Podman, registry pull, C: access, package install, product
> source edit, data deletion, hook disable or force-push was performed while
> preparing this revision. A separate explicit owner authorization is required
> for: (1) the `/etc/wsl.conf` isolation change in `r8a-runtime` and its targeted
> restart verification; (2) the test-owned containerd/Docker runtime approach
> and baseline preservation; and (3) the real T3 rerun. T4–T5, R8b/R9,
> production certification and Windows gate remain out of scope.

**Original baseline plan (preserved):**
`docs/superpowers/plans/2026-12-24-r8a-t3-docker-runtime.md` at master
`6b2fe256b168b1514e136fde9018ac4ab1ffd51c` (historically preserved in git; this
Rev 2 supersedes its conflicting preflight/runtime assumptions while retaining
its accepted API, image, sandbox and verification requirements).

## 1. Attempt 1 outcome and preserved evidence

- Run `t3-docker-2026-12-24-01`: **FAIL / BLOCKED at mandatory isolation
  preflight before `docker.service`/`dockerd` started**. Image pull,
  `harnessportd`, HTTP/API calls and sandbox cycle: **NOT RUN (0 HTTP)**.
- Failed checks: 9p drvfs automount of `/mnt/c..i` and `/usr/lib/wsl/drivers`;
  `/mnt/wslg` and WSLg mounts/sockets present; WSL interop
  `WSLInterop` binfmt and `/run/WSL` interop sockets present; `/etc/wsl.conf`
  had only `[boot] systemd=true`; baseline runtime was not clean
  (`containerd.service` active/enabled with `/usr/bin/containerd`; existing
  `/var/lib/docker` with engine-id/buildkit, containers empty; Docker/Podman
  inactive/disabled).
- Preserved original logs and summaries are in
  `docs/reviews/2026-12-28-r8a-t3-attempt1/` with `SHA256SUMS`; full raw
  source remains `/mnt/f/_tmp/r8a-t3-docker-2026-12-24-01/`. The 8.6 MB binary
  is preserved in the source directory and build worktree, not duplicated in
  git. Rollback at attempt 1 only terminated `r8a-runtime`; baseline VHDX
  size unchanged; no test resources existed.
- **Disk-budget audit correction accepted:** the build used a single cargo
  command without a concurrent watchdog; free space and VHDX size were sampled
  only before and after, not at ≤1 s intervals. Final retained size
  (build worktree 238,025,662 + LOG_DIR 8,632,730 = 246,658,392 bytes) proves
  final size only. A peak/floor-compliant run was **NOT VERIFIED**; the rerun
  must be under the external F:-only watchdog in §5.

## 2. Exact inputs and changes from Rev 1

- `BUILD_SHA = 2e04a626d5c6b37a19ff21b67da1fa27cf1fbaf1` (unchanged).
- **Binary reuse (no rebuild):** reuse the already built and SHA-verified
  binary from the clean detached worktree
  `/mnt/f/_Project/DSH WSL/.dsh-worktrees/worktree/impl/r8a-t3-build-2e04a62`
  or its byte-identical copy
  `/mnt/f/_tmp/r8a-t3-docker-2026-12-24-01/harnessportd`:
  - SHA-256 `40c53b8faaa3e882ecf5918bc3ff96a0ef7e903e317bbbc2f482ad792fc30cff`
  - size `8,593,376` bytes
  - worktree HEAD equals `BUILD_SHA`, tree equals
    `eabf0522f02e3162bb9adb54875db0d90e3ac01e`, worktree clean, diff against
    `BUILD_SHA` empty, copy byte-identical (`cmp`).
  - Preflight must re-check all of the above plus `binary-sha.txt` /
    `build-release.log` provenance; any mismatch aborts without rebuilding.
    Evidence: `docs/reviews/2026-12-28-r8a-t3-binary-reuse.txt`. The binary does
    not embed the build SHA string; provenance is the clean exact-SHA worktree
    plus recorded SHA-256/build log and preserved byte-identical copy.
- `DOCS_HEAD_AT_RUN`: re-check at run start; docs/tooling commits after
  `BUILD_SHA` must leave product code tree equal (record `git diff --name-only;
  no source/manifest changes unless explicitly approved). Never reset/stash main.
- `T3_IMAGE_REF`, `T3_AMD64_MANIFEST_DIGEST`, `T3_IMAGE_ID`, image metadata:
  unchanged from Rev 1. Pull only exact pinned reference after approval and only
  if absent from the test-owned data root; digest/ID/platform/layer mismatch or
  pull over budget aborts.
- `RUN_ID` for the next approved run must be a new ID (for example
  `t3-docker-YYYY-MM-DD-NN`), new F: `LOG_DIR`, new test-owned paths; never
  overwrite attempt-1 logs or reuse a non-zero LOG_DIR.
- `T3_ENV_ID`/`T3_DAEMON_ID`: discovered at run time from the copied binary and
  test-owned daemon; recorded before use.
- Resource/disk limits remain: container CPU 0.5 core, RAM 512 MiB, PIDs 64,
  network none, read-only rootfs, non-root 65532:65532, `/tmp` tmpfs 64 MiB
  noexec/nosuid/nodev, `/workspace` RO and `/data` RW under test-owned dirs,
  verification-to-stop deadline 120 s.
- Host/distro budgets enforced by watchdog: F: free hard floor 4 GiB + reserve
  512 MiB; artifact hard max 4 GiB + reserve 256 MiB; VHDX growth hard max
  512 MiB + reserve 64 MiB; VHDX absolute size measured and recorded (optional
  absolute cap if approved); distro free floor ≥2 GiB before runtime start
  and ≥1 GiB throughout; sampling interval 250 ms (maximum allowed 1000 ms).

## 3. Isolation remediation plan — only `r8a-runtime`, reversible

### 3.1 Exact `/etc/wsl.conf` change (future approved remediation only)

Current file in attempt 1: only `[boot] systemd=true`. Exact target file:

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

This disables Windows drive automount, fstab mounting (`mountFsTab=false`) and
WSL interop (binfmt + Windows PATH), while preserving systemd as PID 1. No
other `/etc/wsl.conf` keys, no `/etc/fstab` edit, no global `.wslconfig`
change, no other distro change, no `wsl --shutdown` (global shutdown is
forbidden), no packages, no systemd unit changes.

### 3.2 Future apply / targeted restart / verify sequence

All commands below require the separate remediation approval; they were **NOT
executed in T3a**. `WSL_EXE` denotes the approved
`/mnt/c/Windows/System32/wsl.exe`; no C: access is authorized in T3a.

1. **Backup first (F: and inside distro):** record `sha256sum /etc/wsl.conf`,
   copy exact bytes via stdin to `LOG_DIR/wsl.conf.orig` and to
   `/var/lib/harnessport/t3a/wsl.conf.orig` (new backup file only), mode 0600.
   Verify backup SHA-256 equals current; abort if distro is not `r8a-runtime`
   or backup differs. Record `wsl.exe -l -v` before: `r8a-runtime` Stopped is
   baseline; other distros must not be changed by this step.
2. **Atomic write only the target file:** create temporary file in `/etc` with
   exact candidate content, `chmod 0644`, `mv` over `/etc/wsl.conf`, verify
   `sha256sum` and `cat` equal candidate. Do not touch `/etc/fstab`.
3. **Targeted restart only:** `WSL_EXE --terminate r8a-runtime`; verify
   `wsl.exe -l -v` shows only `r8a-runtime` transitioned and other distros
   were not terminated/changed. Start only `r8a-runtime` as root for read-only
   verification. Never use `wsl --shutdown` or change `.wslconfig`.
4. **Mandatory post-restart verification (all recorded to F: LOG_DIR):**
   - **Systemd:** PID 1 `systemd`; `systemctl is-system-running` healthy;
     `containerd.service` baseline active/enabled; Docker/Podman
     service/socket inactive/disabled as baseline.
   - **Mounts/shared surfaces:** `findmnt -rn -o
     TARGET,FSTYPE,SOURCE,OPTIONS,PROPAGATION` and `/proc/mounts` must show:
     no `9p`, `drvfs`, `plan9`, `virtiofs`; no `/mnt/c`, `/mnt/d`, `/mnt/e`,
     `/mnt/f`, `/mnt/g`, `/mnt/h`, `/mnt/i`; no `/mnt/wsl`; no `/mnt/wslg`
     or `/mnt/wslg/*`; no `/usr/lib/wsl/drivers`; no `/tmp/.X11-unix`.
     Also record any residual `/usr/lib/wsl/lib`, `/init` and kernel mounts;
     any residual WSL-host-shared mount/socket means the strict gate below
     fails.
   - **fstab:** `mountFsTab=false` effective; `/proc/mounts` has no entry from
     `/etc/fstab`; `/etc/fstab` content recorded unchanged.
   - **Interop:** no `/proc/sys/fs/binfmt_misc/WSLInterop` or
     `WSLInterop-late`; no `/run/WSL` or interop sockets; no `WSL_INTEROP`
     environment value; PATH contains no Windows mount path; no Windows
     processes visible; do not execute any Windows/C: binary for testing.
   - **WSLg/shared sockets:** `/mnt/wslg` absent; `ss -lx` and `ss -ltnup` show
     no `/mnt/wslg/weston-notify.sock`, wayland/Pulse sockets, no
     `/run/WSL/*_interop`, no `/tmp/.X11-unix`; only expected systemd/dbus
     loopback sockets remain; no Docker/Podman listeners.
   - **Actual isolation:** `test ! -e /mnt/c` … `/mnt/i`, `/mnt/wsl`,
     `/mnt/wslg`; no host drive/drvfs accessible; no Windows interop; no
     test-owned runtime started yet; VHDX still on F:.
5. **Go/no-go gate:** local `r8a-runtime` settings are locally sufficient
   **only if every check above passes** (in particular WSLg and `/mnt/wsl`
   shared mounts/sockets are gone or the owner explicitly approves a revised
   isolation boundary; this plan does not weaken the strict gate). If WSLg or
   shared mounts/sockets remain, `/etc/wsl.conf` alone cannot satisfy isolation:
   **STOP — local-only remediation FAIL/BLOCKED; do not unmount host-shared
   infrastructure, do not change global `.wslconfig`, do not weaken preflight;
   propose the separate F: VM alternative (§4) for owner review.**
6. **Reversible rollback of this change:** restore exact original bytes from
   `/var/lib/harnessport/t3a/wsl.conf.orig` (or F: backup via approved stdin) to
   `/etc/wsl.conf`, verify SHA-256 equals `wsl.conf.orig`, `WSL_EXE --terminate
   r8a-runtime`, start only `r8a-runtime` to verify original mounts/interop
   baseline is restored, record after-hash and `wsl.exe -l -v`, then terminate
   `r8a-runtime` back to Stopped if owner does not want it running. Remove no
   other file; remove backup only with explicit approval. If restoration or
   targeted restart fails, record residual state and stop for owner decision.

## 4. Alternative if local `r8a-runtime` isolation is insufficient — separate VM on F:

**Proposal only — NOT deployed, NOT authorized, NOT verified.** If step 3.5
fails because WSLg or shared mounts/sockets remain, use a dedicated Linux VM
whose disk/config/checkpoints all live on F: (for example a Hyper-V Generation 2
Ubuntu 24.04 VM with VHDX under F:; if Hyper-V is unavailable, a dedicated
QEMU/other hypervisor VM on F: proposed for owner decision). Requirements:
- Disable/avoid host drive sharing, clipboard/drive redirection, WSLg,
  interop and 9p; guest sees only its own virtual disk(s) on F:; no host `C:`
  or F: drive mounted into guest.
- Isolated virtual network (or offline); pull pinned image only inside guest
  under approval, or preload exact pinned image offline; no host Docker socket.
- Install Docker/containerd inside the VM only under separate owner approval;
  use test-owned data root/socket/state inside VM exactly as §5; no host
  systemd services or `/var/lib/docker` touched.
- Run the same T3 API/sandbox verification, external watchdog monitoring the
  VM disk VHDX on F: and F: artifact/free space, same stop/rollback hooks
  (stop guest test processes, preserve evidence, stop/delete only owned VM
  after approval), same budgets.
- Do not deploy or create the VM in T3a; owner must first confirm hypervisor
  availability, exact F: paths, network/offline image policy and rollback.
  Without an approved alternative, T3 stays BLOCKED.

## 5. Existing containerd and Docker baseline — preserve data, isolate test runtime

Attempt 1 found baseline inside `r8a-runtime`: `containerd.service`
active/enabled with `/usr/bin/containerd`; Docker service/socket inactive/
disabled; Podman inactive/disabled; `/var/lib/docker` pre-existed with
`engine-id`, buildkit and dirs, containers empty; `/var/lib/containers`
exists; `/etc/docker/daemon.json` absent; no `/var/run/docker.sock`. Never stop,
disable, delete, migrate or prune the baseline containerd/service/data.

### 5.1 Baseline snapshot (read-only, before any test mutation)

Record in F: `LOG_DIR/baseline-runtime.txt`:
- `systemctl show -p ActiveState,SubState,UnitFileState` for `docker.service`,
  `docker.socket`, `containerd.service`, `containerd.socket`, `podman.service`,
  `podman.socket`; `pgrep -af` PIDs/command lines for containerd/dockerd/podman;
  for baseline containerd record PID, `/proc/PID/stat` starttime and unit cgroup.
- Read-only metadata and hashes: `/var/lib/docker/engine-id` sha256,
  directory stat, `find`/containers inventory count, `/var/lib/containers`
  stat, `/etc/docker/daemon.json` absent/unchanged, `/etc/containerd` stat and
  config path; record `/run/containerd/containerd.sock` baseline.
- Test-owned paths must be absent before start: `/var/lib/harnessport/t3`,
  `/var/lib/harnessport/t3/containerd-root`, `/var/lib/harnessport/t3/docker-data`,
  `/var/lib/harnessport/t3-workspace`, `/run/harnessport-t3`.
- Preflight baseline gate (revised from Rev 1): allow the known baseline
  containerd service/process and existing `/var/lib/docker`; require no
  `dockerd`/`podman`/`conmon`, no `/var/run/docker.sock`, no test paths/sockets,
  Docker/Podman units inactive+disabled, baseline containerd snapshot stable.
  Any pre-existing container/image in `/var/lib/docker` that is ambiguous, or
  any baseline drift, aborts (do not clean/delete).

### 5.2 Separate test-owned runtime (paths and startup)

Create only after isolation gate passes, as new test-owned dirs (mode 0700
where appropriate):
- state/data: `/var/lib/harnessport/t3/containerd-root`,
  `/var/lib/harnessport/t3/containerd-config.toml` (run-owned config copied from
  `/etc/containerd/config.toml` read-only if present, otherwise generated via
  `containerd config default`; never edit system config),
  `/var/lib/harnessport/t3/docker-data`, `/var/lib/harnessport/t3/docker-cli-config`,
  `/var/lib/harnessport/t3/logs`, `/var/lib/harnessport/t3/state`,
  `/var/lib/harnessport/t3/bin` (reused binary mode 0555);
- runtime/sockets: `/run/harnessport-t3/containerd.sock`,
  `/run/harnessport-t3/docker.sock`, `/run/harnessport-t3/containerd-state`,
  `/run/harnessport-t3/docker-exec`, PID files
  `/run/harnessport-t3/containerd.pid`, `/run/harnessport-t3/dockerd.pid`;
- workspace: `/var/lib/harnessport/t3-workspace/readonly` (root 0755),
  `/var/lib/harnessport/t3-workspace/writable` (65532:65532 0750).

Future approved startup (test-owned processes only; never start
`docker.service`/`docker.socket`):
1. Start test-owned containerd directly with explicit run-owned paths:
   `/usr/bin/containerd --config /var/lib/harnessport/t3/containerd-config.toml
   --root /var/lib/harnessport/t3/containerd-root
   --state /run/harnessport-t3/containerd-state
   --address /run/harnessport-t3/containerd.sock`, record PID in
   `containerd.pid` and `/proc/PID/stat` starttime. Do not signal or change
   baseline containerd PID/service.
2. Start test-owned dockerd directly (not systemd unit, no TCP listener):
   `DOCKER_CONFIG=/var/lib/harnessport/t3/docker-cli-config dockerd
   --host=unix:///run/harnessport-t3/docker.sock
   --data-root=/var/lib/harnessport/t3/docker-data
   --exec-root=/run/harnessport-t3/docker-exec
   --pidfile=/run/harnessport-t3/dockerd.pid
   --containerd=/run/harnessport-t3/containerd.sock
   --bridge=none --iptables=false --ip-forward=false --ip-masq=false
   --log-level=info`.
   Record PID/starttime; wait for test socket only; verify `ss -ltnup` has no
   TCP Docker listener and `/var/run/docker.sock` remains absent.
3. Verify `docker --host unix:///run/harnessport-t3/docker.sock info` reports
   `DockerRootDir=/var/lib/harnessport/t3/docker-data`, server version
   `29.1.3`, expected cgroup v2 and a non-empty `T3_DAEMON_ID`; record daemon
   ID. Check baseline `/var/lib/docker` metadata/hash and baseline containerd
   PID/service are unchanged. Image inspect/pull uses only the test socket and
   test data root; baseline Docker data is never used or modified.
4. All T3 config uses `runtime: "docker"` endpoint
   `unix:///run/harnessport-t3/docker.sock` and the isolated paths above; the
   Rev 1 negative socket-mount test uses the test-owned socket path
   `/run/harnessport-t3/docker.sock` (and must still refuse it). The test-owned
   daemon is reachable only by root via its local Unix socket; no TCP host.
5. Preserve all original Rev 1 checks for container isolation, labels,
   ownership, image ID/digest/platform, mounts, capabilities, `/tmp` noexec,
   cgroup limits and 120 s deadline, adapted only for the test-owned socket,
   data root and dirs.

### 5.3 Baseline/runtime rollback (exact order; no baseline deletion)

1. Stop API mutations; capture sanitized logs/evidence to F: LOG_DIR.
2. Resolve/stop/remove exactly owned test container and pinned image (only if
   absent at baseline) using test-owned socket; no prune, no prefix removal.
3. Stop test-owned `harnessportd`, then test-owned dockerd PID from
   `dockerd.pid`, then test-owned containerd PID from `containerd.pid`; verify
   PID + starttime/command line before signal; SIGTERM then bounded SIGKILL;
   verify both gone.
4. Verify baseline containerd PID/starttime/unit active+enabled unchanged,
   `/var/lib/docker/engine-id` hash and inventory unchanged,
   `/var/lib/containers` untouched, Docker/Podman units still inactive/disabled,
   no `/var/run/docker.sock`, no test TCP listener.
5. Remove only approved test-owned paths/dirs under
   `/var/lib/harnessport/t3`, `/var/lib/harnessport/t3-workspace`,
   `/run/harnessport-t3` (after exact verification; never wildcard-delete
   `/var/lib/harnessport` or any baseline path).
6. Terminate distro last (or restore `/etc/wsl.conf` first only if approved
   rollback of isolation); verify `r8a-runtime` Stopped and baseline service
   data preserved. If ownership/stop uncertain: fail closed, preserve evidence,
   report residual state; no uncertain deletion.

## 6. External F:-only watchdog (mandatory for every bounded stage)

Tool: `tools/r8a-t3-watchdog/f_only_watchdog.py` and tests in the same
directory; design/exit codes in `tools/r8a-t3-watchdog/README.md`. It is external
to the child, uses only F:-local state/evidence, and never calls WSL/Docker/
Podman itself. Every bounded build/start/isolation/pull/API stage is run as a
watchdog child under `--require-hooks` (build is skipped via binary reuse).

Required watchdog behavior (implemented and synthetically tested in T3a):
- sample interval configurable up to 1000 ms (T3 uses 250 ms); observed gaps
  >1000 ms or >`max-sample-gap-ms`, sample exceptions, missing/unreadable VHDX/
  artifact path or evidence-write failure fail closed (exit 11);
- monitor F: free space (`statvfs`), absolute VHDX size + growth relative to
  preflight baseline, artifact total/new bytes relative to baseline;
- emergency reserve triggers **before** hard limits: free below
  `floor + reserve` (4 GiB + 512 MiB), artifacts above `4 GiB - 256 MiB`,
  VHDX growth above `512 MiB - 64 MiB`; hard limit breaches also abort;
- stop actual test processes: own child process group/session plus tracked
  descendants (PID + `/proc` starttime, including setsid descendants), then
  JSON-argv `--stop-command-json` for in-distro test-owned processes;
  `--rollback-command-json` runs after stop and writes bounded stdout/stderr,
  exit code, timeout, hashes and timestamps;
- preserve `timeseries.jsonl` (flush+fsync every sample), `events.jsonl`,
  atomic `last-state.json`, `summary.json` (peaks/breaches/primary and final
  exit codes), `stop.json`, `rollback.json`, `exit-code.txt`, child/hook logs;
- exit codes: 0 success; 2 config; 10 threshold/reserve; 11 monitoring; 12
  cancellation (SIGINT/SIGTERM/cancel-file); 13 child failure; 14 stop failure;
  15 rollback failure. Success does not invoke abort hooks; all non-success
  paths run stop + rollback and record evidence.
- **T3 invocation:** `python3 "/mnt/f/_Project/DSH WSL/tools/r8a-t3-watchdog/f_only_watchdog.py"`
  with `--f-root /mnt/f`, new F: `--log-dir`, `--vhdx
  /mnt/f/WSL/r8a-runtime/ext4.vhdx`, `--artifact LOG_DIR` and run-owned F:
  temp dirs only, limits above, `--command-json` = bounded stage runner,
  `--stop-command-json` = hook that kills only test-owned PIDs inside
  `r8a-runtime` (PID files `/run/harnessport-t3/*.pid` and
  `/var/lib/harnessport/t3/*.pid`, verified cmdline/starttime; fallback
  targeted `--terminate r8a-runtime` only if exact PID stop fails, recording
  that baseline containerd stops only via distro termination and baseline data
  remains intact), `--rollback-command-json` = ordered §5.3 rollback + wsl.conf
  restoration only if approved, `--require-hooks`. `LOG_DIR` must be new; no
  pre-existing data or logs overwritten.
- If the watchdog itself is SIGKILLed or host power is lost, hooks cannot run;
  the outer approved runner must supervise the watchdog and preserve
  last-state/timeseries; this residual limitation is explicitly recorded.

## 7. Revised T3 task sequence (future approval only)

- **T0 Approval gate (blocking):** owner separately approves exact isolation
  change, baseline runtime plan, watchdog invocation/hook commands, new RUN_ID
  and LOG_DIR, and T3 rerun. Missing/ambiguous approval = NOT STARTED/BLOCKED.
- **T1 Provenance/reused binary:** record main HEAD/status/worktrees/stash; verify
  docs-only delta from `BUILD_SHA`; verify worktree HEAD/tree/clean/binary SHA
  as §2; create new LOG_DIR; read-only F: VHDX check (`/mnt/f/WSL/r8a-runtime/ext4.vhdx`
  size 2,327,838,720 baseline from attempt 1, mtime, F: free ≥ floor+reserve);
  copy reused binary to LOG_DIR/harnessportd; verify SHA; **no cargo rebuild**.
- **T2 Isolation remediation + verification:** execute §3 under watchdog;
  record all checks; go/no-go gate. Fail => rollback config as §3.6 and stop;
  if WSLg/shared mounts remain => local remediation BLOCKED, present §4 VM
  proposal, no weakening.
- **T3 Baseline/runtime startup:** snapshot baseline §5.1; create test-owned
  dirs/copy binary; start test-owned containerd+dockerd and verify §5.2; no
  system docker service, no baseline data changes.
- **T4-T5 API sandbox cycle:** retain all accepted Rev 1 checks (daemon identity,
  pinned image inspect/pull, doctor/env ID, limited test-mode harnessportd on
  loopback 127.0.0.1:41801, one owned sandbox create/approve/start/verify/stop/
  remove within 120 s, negative socket refusal, cgroup/mount/cap checks,
  redacted logs/token handling); adapt only endpoint/data/config paths per §5.
- **T6 Ordered rollback:** §5.3 plus watchdog hooks; preserve evidence; if
  isolation change was applied, restore `/etc/wsl.conf` only on approved
  rollback and verify; terminate `r8a-runtime` last as baseline Stopped.
- **T7 Report/stop:** PASS only for one real bounded Docker owned-sandbox run
  if every check/evidence/rollback passes; otherwise FAIL/BLOCKED with first
  failed assertion and rollback outcome. Always label TEST MODE / NOT
  CERTIFICATION. Do not merge/deploy/close Issue #18/start next phase; stop
  awaiting separate owner decisions.

## 8. Remaining risks / status

- Attempt 1 T3: FAIL/BLOCKED at isolation preflight; API/container cycle NOT RUN.
- Isolation after `/etc/wsl.conf` change: **NOT VERIFIED** (WSL not run in T3a);
  WSLg/shared `/mnt/wsl` may remain, forcing VM alternative.
- Reused binary provenance: verified by exact SHA/tree/hash/copy; no rebuild
  performed; preflight must re-check; binary lacks embedded build SHA string.
- Watchdog: implemented and synthetically tested on F: (8/8 PASS); not run on
  real WSL/Docker yet; SIGKILL/power-loss residual risk; sampling is not a
  kernel cap; reserves bounded by sample interval.
- Baseline containerd/Docker separation: designed, **NOT VERIFIED** on real
  runtime; baseline containerd/data untouched in T3a.
- Windows gate, Docker/Podman A/B/C, production certification, T4/T5/R8b/R9:
  **NOT VERIFIED / NOT STARTED**. Issue #18 remains OPEN.
