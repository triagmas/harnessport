# R8a T3 — Real Docker Runtime Run in `r8a-runtime` (Final Approval-Gated Runbook)

> **REVISION NOTE (2026-12-28, T3a preparation):** attempt 1 failed mandatory
> isolation preflight and lacked continuous disk-budget monitoring. Execution is
> **HOLD**; this Rev 1 file is retained for history and its original requirements.
> The superseding prepared plan is
> [2026-12-28-r8a-t3-docker-runtime-rev2.md](2026-12-28-r8a-t3-docker-runtime-rev2.md).
> Preserved attempt-1 evidence: `docs/reviews/2026-12-28-r8a-t3-attempt1/`.


> **Status: PROPOSED / HOLD EXECUTION — NOT AUTHORIZED / NOT STARTED.**
> Do not run any command against `r8a-runtime`, Docker, Podman, `wsl.exe`,
> `cargo build`, or registry/pull until the owner gives a separate explicit T3
> authorization naming the exact inputs in this plan. This edition addresses
> review comment 8020464136 (PR #20 post-merge acceptance). T4–T5, R8b/R9,
> production certification, native A/B/C and the Windows gate are out of scope.

**Goal:** Prove one real, isolated, resource- and disk-bounded owned-sandbox
Docker run through the merged shipped HTTP API in the disposable WSL2 distro
`r8a-runtime`, then roll back in the required order so only test-owned
resources are removed and the distro returns to stopped state.

**Architecture:** Build exactly squash merge `2e04a62` from a clean detached
worktree on F: (without resetting the main checkout, whose master already has
docs-only commits). Start `r8a-runtime`, complete mandatory isolation and disk
preflight **before** starting `docker.service`, then run `harnessportd` on
loopback inside the distro with limited `runtime_test_mode`. Create one owned
sandbox using the literal Debian digest below, with read-only rootfs,
`--network none`, `--cap-drop ALL`, `no-new-privileges`, non-root UID/GID,
CPU/RAM/PID limits, tmpfs `/tmp` with `noexec,nosuid,nodev`, and only two
explicit test-owned workspace bind mounts. Complete all verification before
the explicit API stop deadline; never retry a failed or ambiguous mutation.

**Tech Stack:** Linux/WSL2 (Ubuntu 24.04, Docker 29.1.3, rootful `dockerd`
inside disposable distro), Rust `harnessportd` from exact merge SHA, official
Debian `bookworm-slim` linux/amd64 image pinned by digest, F:-only logs.

**Spec:** `docs/R8A_CONTAINERS.md`, `docs/R8A_API.md`,
`docs/reviews/2026-12-23-r8a-t2-evidence.md`, Issue #18 and review comment
[8020464136](https://github.com/triagmas/harnessport/issues/18#issuecomment-8020464136).
Merged code SHA: `2e5976f854dd5c6e56597141869fe9fd222f21a9`; squash merge:
`2e04a626d5c6b37a19ff21b67da1fa27cf1fbaf1`; plan baseline master docs SHA:
`4c4059986e64ff1531a6c1936d8ffecce6a09afc`; final T2 review #4 ACCEPTED.
This is **TEST MODE / NOT CERTIFICATION**.

## Exact inputs (all required; no silent substitution)

- `BUILD_SHA = 2e04a626d5c6b37a19ff21b67da1fa27cf1fbaf1` (exact squash merge
  of reviewed PR #20 HEAD `62ec64e4b2a8b52eb6745584d6dc8870a6a40213`; reviewed
  code `2e5976f854dd5c6e56597141869fe9fd222f21a9`).
- `DOCS_HEAD_AT_RUN`: actual `git rev-parse HEAD` of main `master` recorded at
  run start; later docs-only commits on master must leave the code tree equal
  to `BUILD_SHA` by explicit diff check; main checkout is never reset/stashed.
- `RUN_ID = t3-docker-2026-12-24-01`; unique labels
  `harnessport.owner=core` and `harnessport.sandbox=t3-docker-2026-12-24-01`.
- `LOG_DIR = /mnt/f/_tmp/r8a-t3-docker-2026-12-24-01/` (must not exist before
  creation; all artifacts/logs on F:, preserved after the run).
- `BUILD_WORKTREE =
  /mnt/f/_Project/DSH WSL/.dsh-worktrees/worktree/impl/r8a-t3-build-2e04a62`
  (new, clean, detached at `BUILD_SHA`; do not modify/reset main or any
  pre-existing worktree; preserve this new worktree too unless owner later
  approves its removal).
- `T3_IMAGE_REF =
  docker.io/library/debian@sha256:8fc23199a66929a35c183c2592c022cd5a99f07fd512fc0e1b9cee4b7329fe2c`
  (official `library/debian:bookworm-slim` OCI index for platform
  `linux/amd64`; index digest equals pinned reference).
- `T3_AMD64_MANIFEST_DIGEST =
  sha256:89752e4ca018819124905ecbc6990f385c0e2aab3b7cf7ccb104d7ad3fc5ab5b`
  (OCI manifest, one layer, compressed layer total `28,253,783` bytes;
  `linux/amd64` only). `T3_IMAGE_ID =
  sha256:362aa3ebc3336239c844bb33a137240ce164844f65d8eb37d07be8a4e5618482`
  (image config digest). Metadata source: read-only Docker Hub registry
  metadata query at `2026-12-24T04:34:26Z` authorized separately; public
  snapshots saved on F: in
  `/mnt/f/_tmp/r8a-t3-plan-metadata-20261224/` (`debian-bookworm-slim-index.json`,
  `debian-bookworm-slim-amd64.json`, `metadata-summary.txt`). **No pull was
  performed.** A pull is allowed only after explicit T3 approval and only for
  this exact pinned reference; digest/ID/platform/layer mismatch = abort.
- `T3_ENV_ID`: the single actual host Linux environment ID reported by
  `harnessportd doctor --read-only --json` inside the distro (exact
  `env-` + 32 lowercase hex characters). `T3_DAEMON_ID`: exact Docker daemon
  ID observed after approved daemon start. Both recorded in F: logs before use.
- Resource/disk limits: `CPU=500 millis`, `MEMORY=512 MiB`, `PIDS=64`,
  network `none`, `writable_root=false`, `/tmp` tmpfs `rw,noexec,nosuid,nodev,size=64m`,
  mounts `/workspace` read-only and `/data` writable only under
  `/var/lib/harnessport/t3-workspace`; workload command holds for `sleep 300`
  after checks; **verification-to-stop deadline = 120 seconds** from successful
  start response; API request timeout ≤15 seconds.
- `T3_DISTRO_NEW_MAX = 512 MiB`: total new bytes in `r8a-runtime` VHDX growth
  plus image layers, sandbox layer, test dirs. `T3_DISTRO_FREE_FLOOR = 2 GiB`
  before daemon start and `1 GiB` throughout. `T3_HOST_NEW_MAX = 4 GiB`: all
  new F: artifacts for this run (detached build worktree/target + logs).
  `T3_HOST_FREE_FLOOR = 4 GiB` on `/mnt/f` before build and throughout. Abort
  if any floor/budget is crossed.
- Approval must explicitly authorize: (a) creating the detached build worktree
  on F:, building exact `BUILD_SHA`; (b) executing
  `/mnt/c/Windows/System32/wsl.exe` and starting the stopped disposable
  `r8a-runtime` distro as root; (c) starting `docker.service` inside it and
  read-only Docker CLI diagnostics with `--host unix:///var/run/docker.sock`;
  (d) starting `harnessportd` on `127.0.0.1:41801` inside the distro; (e) one
  exact-digest image pull only if absent (network); (f) one
  create/start/verify/stop/remove API cycle for `RUN_ID`; (g) ordered rollback
  including deletion of test-owned container/dirs and exact pinned image only
  if absent at baseline, stopping own daemon/service/socket and terminating
  the distro last. No other C: execution, host modification, install,
  worktree/stash/cache deletion, hook disable or force-push is permitted.

## Mandatory preflight and immediate-stop rules

1. **Preflight before `dockerd`:** verify actual distro/VHDX location on F:,
   no drvfs/9p/Windows mounts (`/mnt/c`, `/mnt/f`, `/mnt/wsl`, `/mnt/wslg`),
   no WSL interop (`WSLInterop`/`WSLInterop-late` absent in binfmt_misc),
   no Docker/Podman/shared sockets or processes, clean baseline services and
   data root, no `/run/WSL`, no unexpected listener, daemon config has no TCP
   host, free space/budgets, test dirs/log dir absent, baseline image/container
   inventory empty. Any failed/ambiguous check aborts **before starting
   `docker.service`**; no automatic repair.
2. **Immediate stop** (no retries) on any of: wrong HEAD/worktree/binary
   provenance or SHA mismatch; main code-tree differs from `BUILD_SHA` when
   relying on it; VHDX path/size anomaly; automount/interop/Windows mount or
   foreign/shared socket/process; unexpected data-root mount/symlink or
   non-empty baseline; free-space/disk-budget violation; service state not
   baseline; daemon version/ID/socket/TCP listener mismatch; image
   digest/ID/platform/layer mismatch or pull size over budget; negative
   socket-mount test does not fail with the exact expected refusal; preflight
   test dirs exist; API auth/health/provider error; approve HTTP status not
   200/state not Running/container ID missing or unexpected; extra
   mounts/caps/network/limits; workload missing any expected marker or
   read-only/tmpfs/cgroup value; 120-second deadline missed; ambiguous or
   failed stop/remove; ownership uncertain; unrelated resource or token in
   logs. Go to ordered rollback, preserve evidence, report **T3 FAIL/BLOCKED**.
3. No package installs/updates; no source edits; no `allow_real_execution`;
   no broad prune; no deletion of pre-existing resources or worktrees; tokens
   never printed/logged/copied into evidence.

## Task 0 — Separate T3 authorization (blocking)

- [ ] Owner explicitly approves the exact inputs above, including literal
      `T3_IMAGE_REF`, build worktree, WSL C: executable exception, network
      pull only if absent, API cycle and rollback deletions limited to
      test-owned resources. Missing/ambiguous approval = stop with
      **T3 NOT STARTED / BLOCKED**; do not start WSL/Docker/build.

## Task 1 — Verify source provenance and build exact merge in detached F: worktree

- [ ] From main `/mnt/f/_Project/DSH WSL`, record read-only:
      `git rev-parse HEAD` (`DOCS_HEAD_AT_RUN`), `git status --short --branch`,
      `git worktree list`, `git stash list`. Confirm pre-existing local
      `.gitignore` modification and `stash@{0}` are present and untouched; do
      not reset/checkout/stash main.
- [ ] Verify code tree of `DOCS_HEAD_AT_RUN` vs `BUILD_SHA` is docs-only:
      `git diff --name-only 2e04a626d5c6b37a19ff21b67da1fa27cf1fbaf1 HEAD`
      must contain only README/ROADMAP/docs files (record exact list). If any
      source/manifest/lock file differs, still build detached `BUILD_SHA` but
      record the difference and abort if `BUILD_SHA` is not an ancestor or
      cannot be verified.
- [ ] Create `LOG_DIR` (require absent first), F: free-space check ≥4 GiB.
- [ ] Create clean detached worktree on F::
      `git worktree add --detach "/mnt/f/_Project/DSH WSL/.dsh-worktrees/worktree/impl/r8a-t3-build-2e04a62" 2e04a626d5c6b37a19ff21b67da1fa27cf1fbaf1`.
      Verify `git -C BUILD_WORKTREE rev-parse HEAD` equals `BUILD_SHA` and
      `git -C BUILD_WORKTREE status --porcelain` is empty.
- [ ] Build only there:
      `cd BUILD_WORKTREE && cargo build --release --locked -p harnessportd`.
      Record binary `sha256sum target/release/harnessportd`, `rustc/cargo
      --version`, build rc, F: new-space usage (`T3_HOST_NEW_MAX=4 GiB`);
      abort on build failure or budget breach. Copy binary to
      `LOG_DIR/harnessportd` as preserved artifact; never build in main.

## Task 2 — Start distro and mandatory isolation/disk preflight before dockerd

- [ ] Host preflight (read-only, F:): verify
      `/mnt/f/WSL/r8a-runtime/ext4.vhdx` exists, real path stays on F:,
      record size/hash? (do not hash multi-GB unless bounded; record size,
      mtime, `stat`); record `wsl.exe -l -v`. Require `r8a-runtime` **Stopped**
      before T3 and no other distro used. Require F: free ≥4 GiB.
- [ ] With approved C: exception start only `r8a-runtime` and enter as root:
      `/mnt/c/Windows/System32/wsl.exe -d r8a-runtime -u root -- sh -lc 'cat /etc/os-release; uname -a; id'`.
      Record output. Do **not** start `docker.service` yet.
- [ ] Mandatory preflight inside distro (all read-only except no writes):
      - `cat /etc/wsl.conf`; `findmnt -rn -o TARGET,FSTYPE,SOURCE,OPTIONS`;
        require no `drvfs`, `9p`, `plan9`, `virtiofs`, and no targets
        `/mnt/c`, `/mnt/f`, `/mnt/wsl`, `/mnt/wslg`; `test ! -e /mnt/c`,
        `test ! -e /mnt/f`.
      - WSL interop: `ls /proc/sys/fs/binfmt_misc` and require no
        `WSLInterop`/`WSLInterop-late`; `test ! -e /run/WSL`; no Windows
        processes visible (`ps -ef`); if interop/automount present, stop
        before dockerd and request separate approved configuration change.
      - Foreign sockets/processes: `test ! -e /var/run/docker.sock &&
        test ! -e /run/docker.sock && test ! -e /run/podman/podman.sock`;
        glob `/run/user/*/podman/podman.sock`, `/run/user/*/docker.sock` must
        be absent; `ss -lx`, `ss -ltnup` recorded; no `dockerd`, `containerd`,
        `podman`, `conmon` processes (`pgrep -af`).
      - Services baseline: `systemctl is-active` and `is-enabled` for
        `docker.service`, `docker.socket`, `podman.service`, `podman.socket`
        must all be `inactive` / `disabled`; record unit fragments and
        `/etc/docker/daemon.json` (must be absent or contain no `hosts` with
        `tcp://`, `ssh://`, `fd://` remote; no TCP host).
      - Data root/disk: `ls -ld /var/lib/docker`, require not a symlink and
        canonical `/var/lib/docker`; `findmnt -T /var/lib/docker -o
        TARGET,FSTYPE,SOURCE,OPTIONS` must be the distro root/ext4 (not
        drvfs/9p/tmpfs) and not a host path; `df -B1 /` available ≥2 GiB;
        record directory inventory; if containers/image/overlay data already
        exists or is ambiguous, abort. Record `/var/lib/containers` untouched.
      - Test paths absent: `test ! -e /var/lib/harnessport/t3`,
        `test ! -e /var/lib/harnessport/t3-workspace`,
        `test ! -e /var/lib/harnessport` or only empty base; `LOG_DIR` absent.
        If any exists, abort (never overwrite/delete).
      - Record VHDX size baseline; abort if host F: budget/free or distro free
        floor fails.
- [ ] Only after all preflight passes, create `/var/lib/harnessport/t3/bin`
      mode 0700 (first T3 write) and copy `LOG_DIR/harnessportd` via stdin to
      `/var/lib/harnessport/t3/bin/harnessportd` mode 0555; verify distro
      binary SHA-256 equals recorded build.

## Task 3 — Start only Docker, pin literal digest, validate config fail-closed

- [ ] Start only `docker.service`:
      `/mnt/c/Windows/System32/wsl.exe -d r8a-runtime -u root -- systemctl start docker.service`.
      Verify active, still `disabled`; `docker.socket` either active or
      trigger-activated, note; no Podman started.
- [ ] Verify daemon identity/isolation read-only:
      `docker --host unix:///var/run/docker.sock info --format '{{.ID}}|{{.ServerVersion}}|{{.DockerRootDir}}|{{.Driver}}|{{.CgroupDriver}}|{{.CgroupVersion}}'`.
      Require `29.1.3`, root `/var/lib/docker`, expected cgroup v2, non-empty
      daemon ID recorded as `T3_DAEMON_ID`; `ss -ltnup` has no 2375/2376/4243
      or unexpected daemon listener; `/var/run/docker.sock` canonical local
      socket; no Podman socket. Confirm baseline `docker ps -a` and
      `docker images` contain no containers/images; abort otherwise.
- [ ] Resolve `T3_ENV_ID` using copied binary:
      `... -u root -- /var/lib/harnessport/t3/bin/harnessportd doctor --read-only --json`
      captured to `LOG_DIR/doctor.json`; select exactly one host entry with
      `host_os=="linux"` and `kind=="host"`, require exact `env-` + 32 lowercase
      hex chars. Ambiguous/none/multiple = abort.
- [ ] Pinned image check:
      `docker --host unix:///var/run/docker.sock image inspect T3_IMAGE_REF --format '{{.Id}}|{{.Os}}|{{.Architecture}}|{{.Size}}|{{json .RepoDigests}}'`.
      If absent, only after the T3 approval run `docker ... pull T3_IMAGE_REF`
      (exact reference; no tag pull); then inspect. Require image ID equals
      `T3_IMAGE_ID`, `Os=linux`, `Architecture=amd64`, `RepoDigests` includes
      the pinned reference, inspect size ≤512 MiB budget; layer/config metadata
      matches snapshots (one layer compressed 28,253,783 bytes). Any mismatch =
      abort; record image ID/size. Verify VHDX growth and disk budgets now.
- [ ] Create only the remaining test-owned dirs/config after the Task 2
      absence check (only `/var/lib/harnessport/t3/bin` was created for the
      binary copy): `/var/lib/harnessport/t3/state` mode 0700; workspace dirs
      `/var/lib/harnessport/t3-workspace/readonly` root 0755 and `.../writable`
      65532:65532 0750. Write `config.json` with `mount_roots`
      `["/var/lib/harnessport/t3-workspace"]`, one profile `sandbox-t3` using
      `T3_IMAGE_REF`, `network:"none"`, `cpu_millis:500`, `memory_mb:512`,
      `pids:64`, `user:"65532:65532"`, `writable_root:false`, mounts
      `[{"source":"/var/lib/harnessport/t3-workspace/readonly","target":"/workspace","read_only":true},{"source":"/var/lib/harnessport/t3-workspace/writable","target":"/data","read_only":false}]`,
      command exactly:
      `["/bin/sh","-c","for c in \"$@\"; do sh -c \"$c\"; done; sleep 300","t3","id; grep -E '^(CapEff|NoNewPrivs):' /proc/self/status","cat /proc/mounts","touch /workspace/x 2>/tmp/we; grep -q 'Read-only file system' /tmp/we && echo WS_RO_OK || echo WS_BAD","touch /etc/x 2>/tmp/re; grep -q 'Read-only file system' /tmp/re && echo ROOT_RO_OK || echo ROOT_BAD","touch /data/x && echo DATA_WR_OK; touch /tmp/t && echo TMP_WR_OK","printf '#!/bin/sh\\necho TMP_EXEC_BAD\\n' > /tmp/t; chmod 0700 /tmp/t; /tmp/t 2>/tmp/te && echo TMP_EXEC_BAD || { grep -q 'Permission denied' /tmp/te && echo TMP_NOEXEC_OK || { cat /tmp/te; echo TMP_EXEC_ERR; }; }","test ! -e /var/run/docker.sock && echo SOCK_ABSENT_OK || echo SOCK_PRESENT_BAD","test ! -e /mnt/f && echo HOSTF_ABSENT_OK || echo HOSTF_PRESENT_BAD","test ! -e /mnt/c && echo HOSTC_ABSENT_OK || echo HOSTC_PRESENT_BAD"]`;
      grants `sandbox.create`, `sandbox.approve`, `sandbox.stop`,
      `sandbox.remove`, `sandbox.mount_write` for `T3_ENV_ID`; test mode
      `{environment_id:T3_ENV_ID, runtime:"docker", endpoint:"unix:///var/run/docker.sock", daemon_id:T3_DAEMON_ID, acknowledge_disposable_environment:true, acknowledge_not_certified:true}`;
      no `allow_real_execution`. Validate all command args non-empty ≤256
      bytes, ≤16 args; no token in config/logs.
- [ ] Fail-closed negative mount test: copy `config.json` to
      `config-neg-socket.json` and **replace the existing `/workspace` mount
      entry's source with `/var/run/docker.sock`** (keep target `/workspace`,
      `read_only:true`; `/data` unchanged). Attempt only config load/start on
      an unused loopback port; require immediate non-zero exit and stderr
      containing exact refusal `запрещённый host path: /var/run/docker.sock`
      (or exact runtime-socket overlap refusal if path canonicalization
      reaches that check). Assert no container created and no API/state
      mutation; do not assert zero inventory reads. If it starts or error
      differs, stop and rollback.

## Task 4 — Start daemon in limited TEST MODE on loopback

- [ ] Start `harnessportd --bind 127.0.0.1:41801 --state
      /var/lib/harnessport/t3/state --r8a-config
      /var/lib/harnessport/t3/config.json` inside distro, logging only to
      `/var/lib/harnessport/t3/daemon.log`; record own PID in
      `/var/lib/harnessport/t3/daemon.pid`; never print token. Build a 0600
      `auth-header` file (`Authorization: Bearer <state/api-token>`) without
      echoing it; curl uses `--header @/var/lib/harnessport/t3/auth-header`.
- [ ] Wait for `GET /v1/health` HTTP 200 (≤15 s/request, bounded total ≤60 s).
      Verify state token file mode 0600, not present in logs/stdout. Check
      `GET /v1/runtime-providers` returns Docker availability for test mode
      and Podman untouched; explicitly record `/v1/runtime-providers` is PATH
      inventory only, **not runtime certification or isolation proof**.

## Task 5 — One real owned sandbox run, verification before stop deadline

- [ ] Record baseline `docker ps -a --format '{{.ID}} {{.Names}} {{.Labels}}'`
      empty and VHDX/disk budgets. `POST /v1/sandboxes` with
      `{"runtime":"docker","environment_id":"T3_ENV_ID","profile_id":"sandbox-t3","request_key":"t3-docker-2026-12-24-01"}`
      → HTTP 200, state Planned, execution mode runtime_test, daemon_id
      `T3_DAEMON_ID`, digest `PLAN_DIGEST`; confirm still no container.
- [ ] `POST /v1/sandboxes/SANDBOX_ID/approve` with
      `{"environment_id":"T3_ENV_ID","plan_digest":"PLAN_DIGEST"}`; timeout
      ≤15 s; require HTTP 200, state Running, one `container_id` recorded.
      Start the 120-second verification deadline immediately. Require only
      this container appears, labels/name match `RUN_ID`, baseline unchanged.
- [ ] Read-only inspect (sanitized fields only, no raw env/secrets):
      image ID equals `T3_IMAGE_ID`; user `65532:65532`; NetworkMode `none`;
      ReadonlyRootfs `true`; NanoCpus `500000000`; Memory `536870912`;
      PidsLimit `64`; Privileged `false`; CapDrop `["ALL"]`; SecurityOpt
      includes `no-new-privileges`; PortBindings empty; PidMode/IpcMode
      default private/non-host; Devices empty; mounts exactly `/workspace`
      (RO) and `/data` (RW) from test-owned paths; no docker/podman socket,
      no `/mnt/f`/`/mnt/c`, no host home/devices. Extra/wrong value = abort.
- [ ] Capture `docker logs CONTAINER_ID` and parse expected output:
      `uid=65532 gid=65532`; `CapEff: 0000000000000000`; `NoNewPrivs: 1`;
      `/proc/mounts` shows `/` mount options `ro` (EROFS distinguished),
      `/workspace` bind `ro`, `/data` bind `rw`, `/tmp` fstype `tmpfs` options
      include `rw,noexec,nosuid,nodev` and size `65536k`; markers exactly
      `WS_RO_OK`, `ROOT_RO_OK` (both must prove `Read-only file system`, not
      permission denied), `DATA_WR_OK`, `TMP_WR_OK`, `TMP_NOEXEC_OK` (exec in
      /tmp fails with Permission denied), `SOCK_ABSENT_OK`, `HOSTF_ABSENT_OK`,
      `HOSTC_ABSENT_OK`; no `*_BAD`/`*_PRESENT_BAD`/`TMP_EXEC_ERR`. Any missing
      marker or permission-vs-EROFS mismatch = abort.
- [ ] Verify actual cgroup limits from container PID/cgroup path: resolve
      `/proc/PID/cgroup` controller path (must be the owned container scope),
      read `memory.max = 536870912`, `pids.max = 64`, `cpu.max` = `50000
      100000` (or semantically equal 0.5 CPU on same controller); record exact
      values/path. Also verify container still alive (`State.Running=true`)
      until explicit stop; no reliance on `sleep` expiration.
- [ ] Within 120 seconds issue explicit stop:
      `POST /v1/sandboxes/SANDBOX_ID/stop` (body environment), capture
      `STOP_DIGEST`; approve with
      `{"environment_id":"T3_ENV_ID","plan_digest":"STOP_DIGEST","action":"stop"}`.
      Require HTTP 200, State stopped, container `State.Status=exited`; record
      deadline elapsed. Then `DELETE /v1/sandboxes/SANDBOX_ID`, approve remove
      with `REMOVE_DIGEST`/`action:"remove"`; require HTTP 200 and
      `docker ps -a` empty plus API record removed/404. No retry on timeout,
      5xx, ambiguous response or wrong state; go directly to ordered rollback.

## Task 6 — Ordered rollback/cleanup (mandatory; success or failure)

Execute strictly in this order; no retries of mutations and no unrelated
deletion. If ownership is uncertain at any step, **fail closed**: do not
remove container/dirs/image, preserve logs, stop only own daemon/service, and
report owner decision needed.

1. [ ] **Stop mutations:** do not retry failed/ambiguous API calls. Record
       exact API responses/timeouts.
2. [ ] **Capture logs first (F:, tokens excluded):** while distro/daemon/container
       exist, copy `daemon.log`, sanitized `docker ps -a` (full IDs/labels),
       inspect candidate fields, workload logs, `/proc/mounts` evidence,
       cgroup values and API responses into `LOG_DIR`; never copy
       `state/api-token`, `auth-header`, raw inspect env or secrets; verify no
       token string in `LOG_DIR`.
3. [ ] **Resolve exact owned ID even after ambiguous create:** query
       `docker --host unix:///var/run/docker.sock ps -a --no-trunc --filter label=harnessport.owner=core --filter label=harnessport.sandbox=t3-docker-2026-12-24-01 --format '{{.ID}}|{{.Names}}|{{.Labels}}'`.
       Require baseline had zero containers, daemon ID still `T3_DAEMON_ID`,
       and result is either zero (create never happened) or exactly one whose
       full ID matches recorded response/state, labels match `RUN_ID`, image
       ID matches `T3_IMAGE_ID`; if zero but state/response claims created or
       any duplicate/unmatched/uncertain record → ownership uncertain, fail
       closed (no removal). If API stop/remove failed, stop then remove only
       that exact full container ID (`docker ... stop -t 10 <FULL_ID>` then
       `docker ... rm <FULL_ID>`); never remove by prefix/name/pattern, no
       `-f` on unrelated IDs, no prune.
4. [ ] **Cleanup owned dirs/image while distro and daemon available (only
       after step 3 resolves and container absent):** if pinned image was
       absent at baseline and approval authorizes image rollback, verify no
       container uses it and remove only recorded `T3_IMAGE_ID`/pinned ref;
       otherwise leave image and record. Delete only exact test-owned
       `/var/lib/harnessport/t3` and `/var/lib/harnessport/t3-workspace`
       (ensure real paths under `/var/lib/harnessport`, not symlinks, only
       test files); verify both absent. Remove no other path/worktree/cache.
5. [ ] **Stop own daemon and services:** terminate exact PID from
       `daemon.pid` (SIGTERM, bounded wait; never kill unrelated processes);
       `systemctl stop docker.service` and `docker.socket` (if active), verify
       both inactive and still disabled; verify Podman services inactive and
       untouched. Check no owned container/process remains (Docker stopped
       after removal).
6. [ ] **Terminate distro last:** `/mnt/c/Windows/System32/wsl.exe --terminate
       r8a-runtime`; verify `wsl.exe -l -v` shows `r8a-runtime` Stopped.
       Record final VHDX size/growth (≤512 MiB), F: artifacts (≤4 GiB), and
       confirm main `.gitignore`, stash, pre-existing worktrees/branches and
       all logs are preserved; new detached build worktree is preserved too.
7. [ ] If rollback cannot complete or ownership uncertain: capture remaining
       read-only evidence, do not delete uncertain resources, verify distro/
       services stopped as safely as possible (no deletion), and report exact
       residual state to owner as **T3 FAIL/BLOCKED**.

## Task 7 — Reporting and stop

- [ ] Report exact T3 outcome: PASS only for this single real Docker owned-
      sandbox run if every check/log/rollback item passed; otherwise
      FAIL/BLOCKED with first failed assertion and rollback outcome. Always
      label **TEST MODE / NOT CERTIFICATION**.
- [ ] Boundaries unchanged: production certification, scenario A/C, Podman,
      T4–T5, R8b/R9, Windows gate, native agents, daemon-side fencing,
      cross-process reconciliation, residual TOCTOU remain **NOT VERIFIED /
      NOT AUTHORIZED / NOT STARTED**; Issue #18 stays OPEN. Do not merge,
      deploy, close Issue or begin next phase; stop here awaiting separate
      owner T3 approval.

**Cost/limits:** no paid API/CI; one image pull only under full T3 approval
when absent (metadata compressed total 28,253,783 bytes); CPU 0.5 core, RAM
512 MiB, PIDs 64, ephemeral tmpfs 64 MiB; distro new disk ≤512 MiB with
free floors 2 GiB→1 GiB; F: new artifacts ≤4 GiB with free floor 4 GiB;
verification-stop deadline 120 s; container workload self-holds `sleep 300`
then exits, so no unbounded container lifetime. **Rollback order is fixed:
logs → exact ownership/ID resolution → remove only run resources and owned
dirs/image while available → stop daemon/service/socket → terminate distro.**
