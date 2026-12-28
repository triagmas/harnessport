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
>
> **Closure #1 (PR #21 review 8139982957, 2026-12-28):** the F:-only tooling
> and this plan were revised to close P1-01/P1-02/P1-03/P2: bounded async
> evidence/heartbeat and guaranteed child cleanup; one end-to-end guard with an
> immutable baseline, continuous monitoring through stop/rollback, guest
> free/usage metrics and separate logical/allocated VHDX tracking; concrete
> `t3_supervisor.py` + `t3_stage_runner.py` + `t3_hooks.py` orchestration with
> PID+starttime+cmdline+unit/scope ownership validation and fail-closed
> rollback; and consistent phase/LOG_DIR/baseline wording below. 30/30
> synthetic F:-only tests pass; no real WSL/Docker run occurred.
>
> **Closure #2 (PR #21 review 8142232832, 2026-12-28):** addressed P1-02a
> (continuous host/VHDX/artifact sampling through cleanup after threshold or
> guest loss, explicit degraded/unknown channel records), P1-02b (validated
> one-shot bounded R5 terminal transition verifying actual stopped state,
> separate from R2, plus read-only probe and synthetic full
> supervisor→watchdog→runner→hooks R5 cycle), and P1-03a (pinned daemon/endpoint
> and full IDs, run-bound stop record, preserve-failure/uncertain-ownership
> deletion inhibition, verified removed/never-created states, separate test
> path deletion, truthful fatal cleanup status and supervisor cleanup
> verification). 57/57 synthetic F:-only tests pass; no real WSL/Docker/Podman
> run occurred and no product source was changed.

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
  `t3-docker-YYYY-MM-DD-NN`), new run root `RUN_DIR` on F: with nested new
  `GUARD_DIR=RUN_DIR/guard` as the watchdog `--log-dir` (historical name
  `LOG_DIR` is not reused), and new test-owned paths; never overwrite
  attempt-1 logs or reuse a non-zero run/guard directory. `RUN_DIR` is created
  by `t3_supervisor.py`; `GUARD_DIR` must not pre-exist when the watchdog starts.
- `T3_ENV_ID`/`T3_DAEMON_ID`: discovered at run time from the copied binary and
  test-owned daemon; recorded before use.
- Resource/disk limits remain: container CPU 0.5 core, RAM 512 MiB, PIDs 64,
  network none, read-only rootfs, non-root 65532:65532, `/tmp` tmpfs 64 MiB
  noexec/nosuid/nodev, `/workspace` RO and `/data` RW under test-owned dirs,
  verification-to-stop deadline 120 s.
- Host/distro budgets under the **single end-to-end guard** (Closure #1):
  F: free hard floor 4 GiB + reserve 512 MiB; artifact hard max 4 GiB + reserve
  256 MiB; VHDX growth hard max 512 MiB + reserve 64 MiB; VHDX absolute size
  measured and recorded (optional absolute cap if approved); VHDX **logical**
  `st_size` and **allocated** `st_blocks*512` tracked/capped separately; guest
  free floor ≥2 GiB before runtime start and ≥1 GiB throughout with reserve
  256 MiB; guest run-owned growth max 512 MiB + reserve 64 MiB; sampling
  interval 250 ms (maximum allowed 1000 ms).
- **Bounded guest restart transition (R2):** because R2 must run a targeted
  `--terminate r8a-runtime` / restart, the R2 runner stage declares a single new
  `guest_restart_marker` before termination and the watchdog runs with
  `--guest-restart-marker`, `--guest-restart-timeout-ms` (default 60,000 ms)
  and `--guest-restart-max-count` (default 1). Within that declared window the
  probe must keep writing fresh ready=false snapshots; host free/artifact/VHDX
  monitoring stays active and the original budget baseline is **never reset**,
  so a host breach still aborts and cumulative guest growth after
  ready→stopped→ready is measured against the first ready baseline. Returning
  ready=true after an observed stopped sample ends the window only if the
  deadline has not passed (deadline is enforced before accepting recovery, so
  late ready still fails closed); timeout, invalid/missing marker, excess
  restarts, stale metrics, or ready=false after completion (without a new
  declared transition) fail closed. This is separate from the final
  distro-termination stop marker in §5.3/§6.
- **Enforceability caveat:** polling at 250 ms/1 s is a backstop, not proof of
  a hard cap. Reserves are headroom for bounded stop/rollback, not a guarantee.
  Any stage with a true hard limit must have an enforceable quota where
  available or reserved headroom backed by a known write bound; otherwise the
  stage must not run and is marked NOT ENFORCED/BLOCKED (§6, §8).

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

1. **Verify identity + expected baseline before replacing:** require
   `WSL_DISTRO_NAME=r8a-runtime`, a non-symlink regular `/etc/wsl.conf`,
   `lstat` size/mode/uid/gid/mtime, exact bytes, and SHA-256 recorded. In
   attempt 1 the file contained only `[boot] systemd=true`; the expected
   baseline literal is `[boot]\nsystemd=true\n` (20 bytes, SHA-256
   `ca76852426d685301ce8b4461d2bc40d1901c93aea8c0b4b684707c94e4cf507`).
   If current bytes/hash differ, **STOP** (unexpected baseline) rather than
   overwrite; no other `/etc/wsl.conf` keys are authorized.
2. **Backup first (F: and inside distro):** copy exact verified bytes via stdin
   to new paths `RUN_DIR/wsl.conf.orig` and
   `/var/lib/harnessport/t3a/wsl.conf.orig` (both must be absent; regular files,
   mode 0600, root-owned; never overwrite). Verify each backup's SHA-256, size
   and metadata equal the recorded current file; abort on any difference or
   if `wsl.exe -l -v` does not show `r8a-runtime` Stopped (other distros must
   not be changed by this step).
3. **Atomic write only the target file:** re-check target still matches the
   verified baseline hash and is not a symlink; create a temporary regular file
   in `/etc`, exact candidate content, `chmod 0644`, fsync, atomic rename over
   `/etc/wsl.conf`; verify target lstat (regular, not link, mode 0644) and
   SHA-256/content equal candidate. Do not touch `/etc/fstab` or any other file.
4. **Targeted restart only:** `WSL_EXE --terminate r8a-runtime`; verify
   `wsl.exe -l -v` shows only `r8a-runtime` transitioned and other distros
   were not terminated/changed. Start only `r8a-runtime` as root for read-only
   verification. Never use `wsl --shutdown` or change `.wslconfig`. Under the
   guard, this step is executed inside the R2 runner stage carrying
   `guest_restart_marker` (declared before termination); the probe must write
   fresh ready=false while stopped and fresh ready=true once restarted, with
   host monitoring active and the budget baseline unchanged (§2, §6). The
   stage must wait for post-restart verification/readiness before succeeding.
5. **Mandatory post-restart verification (all recorded to F: RUN_DIR):**
   - **Systemd:** PID 1 `systemd`; `systemctl is-system-running` healthy;
     `containerd.service` baseline active/enabled; Docker/Podman
     service/socket inactive/disabled as baseline. The baseline containerd
     PID/starttime/cgroup **must be snapshotted again after this restart**
     (PID changes are expected); do not compare PIDs across the restart.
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
6. **Go/no-go gate:** local `r8a-runtime` settings are locally sufficient
   **only if every check above passes** (in particular WSLg and `/mnt/wsl`
   shared mounts/sockets are gone or the owner explicitly approves a revised
   isolation boundary; this plan does not weaken the strict gate). If WSLg or
   shared mounts/sockets remain, `/etc/wsl.conf` alone cannot satisfy isolation:
   **STOP — local-only remediation FAIL/BLOCKED; do not unmount host-shared
   infrastructure, do not change global `.wslconfig`, do not weaken preflight;
   propose the separate F: VM alternative (§4) for owner review.**
7. **Reversible rollback of this change:** restore exact original bytes from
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
- Run the same T3 API/sandbox verification under the same single-guard
  supervisor/watchdog monitoring the VM disk VHDX on F: and F: artifact/free
  space, with the same stop/rollback ownership/order hooks (stop guest test
  processes, preserve evidence, stop/delete only owned VM after approval),
  guest probe and budgets.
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

### 5.1 Baseline snapshot (read-only, after targeted restart, before test mutation)

The authoritative baseline snapshot is taken **after** the §3.2 targeted
restart (the pre-restart attempt-1 snapshot is historical only): containerd
PID/starttime/cgroup change across restart, so PID identity is never compared
across it. Record in F: `RUN_DIR/baseline-runtime.txt`:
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
  `/var/lib/harnessport/t3/bin` (reused binary mode 0555, copied from the
  guard-verified `RUN_DIR/harnessportd` inside the guarded stage; no rebuild);
- runtime/sockets: `/run/harnessport-t3/containerd.sock`,
  `/run/harnessport-t3/docker.sock`, `/run/harnessport-t3/containerd-state`,
  `/run/harnessport-t3/docker-exec`, PID files
  `/run/harnessport-t3/containerd.pid`, `/run/harnessport-t3/dockerd.pid`;
- workspace: `/var/lib/harnessport/t3-workspace/readonly` (root 0755),
  `/var/lib/harnessport/t3-workspace/writable` (65532:65532 0750).

**Effective-config and environment validation before startup (mandatory):**
- Run test-owned processes with a minimal explicit environment (e.g. `env -i`
  plus only `PATH`, run-owned `HOME`/`DOCKER_CONFIG`, `LANG=C`, `TZ=UTC`). Do
  not inherit unsanitized `DOCKER_*`, `CONTAINERD_*`, proxy or config-path
  overrides; reject rather than silently accepting conflicting inherited env.
- Generate/parse the effective run-owned containerd config (do not edit
  `/etc/containerd/config.toml`): every `root`, `state`, socket/address and
  plugin root/socket path must resolve under `/var/lib/harnessport/t3` or
  `/run/harnessport-t3`; reject any `/var/lib/containerd`, `/run/containerd`,
  `/var/lib/docker`, `/var/run/docker.sock`, system plugin directory/socket or
  external listener before daemon start. Record the effective config digest.
- Validate the dockerd argv/environment and effective API/data/exec roots;
  only `/run/harnessport-t3/docker.sock` may be exposed (root-only Unix socket),
  no TCP/external listener, no baseline paths. After start verify `ss -ltnup`
  and `ss -lx` show no unexpected listeners/sockets and `docker info` roots are
  run-owned.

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

Implemented by `tools/r8a-t3-watchdog/t3_hooks.py` (stop + rollback), wired as
the watchdog hooks and supervisor emergency fallback. Exact fixed order:

1. **stop hook (watchdog first hook):** verify exact ownership (manifest
   `r8a-t3-ownership/v2`: `{run_id, daemon:{id,endpoint},
   container:{id,image_id,labels}}` with full 64-hex container ID,
   `sha256:<64-hex>` image ID and run-owned `unix:///` endpoint; read-only
   verification output must match those pins exactly and state
   `present/removed/never_created`; labels include `harnessport.owner=core`,
   `harnessport.sandbox=<run_id>`) and run only bounded freeze/stop API
   mutations on a verified present container. Optionally stop locally owned
   workload processes after PID + `/proc` starttime + `run_marker` in cmdline
   (+ optional unit/scope) checks. It never deletes containers/images or stops
   daemons. A failed/uncertain stop is reported and does not get bypassed.
2. **rollback hook, phase preserve_evidence:** capture sanitized logs/evidence
   to F: before any deletion or termination.
3. **rollback phase ownership/stop confirmation:** require verified ownership
   and run-bound `stop-status.json` (`schema r8a-t3-stop-status/v1`, hook stop,
   matching run_id, success/stop_confirmed) before any destructive cleanup.
4. **rollback phase owned cleanup (daemon alive):** resolve/stop/remove exactly
   the owned test container and pinned image (only if absent at baseline) using
   the test-owned socket and exact IDs; no prune/prefix/wildcard. Failed
   evidence preservation, unconfirmed stop, wrong daemon, partial ID or
   ambiguous ownership **inhibit all deletion** (container/image and test
   paths); non-destructive safe stop/termination still runs, residuals are
   recorded. Verified `removed`/`never_created` state explicitly skips repeat
   deletion (not ambiguity). Test path deletion is a **separate**
   `test_path_cleanup` fixed structured operation phase (step 5a), never part
   of terminate, and also requires stop confirmation.
5. **rollback phase ordered test daemons:** stop test-owned `harnessportd`,
   then test-owned dockerd (`dockerd.pid`), then test-owned containerd
   (`containerd.pid`); verify PID + starttime + cmdline/run marker (+ cgroup
   unit/scope where provided) before each signal, SIGTERM then bounded SIGKILL,
   verify gone. Mismatch/uncertainty skips that stage and records residual.
5a. **rollback phase test path cleanup (fixed operation; after test daemons):**
   runs only when preserve evidence succeeded, ownership is verified, the stop
   record is run-bound confirmed, owned container/image cleanup succeeded, and
   all ordered test-daemon stages are confirmed stopped. It is **not** an
   arbitrary command/argv phase: the hook executes a built-in fixed filesystem
   operation over the exact current-run path set
   `{/var/lib/harnessport/t3, /var/lib/harnessport/t3-workspace,
   /run/harnessport-t3}` (config `test_path_cleanup: {"root": ..., "paths":
   [exact three]}`, unknown keys/extra commands, wildcard/glob, relative paths,
   parent traversal, duplicates or any other target are rejected before any
   action). `root` is `/` when the hook executes inside the test-owned guest
   for real T3; synthetic/mock tests use an existing real non-symlink sandbox
   directory under `--f-root` and never touch guest/host paths. The operation
   walks each path component with `O_NOFOLLOW`/directory fds, `lstat`s every
   entry, refuses any symlink component or symlink entry (fail closed, no
   traversal, outside targets untouched; residual/nonzero) and never runs an
   external command for path deletion. It also refuses any mount crossing:
   before deleting anything it strictly validates `/proc/self/mountinfo`
   (required fields, numeric IDs/major:minor, absolute root/mountpoint,
   options, `-` separator, exactly three post-separator fields, valid octal
   escapes; any truncated/malformed record aborts the whole operation), then
   aborts the whole operation if any mount point is at or beneath any target,
   and every directory fd opened during traversal must have an fdinfo `mnt_id`
   equal to the root mount id (fail closed if mountinfo/fdinfo is
   unavailable); the
   guest setup must still guarantee no mounts at/beneath these targets, with
   this check as runtime enforcement. If any precondition or daemon stage is
   unconfirmed, the phase is skipped and a residual is recorded.
6. **rollback phase termination last:** write the validated one-shot
   `r8a-t3-guest-terminal/v1` marker (run-bound, phase
   `final_distro_termination`; separate from R2, only for this final step),
   verify baseline containerd (post-restart PID/starttime/unit)
   active+enabled, `/var/lib/docker/engine-id` hash/inventory unchanged,
   `/var/lib/containers` untouched, Docker/Podman units inactive/disabled, no
   `/var/run/docker.sock`/test TCP listener, then terminate `r8a-runtime` last
   (restore `/etc/wsl.conf` first only on approved rollback of isolation, exact
   verified bytes/hash) and verify Stopped + baseline data preserved. The
   watchdog accepts terminal ready=false only with fresh explicit
   `distro_state=stopped` inside the bounded deadline; probe loss/errors are
   not stopped. Residuals make the hook exit nonzero; never restart or retry
   blindly. Test-owned path deletion is performed only in the fixed-operation
   phase 5a after ordered test-daemon stages and before this final terminate;
   it is skipped when stop or daemon stages are unconfirmed, and the terminate
   phase itself contains no test-path deletion. A concurrent `hook.lock` makes
   the second pass fail closed.

## 6. F:-only guard, outer supervisor and hooks (Closure #1 implementation)

Tools in `tools/r8a-t3-watchdog/` (F:-only; README has full contracts):
- `f_only_watchdog.py`: external guard for **one** bounded child. No
  WSL/Docker/Podman/registry call. Asynchronous bounded evidence writer/queue,
  bounded JSON writes, independent heartbeat thread; sampler stays active
  through child stop and both hooks. Host free/artifact/VHDX budgets with one
  immutable preflight baseline; VHDX logical and allocated bytes tracked
  separately; guest free/run growth from fresh `--guest-metrics-file` under
  `--require-guest-metrics`; missing/stale/ready loss fails closed. A bounded
  `--guest-restart-marker`/`--guest-restart-timeout-ms`/`--guest-restart-max-count`
  transition allows fresh ready=false only during the approved R2 targeted
  restart, keeping host/VHDX/artifact monitoring active and preserving the
  original budget baseline; deadline is enforced before accepting recovery,
  and timeout/invalid/missing marker/extra restarts or ready=false after
  completion fail closed. The separate `--guest-stop-marker` (with `--run-id`
  and `--guest-stop-timeout-ms`) covers only the bounded one-shot R5 terminal
  transition: marker schema/run/phase validation, pre-existing/early-during-R2/
  invalid/missing/changed marker rejection, explicit fresh
  `distro_state=stopped` required, timeout/lost-probe/unverified/ready-after-
  stopped fail closed; normal child exit 0 with the marker requires
  `verified_stopped` and an explicit stopped final sample. Stop and
  rollback hooks are shell-free bounded argv arrays; exceptions/timeouts in
  hooks or evidence cannot bypass child-tree cleanup. Pre-Popen cancellation
  prevents spawn. Child subreaper detects escaped/reparented stage work; a
  launcher exit 0 with leftover work is not success. Monitoring continues
  through stop/rollback after threshold or guest/channel loss: host/VHDX/
  artifact samples keep running, lost channels are recorded explicitly as
  degraded/unknown (`degraded_channels`, null fields), cleanup samples and
  `cleanup_sample_count` plus `cleanup_breaches`/`cleanup_hardest_breach` and
  `cleanup_monitor_error` are recorded; no clean final sample can hide a
  transient spike. Fatal cleanup exceptions produce failed stop/rollback
  records and `cleanup_verified=false` (never claimed complete).
- `t3_supervisor.py`: outer F:-only runner and independent heartbeat monitor.
  Creates a **new** `RUN_DIR` and nested new `GUARD_DIR` (never reuses a
  pre-existing LOG_DIR; `--log-dir` is `GUARD_DIR`, while `--artifact` is the
  run root containing binary copy/stations). Starts the guest probe loop
  (fresh ready/not-ready snapshot under RUN_DIR), launches **one** watchdog
  wrapping `t3_stage_runner.py` for the entire run (binary copy, isolation,
  runtime start, API cycle, between-stage work, stop/rollback), and monitors
  `GUARD_DIR/heartbeat.json` independently. On heartbeat loss/hang or watchdog
  exit 14/15/missing/mismatched summary **or unverified cleanup (including a
  matching exit=2 summary where `cleanup_verified` is not true / stop or
  rollback is not verified success)**, it stops only its watchdog group and
  PID+starttime-validated heartbeat child, invokes bounded emergency
  stop→rollback hooks once, reports residuals and never restarts. Exit 16. The
  supervisor config requires `guest_probe.read_only: true`; the probe must never
  boot a stopped distro and probe errors/timeouts never carry `distro_state`.
- `t3_stage_runner.py`: guard child executing ordered stage argv arrays without
  a shell, per-stage timeouts, stage logs/results under RUN_DIR. Supports
  optional per-stage `guest_restart_marker` (new F: path): writes the atomic
  `r8a-t3-guest-restart/v1` declaration before the R2 restart stage runs and
  never resets the watchdog baseline; the stage must verify post-restart
  readiness before success. Enables child subreaper; detached/escaped stage
  descendants are stopped and make exit nonzero (so watchdog sees child
  failure and runs hooks).
- `t3_hooks.py`: concrete `stop`/`rollback` hooks implementing §5.3.
  Ownership: manifest v2 pinned daemon ID/endpoint, full 64-hex container ID,
  full image ID and labels + verification output exact match and explicit
  `container_state`; local processes require PID + `/proc/PID/stat` starttime +
  `run_marker` in cmdline + optional cgroup unit/scope; baseline/unrelated
  processes are never signalled. Destructive cleanup (container/image and the
  separate fixed test-path operation) requires preserved evidence, validated
  run-bound stop confirmation, verified ownership and
  present/removed/never-created state; otherwise deletion is skipped with
  recorded residuals and safe stop/terminate still runs. Test-path deletion is
  a built-in fixed operation over the exact three current-run paths with
  O_NOFOLLOW/lstat symlink refusal, mountinfo/fd mount-id crossing refusal,
  and no external argv; tests use an F: sandbox root and synthetic mountinfo
  (live mount creation not performed), real T3 uses guest root `/`. Hook lock
  serializes passes. Other
  actions are bounded shell-free argv arrays.

Invocation (future separate approval only): the supervisor config
(`schema r8a-t3-supervisor/v1`) is a run-owned F: JSON built from this plan's
`RUN_ID`, `RUN_DIR=/mnt/f/_tmp/<RUN_ID>` (new), `GUARD_DIR=RUN_DIR/guard` (new),
VHDX `/mnt/f/WSL/r8a-runtime/ext4.vhdx`, artifact `RUN_DIR`, guest probe argv,
watchdog argv (limits/guest/restart-marker/stop-marker values above), and
hook/emergency argv pointing at `t3_hooks.py` + the hook config. The hook config
(`schema r8a-t3-hooks/v1`) carries the v2 ownership manifest, verification
command, API stop commands, preserve/cleanup/stage/terminate argv arrays, the
structured fixed `test_path_cleanup` object (`root` + exact `paths`; no
external command) and `guest_stop_marker=RUN_DIR/guest-terminated.marker`
(one-shot validated final termination only; separate from R2).
The stage config (`schema r8a-t3-stages/v1`) lists R1-R5 stages and sets
`guest_restart_marker=RUN_DIR/guest-restart.marker` only on the R2 restart
stage; no per-stage guard/baseline is created. All command argv targets and paths are validated under F: by these
tools; real T3 config is dry-run reviewed before approval. `LOG_DIR` is not
created before the guard; the runner creates artifacts inside the already
monitored `RUN_DIR` after the single baseline is captured.

**Enforceability policy:** the reserve triggers emergency stop before hard
limits (host free < floor+512 MiB, artifact > 4 GiB−256 MiB, VHDX growth >
512 MiB−64 MiB, guest free < 1 GiB+256 MiB, guest growth > 512 MiB−64 MiB;
hard breaches also abort). Because polling/stop is not a hard quota, each
write-heavy stage must declare a known write bound or use an enforceable quota
(e.g., qgroup/loop/cgroup storage quota where the approved environment
supports it); if the bound/quota cannot be established, the stage is not
started (NOT ENFORCED/BLOCKED), and the report must not claim floor/cap
compliance as proved by polling alone. A SIGKILL/power loss of the supervisor
itself cannot run hooks; the outer supervisor reduces (not eliminates) this
residual risk, which is explicitly reported.

## 7. Revised T3 runbook phases (future approval only; unambiguous labels)

Phase labels below are runbook labels and do not rename roadmap phases R8a/R8b
(or roadmap T4/T5). All phases R1-R5 execute inside the **single** guard
(`t3_supervisor.py` → one `f_only_watchdog.py` → `t3_stage_runner.py`); R5
cleanup hooks are also the watchdog/supervisor rollback path.

- **R0 Approval gate (blocking):** owner separately approves exact isolation
  change, post-restart baseline snapshot, test-owned runtime plan, run-owned
  supervisor/hook/stage configs and argv, new `RUN_ID`, new `RUN_DIR` and
  nested `GUARD_DIR`, and T3 rerun (all R1-R5 artifacts under RUN_DIR). Missing/ambiguous approval =
  NOT STARTED/BLOCKED.
- **R1 Guarded provenance/run-root (stage inside one guard):** supervisor
  creates new `RUN_DIR` + `RUN_DIR/supervisor`; heartbeat/guest probe start;
  runner stage records main HEAD/status/worktrees/stash, docs-only delta from
  `BUILD_SHA`, worktree HEAD/tree/clean/binary SHA (§2), read-only VHDX check
  (baseline size 2,327,838,720 B, mtime, F: free ≥ floor+reserve), copies
  reused binary into `RUN_DIR/harnessportd` and verifies SHA; **no cargo
  rebuild**. These artifacts are inside the already monitored `RUN_DIR`; the
  baseline is the guard's single preflight baseline, never reset per stage.
  `RUN_DIR`/`GUARD_DIR` are new (GUARD_DIR does not pre-exist when the
  watchdog starts); attempt-1 LOG_DIR is untouched.
- **R2 Guarded isolation remediation + verification:** execute §3 in a runner
  stage; record all checks; go/no-go gate. The targeted `--terminate`/restart
  is the declared bounded guest-restart transition: the R2 stage carries
  `guest_restart_marker` (written before termination), the R2 stage waits for
  post-restart readiness/verification, the probe writes fresh ready=false then
  ready=true, host/VHDX/artifact monitoring stays active, and the budget
  baseline is never reset. A timeout, invalid/missing marker, extra restart,
  stale metrics, or ready=false outside the window/count fails closed (exit
  11). Fail => rollback §5.3 via hooks and stop; if WSLg/shared mounts remain
  => local remediation BLOCKED, present §4 VM proposal, no weakening.
- **R3 Guarded baseline/runtime startup:** snapshot baseline §5.1 **after**
  targeted restart; validate effective run-owned config/env/paths (§5.2);
  create run-owned dirs; start test-owned containerd+dockerd and verify §5.2;
  no system docker service, no baseline data changes.
- **R4 Guarded API/sandbox verification (roadmap R8a):** retain all accepted
  Rev 1 checks (daemon identity, pinned image inspect/pull, doctor/env ID,
  limited test-mode harnessportd on loopback 127.0.0.1:41801, one owned sandbox
  create/approve/start/verify/stop/remove within 120 s, negative socket
  refusal, cgroup/mount/cap checks, redacted logs/token handling); adapt only
  endpoint/data/config paths per §5. These are roadmap R8a checks, not roadmap
  T4/T5.
- **R5 Guarded ordered rollback/teardown:** execute §5.3 through
  `t3_hooks.py stop` then `t3_hooks.py rollback` (watchdog hooks and supervisor
  emergency fallback): preserve evidence, verify pinned ownership and run-bound
  stop confirmation, clean owned container/image while daemon alive, delete
  test-owned paths in the separate gated phase, stop test-owned daemons in
  order, write the validated one-shot guest-stop marker, terminate
  `r8a-runtime` last (restore `/etc/wsl.conf` only on approved isolation
  rollback, exact verified bytes/hash). R5 normal completion uses the guarded
  one-shot terminal transition: R2 is ready→stopped→ready, R5 is
  ready→stopped (explicit `distro_state=stopped`); child exit 0 with the marker
  is accepted only if terminal state is verified stopped and host monitoring
  stays active. On any abort or uncertain preconditions, no unsafe deletion;
  residuals reported. Success normal path may run R5 cleanup as the final
  guarded stage; the same hooks are used for abort (hooks not skipped on
  watchdog failure). Hook failure yields exit 14/15; supervisor emergency
  yields 16 and never restarts.
- **R6 Report/stop:** PASS only for one real bounded Docker owned-sandbox run
  if every check/evidence/rollback passes; otherwise FAIL/BLOCKED with first
  failed assertion and rollback outcome. Always label TEST MODE / NOT
  CERTIFICATION. Do not merge/deploy/close Issue #18/start next phase; stop
  awaiting separate owner decisions.

## 8. Remaining risks / status

- Attempt 1 T3: FAIL/BLOCKED at isolation preflight; API/container cycle NOT RUN.
- Closure #1 (PR #21 review 8139982957): tools/plan revised; **36/36 synthetic
  F:-only tests pass** (original 8 + 28 regressions, log
  `docs/reviews/2026-12-28-r8a-t3a-closure1-tests.txt`); no real WSL/Docker/
  Podman/registry action performed. The R2 restart transition is explicitly
  bounded and tested ready→stopped→ready under one guard with host monitoring
  active and baseline preserved; late readiness after the deadline is tested
  to fail closed (deadline checked before recovery). Pending owner re-review;
  PR #21 not merged.
- Closure #2 (PR #21 review 8142232832): P1-02a/P1-02b/P1-03a targeted
  closures implemented and covered by 57/57 synthetic tests (original 8 +
  28 Closure #1 + 21 Closure #2, log
  `docs/reviews/2026-12-28-r8a-t3a-closure2-tests.txt`); no product source,
  architecture expansion, real WSL/Docker/Podman/registry action, or merge was
  performed. Pending owner re-review of PR #21 at the new head; real runtime
  remains NOT VERIFIED.
- Isolation after `/etc/wsl.conf` change: **NOT VERIFIED** (WSL not run in T3a);
  WSLg/shared `/mnt/wsl` may remain, forcing VM alternative. Baseline
  containerd PID changes across the targeted restart; snapshot authority is
  post-restart (§5.1).
- Reused binary provenance: verified by exact SHA/tree/hash/copy; no rebuild
  performed; preflight must re-check; binary lacks embedded build SHA string.
- Watchdog/supervisor/hooks: implemented and synthetically tested on F: mocks;
  **not run on real WSL/Docker/VHDX**. SIGKILL/power loss of the supervisor
  still cannot execute fallback. **Polling is a backstop, not a kernel quota or
  proof of floor/cap compliance:** sampling/reserve headroom cannot prevent
  between-sample overshoot; hard limits require enforceable quota or reserved
  headroom with known write bound, otherwise stage NOT ENFORCED/BLOCKED.
  Guest probe readiness/value quality depends on the approved probe command and
  freshness bound. After the guest first reports ready, ready=false is accepted
  only inside the declared bounded R2 restart transition (host monitoring
  active, original baseline preserved; timeout/count enforced) or inside the
  validated bounded R5 terminal transition with explicit fresh
  `distro_state=stopped` (probe loss/errors are not stopped); any unannounced
  ready loss or unverified termination fails closed. Terminate/stop phases
  never delete test paths; deletion is separate and requires confirmed stop.
- Baseline containerd/Docker separation: designed, **NOT VERIFIED** on real
  runtime; baseline containerd/data untouched in T3a. Effective config/paths/
  listeners and sanitized env must be validated at run time; any baseline path/
  listener or drift aborts. The fixed test-path cleanup was verified with
  synthetic mountinfo (strict schema validation, refuses mounts at/beneath
  targets and unavailable/malformed/truncated mountinfo); an actual live-mount
  crossing in WSL was not created/run and
  remains NOT VERIFIED. The approved real run must also verify the guest setup
  has no mounts at/beneath the test-owned target paths before cleanup.
- Windows gate, Docker/Podman A/B/C, production certification, roadmap
  T4/T5/R8b/R9: **NOT VERIFIED / NOT STARTED**. Issue #18 remains OPEN.
