# R8a T3 — Real Docker Runtime Run in `r8a-runtime` (Approval-Gated Runbook)

> **Status: PROPOSED — NOT AUTHORIZED / NOT STARTED.** This plan prepares a
> bounded T3 run only. Do not execute any command against `r8a-runtime`, Docker,
> `wsl.exe` or the network until the owner gives a separate explicit T3
> authorization naming the exact inputs below. T4–T5, R8b/R9, production
> certification, native A/B/C and Windows gate are outside this plan.
>
> **For the executor:** after approval, execute tasks in order and stop at the
> first failed check or unexpected state. Record evidence only in the dedicated
> F: log directory; never print or persist API tokens in logs.

**Goal:** Prove one real, isolated, resource-bounded Docker owned-sandbox run
through the merged HarnessPort API in the disposable WSL2 distro
`r8a-runtime`, then cleanly stop/remove only the test-owned resources and
restore the distro to stopped state.

**Architecture:** The merged daemon (`harnessportd`) runs inside
`r8a-runtime` on loopback, with `runtime_test_mode` bound to the actual local
provider environment, effective endpoint `unix:///var/run/docker.sock` and the
observed Docker daemon ID. Core validates the pinned plan, creates a single
owned sandbox with read-only rootfs, `--network none`, `--cap-drop ALL`,
`no-new-privileges`, non-root UID/GID, CPU/RAM/PID limits and only two explicit
workspace bind mounts. Each mutation is an exact approved plan; all other
containers, images, networks, volumes and host paths are untouched.

**Tech Stack:** Linux Rust `harnessportd` from master, WSL2 `r8a-runtime`
(Ubuntu 24.04), Docker Engine 29.1.3, rootful `dockerd` inside the disposable
distro, fixed digest-pinned image.

**Spec:** `docs/R8A_CONTAINERS.md`, `docs/R8A_API.md`,
`docs/reviews/2026-12-23-r8a-t2-evidence.md`, Issue #18.
Merged code SHA: `2e5976f854dd5c6e56597141869fe9fd222f21a9`; squash merge commit
`2e04a626d5c6b37a19ff21b67da1fa27cf1fbaf1` (PR #20); final T2 review #4
ACCEPTED. This is **TEST MODE / NOT CERTIFICATION**.

## Global constraints

- F:-only filesystem writes; all logs preserved on F: under
  `/mnt/f/_tmp/r8a-t3-docker-2026-12-24-01/` (or the owner-approved run id).
  The only C:-located executable needed is
  `/mnt/c/Windows/System32/wsl.exe` to control/enter `r8a-runtime`; invoking
  it requires the separate T3 exception in owner approval. No other C:
  execution/writes, no Windows gate claim.
- Windows gate remains **BLOCKED**; Docker/Podman CLI and `wsl.exe` must not be
  run before T3 approval. No package installs/updates; no hooks disabled; no
  force-push; no changes to worktrees, branches, stash, local `.gitignore`,
  caches or user files.
- Do not change source code for T3; build the merged `harnessportd` binary and
  record its SHA-256. Use only the shipped HTTP API for sandbox mutations.
- Never use `allow_real_execution=true`; only the limited `runtime_test_mode`
  with both acknowledgement flags is allowed, labelled **TEST MODE / NOT
  CERTIFICATION**.
- Only the exact owned sandbox created in this run may be started/stopped/
  removed. No broad `docker prune`, `system prune`, `rm -f` by name/pattern,
  volume/image/network cleanup, or touching pre-existing resources.
- No host home/workspace, Docker socket, `/mnt/f`, devices, GPU, privileged
  mode, host PID/IPC/network, or secrets inside the sandbox. No paid CI/model
  usage; container network is `none`; registry pull is only the separately
  approved digest prep step.
- Preserve evidence logs (do not delete); tokens stay in 0600 files and never
  appear in terminal output, argv, or logs.

## Review Focus

- **Approval boundary:** every external mutation (start distro, Docker
  daemon/CLI, network pull, API sandbox cycle, cleanup) is covered by the
  single explicit owner T3 approval; absence of any required exact value halts
  at Task 0.
- **Isolation:** inspect and workload output prove non-root, dropped caps,
  no-new-priviles, network none, read-only rootfs, only approved binds, no
  socket/host path, and no runtime socket mount accepted by config validation.
- **Resource limits:** inspect plus cgroup values prove CPU 0.5, memory 512
  MiB, pids 64, read-only root, and ephemeral `/tmp` only.
- **Ownership/cleanup:** API state transitions and exact container ID/labels
  prove only the owned sandbox is stopped/removed; daemon, service and distro
  end in the pre-run stopped/disabled state; evidence remains on F:.

## Task 0 — Separate T3 authorization (blocking; no commands yet)

- [ ] Owner's T3 approval message must explicitly authorize: (a) execution of
      `/mnt/c/Windows/System32/wsl.exe` and starting the stopped disposable
      `r8a-runtime` distro as root; (b) starting `docker.service` inside it and
      running read-only diagnostic Docker CLI commands with
      `--host unix:///var/run/docker.sock`; (c) starting `harnessportd` bound to
      `127.0.0.1:41801` inside the distro; (d) exact pinned image reference
      `T3_IMAGE_REF` and, if absent locally, a one-time `docker pull` of that
      exact digest; (e) exactly one create/start/stop/remove API cycle for
      request key `t3-docker-2026-12-24-01`; (f) failure rollback cleanup listed
      in this plan.
- [ ] Approval must include exact `T3_IMAGE_REF` with lowercase `sha256:` digest of exactly 64 lowercase hex characters (candidate family:
      `docker.io/library/debian@sha256:...`). Tag-only or unapproved image =
      stop. Approval must confirm F:-only and state that T4–T5/R8b/R9,
      production certification and Windows gate remain out of scope.
- [ ] If any item is missing or ambiguous, stop with status **T3 NOT STARTED /
      BLOCKED**; do not start the distro or run Docker.

## Task 1 — Baseline, build binary, prepare F: evidence directory

- [ ] Verify main checkout is master at merge commit
      `2e04a626d5c6b37a19ff21b67da1fa27cf1fbaf1`, record
      `git -C "/mnt/f/_Project/DSH WSL" rev-parse HEAD` and
      `git -C "/mnt/f/_Project/DSH WSL" status --short --branch`. Confirm the
      pre-existing local `.gitignore` modification and `stash@{0}` are still
      present and are not staged/changed by this run.
- [ ] Create the F: evidence directory:
      `mkdir -p /mnt/f/_tmp/r8a-t3-docker-2026-12-24-01`; write
      `baseline.txt` with HEAD, timestamp, `uname -a`, `wsl.exe -l -v` output
      (run only if the wsl.exe C: exception is approved), `df -h /mnt/f`, and
      `git worktree list`.
- [ ] Build at the verified SHA:
      `cd "/mnt/f/_Project/DSH WSL" && cargo build --release -p harnessportd`.
      Record `sha256sum target/release/harnessportd` into `baseline.txt`.
      This is a local build only; no runtime interaction.
- [ ] Abort before Task 2 if HEAD differs from the merge commit, binary build
      fails, required tools are missing, or F: is read-only/insufficient.

## Task 2 — Start distro, verify runtime baseline, stop on deviation

- [ ] With the approved wsl.exe exception, record pre-state and start only the
      disposable distro:
      `/mnt/c/Windows/System32/wsl.exe -l -v`,
      `/mnt/c/Windows/System32/wsl.exe -d r8a-runtime -u root -- sh -lc 'cat /etc/os-release; uname -a; id; systemctl is-system-running || true'`.
      Expected: Ubuntu 24.04, root, systemd running. If another distro was
      touched, abort.
- [ ] Start only Docker and keep it disabled at boot:
      `/mnt/c/Windows/System32/wsl.exe -d r8a-runtime -u root -- systemctl start docker.service`.
      Verify `systemctl is-active docker.service` is `active` and
      `systemctl is-enabled docker.service` remains `disabled`; verify Podman
      services remain inactive. Do not enable any unit.
- [ ] Verify the runtime identity and baseline (read-only):
      `/mnt/c/Windows/System32/wsl.exe -d r8a-runtime -u root -- docker --host unix:///var/run/docker.sock info --format '{{.ID}}|{{.ServerVersion}}|{{.DockerRootDir}}|{{.Driver}}|{{.CgroupDriver}}|{{.CgroupVersion}}'`.
      Expected: server `29.1.3`, root under `/var/lib/docker`, cgroup v2,
      non-empty daemon ID recorded as `DAEMON_ID`. Confirm
      `/var/run/docker.sock` is the only local Daemon endpoint and no TCP
      listener on 2375/2376 via `ss -ltn`; record socket metadata.
- [ ] Record `docker --host unix:///var/run/docker.sock ps -a --format '{{.ID}} {{.Names}} {{.Image}}'`
      and `docker --host unix:///var/run/docker.sock images --format '{{.Repository}}@{{.Digest}}'`.
      The disposable distro is expected to have no unrelated containers or
      images. If any pre-existing resource exists, stop and ask the owner;
      never remove or adopt it.

## Task 3 — Pin image, prepare isolated test dirs, validate config fail-closed

- [ ] Copy the binary into the disposable distro via stdin (no C: copy):
      `/mnt/c/Windows/System32/wsl.exe -d r8a-runtime -u root -- sh -c 'install -d -m 0755 /var/lib/harnessport/t3/bin && cat > /var/lib/harnessport/t3/bin/harnessportd && chmod 0555 /var/lib/harnessport/t3/bin/harnessportd' < "/mnt/f/_Project/DSH WSL/target/release/harnessportd"`.
      Verify the distro binary `sha256sum` equals the host-recorded hash.
- [ ] If `T3_IMAGE_REF` is not locally present, run only the approved pull and
      record stdout/rc:
      `/mnt/c/Windows/System32/wsl.exe -d r8a-runtime -u root -- docker --host unix:///var/run/docker.sock pull T3_IMAGE_REF`.
      Then inspect:
      `docker --host unix:///var/run/docker.sock image inspect T3_IMAGE_REF --format '{{.Id}}|{{json .RepoDigests}}'`.
      Require the inspected RepoDigest to equal `T3_IMAGE_REF` exactly; record
      image ID. No other pull/build is permitted.
- [ ] Create only the test-owned workspace under the disposable distro:
      `/mnt/c/Windows/System32/wsl.exe -d r8a-runtime -u root -- sh -lc 'install -d -m 0755 /var/lib/harnessport /var/lib/harnessport/t3-workspace /var/lib/harnessport/t3-workspace/readonly && install -d -m 0755 -o 65532 -g 65532 /var/lib/harnessport/t3-workspace/writable'`.
      `readonly` is root-owned mode 0755 (read-only bind); `writable` is owned
      by 65532:65532 and is the only writable bind target `/data`.
- [ ] Resolve the actual local provider environment ID from the merged binary:
      `/mnt/c/Windows/System32/wsl.exe -d r8a-runtime -u root -- /var/lib/harnessport/t3/bin/harnessportd doctor --read-only --json`
      (using the copied binary above). Parse the single
      `environments[]` entry with `host_os == "linux"` and `kind == "host"`;
      record `ENV_ID`. If count is not exactly one or it does not match
      exactly `env-` plus 32 lowercase hex characters, abort. The config must use this exact actual ID,
      not an arbitrary value.
- [ ] Write `/var/lib/harnessport/t3/config.json` with:
      `mount_roots: ["/var/lib/harnessport/t3-workspace"]`; one profile `sandbox-t3`
      with `image: T3_IMAGE_REF`, `network: "none"`, `cpu_millis: 500`,
      `memory_mb: 512`, `pids: 64`, `user: "65532:65532"`, `writable_root: false`,
      mounts `[{"source":"/var/lib/harnessport/t3-workspace/readonly","target":"/workspace","read_only":true},{"source":"/var/lib/harnessport/t3-workspace/writable","target":"/data","read_only":false}]`,
      command `["/bin/sh","-c","id;grep -E '^(CapEff|NoNewPrivs):' /proc/self/status;test -e /var/run/docker.sock&&echo S||echo NS;test -e /mnt/f&&echo HF||echo NHF;touch /workspace/x 2>/dev/null&&echo W||echo WR;touch /data/x&&echo DW;touch /etc/x 2>/dev/null&&echo R||echo RR;sleep 60"]`;
      grants `sandbox.create`, `sandbox.approve`, `sandbox.stop`,
      `sandbox.remove`, `sandbox.mount_write` for `ENV_ID`;
      `runtime_test_mode: {environment_id: ENV_ID, runtime: "docker", endpoint: "unix:///var/run/docker.sock", daemon_id: DAEMON_ID, acknowledge_disposable_environment: true, acknowledge_not_certified: true}`.
      No `allow_real_execution` field. Do not log any token.
- [ ] Fail-closed negative check (no Docker mutation): write a copy
      `config-neg-socket.json` identical except add a profile mount
      `{"source":"/var/run/docker.sock","target":"/socket","read_only":true}`
      and attempt startup of the daemon on an unused loopback port; expect
      non-zero immediate exit and stderr mentioning forbidden runtime socket
      mount; record rc/stderr. Confirm zero Docker calls occurred. Stop the
      daemon immediately if it unexpectedly starts.

## Task 4 — Start shipped daemon in test mode on loopback

- [ ] Start the daemon as root inside the distro with state directory
      `/var/lib/harnessport/t3/state` and the approved config, redirecting
      logs to `/var/lib/harnessport/t3/daemon.log`; write its PID to
      `/var/lib/harnessport/t3/daemon.pid` without printing the token. Wait
      for loopback API readiness via a `GET /v1/health` request carrying a
      header read from a 0600 header file; record HTTP status. Confirm the
      token file is `0600` and never appears in stdout/logs.
- [ ] Verify through the API `GET /v1/runtime-providers` that Docker is
      available for test mode and Podman was not used; record sanitized JSON
      only. Abort on unexpected identity/runtime status.

## Task 5 — Execute the owned sandbox run and verify isolation/limits

- [ ] Record the exact pre-create baseline again (`docker ps -a --format`).
      Create the plan with the shipped API:
      `POST /v1/sandboxes` body
      `{"runtime":"docker","environment_id":"ENV_ID","profile_id":"sandbox-t3","request_key":"t3-docker-2026-12-24-01"}`.
      Expect HTTP 200 with `sandbox.state == "planned"`, `execution_mode == "runtime_test"`,
      `daemon_id == DAEMON_ID`, and a non-empty canonical `plan_digest`.
      Confirm no container exists yet.
- [ ] Approve exactly that plan:
      `POST /v1/sandboxes/SANDBOX_ID/approve` body
      `{"environment_id":"ENV_ID","plan_digest":"PLAN_DIGEST"}`.
      Expect HTTP 200, state `running`, and a single `container_id`. Record
      the container ID, full ID and `docker ps -a`; no other container may
      appear.
- [ ] Record read-only inspect fields (not raw inspect/env into API logs):
      `docker --host unix:///var/run/docker.sock inspect --format '{{.Id}}|{{.Name}}|{{.Config.User}}|{{.Config.Labels}}|{{.HostConfig.NetworkMode}}|{{.HostConfig.ReadonlyRootfs}}|{{.HostConfig.NanoCpus}}|{{.HostConfig.Memory}}|{{.HostConfig.PidsLimit}}|{{.HostConfig.Privileged}}|{{.HostConfig.CapDrop}}|{{.HostConfig.SecurityOpt}}|{{.HostConfig.PortBindings}}|{{.HostConfig.PidMode}}|{{.HostConfig.IpcMode}}|{{.HostConfig.Devices}}|{{.Mounts}}' CONTAINER_ID`.
      Required assertions: owner label `harnessport.owner=core`; request label
      `harnessport.sandbox=t3-docker-2026-12-24-01`; user `65532:65532`;
      NetworkMode `none`; ReadonlyRootfs `true`; NanoCpus `500000000`; Memory
      `536870912`; PidsLimit `64`; Privileged `false`; CapDrop `["ALL"]`;
      SecurityOpt contains `no-new-privileges`; no published ports; no host
      PID/IPC/devices; mounts exactly `/workspace` (RO) and `/data` (RW) from
      the test-owned dirs. Any extra mount/capability/device/network/limit
      deviation = abort and rollback immediately.
- [ ] Read-only workload evidence:
      `docker --host unix:///var/run/docker.sock logs CONTAINER_ID`.
      Required lines/absence: `uid=65532 gid=65532`; `CapEff: 0000000000000000`;
      `NoNewPrivs: 1`; output `NS` (no Docker socket in namespace), `NHF` (no
      `/mnt/f`), `WR` (workspace read-only write denied), `DW` (data write
      succeeds), `RR` (rootfs write denied). Also record `/sys/fs/cgroup`
      controller path from the container PID and verify `memory.max = 536870912`,
      `pids.max = 64`, `cpu.max` reflects 0.5 CPU (e.g. `50000 100000`);
      abort if values differ or path is not the owned container scope.
- [ ] Read-only API checks: list/get the owned sandbox only; confirm
      `environment_id` and `daemon_id` preserved. Do not call exec or attach.
      Then stop and remove via the exact API plans:
      `POST /v1/sandboxes/SANDBOX_ID/stop`, approve
      `{"environment_id":"ENV_ID","plan_digest":"STOP_PLAN_DIGEST","action":"stop"}`,
      expect state `stopped` and `docker inspect` status `exited`;
      `DELETE /v1/sandboxes/SANDBOX_ID`, approve
      `{"environment_id":"ENV_ID","plan_digest":"REMOVE_PLAN_DIGEST","action":"remove"}`,
      expect the owned record/container gone and `docker ps -a` back to the
      recorded empty baseline. If any step fails/ambiguous, do not retry
      mutation; go to Rollback.

## Task 6 — Rollback / cleanup (always; only test-owned resources)

- [ ] On success or failure, stop the test daemon by exact PID from
      `/var/lib/harnessport/t3/daemon.pid` (SIGTERM, wait; never kill unrelated
      processes). If API state is ambiguous, inspect exact recorded
      `CONTAINER_ID` and labels first; remove only that exact owned container
      with `docker --host unix:///var/run/docker.sock rm -f CONTAINER_ID`.
      Never use prune, wildcard, name-prefix removal or touch other IDs.
- [ ] Stop only the started service:
      `/mnt/c/Windows/System32/wsl.exe -d r8a-runtime -u root -- systemctl stop docker.service`.
      Verify `docker.service` inactive and still `disabled`, no Podman service
      started. If a pre-run running daemon existed, abort-only before changes;
      otherwise terminate the disposable distro:
      `/mnt/c/Windows/System32/wsl.exe --terminate r8a-runtime`, then verify
      `wsl.exe -l -v` shows `r8a-runtime` stopped.
- [ ] Remove only test-owned files inside the disposable distro
      (`/var/lib/harnessport/t3` and `/var/lib/harnessport/t3-workspace`) after
      copying logs to F:; remove the pinned image only if it was absent in the
      Task 2 baseline and the approval explicitly includes image rollback.
      Never remove the distro, its VHDX, user worktrees/branches/stash/caches
      or F: logs.
- [ ] Save all evidence (API statuses, inspect excerpts, logs, cgroup values,
      cleanup verification) under `/mnt/f/_tmp/r8a-t3-docker-2026-12-24-01/`;
      verify `git -C "/mnt/f/_Project/DSH WSL" status` still shows only the
      pre-existing local `.gitignore` modification and no code changes.

## Task 7 — Reporting and stop condition

- [ ] Report exact T3 outcome as **PASS only for this single real Docker
      owned-sandbox run**, or **FAIL/BLOCKED** with the failed assertion and
      rollback result. Always label **TEST MODE / NOT CERTIFICATION**.
- [ ] Production certification, A (Core container), C (external container
      observe/attach), Podman/T4–T5, Windows gate, native agents, daemon-side
      fencing and cross-process reconciliation remain **NOT VERIFIED / NOT
      AUTHORIZED**; Issue #18 stays OPEN. Do not merge or start the next phase.

**Cost:** no paid API/CI; only bounded local disk for one pinned image and
one ephemeral container inside the disposable distro; CPU/RAM/PIDs capped as
stated. **Rollback is mandatory** on every abort path and restores the
disposable distro to stopped/disabled services with no test containers or
test-owned files left behind.
