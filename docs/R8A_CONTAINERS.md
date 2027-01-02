# R8a — local container runtime scenarios and verification plan

Status: **PR #22 merged in master 2026-12-30 (squash `cd2cb332`, PR HEAD
`5478762`) as limited fixture/source acceptance: T1 environment provisioned on
F:; T2 limited test-mode foundation; T3/T5 fixture-side implementation and T4
packaging recipe completed; native gate BLOCKED / NOT VERIFIED; Issue #18 OPEN;
R8b was delivered separately (PR #24, merged 2026-12-31 in limited
fixture/source scope); R9 merged separately in limited scope as PR #30
(browser/visual acceptance NOT VERIFIED); current unmerged Issue #31 branch
`impl/core-hardening` adds fixture-tested Core hardening only**. T1 created the isolated
disposable WSL2 distro `r8a-runtime` on F: with Ubuntu 24.04 packages
(Docker 29.1.3, compose 2.40.3; Podman 4.9.3 is installed only as a **candidate
for testing, not a certified or supported runtime**); apt-started services were
stopped and disabled, the distro was stopped, and no container/image was
created or started. Real Docker/Podman A/B/C and container image build/run
remain unexecuted and require separate owner approval. Fixtures validate the
contract, not the runtime.

## Scenario status (actual)

- **A — Core in a container.** Recipe with source-level contract tests only:
  `packaging/container/*` (Rust build image matches `rust-toolchain.toml`,
  non-root 65532, read-only rootfs, cap-drop ALL, no-new-privileges, tmpfs
  `/tmp`, named `core-state` 0700 volume, no host home/socket mounts, loopback
  bind, internal healthcheck). Base compose is `network_mode: none`; host
  loopback access exists only as a separate opt-in
  `compose.host-loopback.yaml` override. Never built/run: **NOT VERIFIED /
  BLOCKED** pending exact owner approval.
- **B — owned sandbox.** API + fixture paths verified: `create` plans,
  `approve` executes the exact saved plan (`planned→created→running`), bounded
  owned inspect precedes `stop`/`remove`, `interrupted` is reconciled only
  after matching owned inspect, and Task terminal-state checks gate create.
  Shipped-daemon hermetic fixture covers actual Docker create/start/stop/rm
  argv and Podman create/start argv (`--url`/flags); Podman stop/remove and
  Podman restart/reconcile are not covered by that fixture. Real
  Docker/Podman execution: **NOT VERIFIED**.
- **C — external container.** Read-only inventory + candidate detail,
  observe-only attach/detach, bounded probe plan (running, exact id, local
  endpoint, plan only). No stop/remove path exists; probe `exec` is not
  executed (`NOT IMPLEMENTED / NOT VERIFIED`).

## Approval and execution

1. `POST /v1/sandboxes` plans and persists an immutable record: environment,
   runtime, pinned local endpoint, profile fingerprint, Task, request key,
   exact argv, digest, and (when `runtime_test_mode` is configured for that
   runtime/endpoint) execution mode `runtime_test` + pinned `daemon_id`.
   Otherwise the record is `plan_only` with no daemon identity. Grants:
   `sandbox.create` (+`sandbox.mount_write` for writable mounts).
2. `POST /{id}/stop` and `DELETE /{id}` only return a plan + digest (grants
   `sandbox.stop`/`sandbox.remove`); `DELETE` for an unstarted record only
   removes the record and keeps a request-key tombstone.
3. `POST /{id}/approve` requires `sandbox.approve` plus the action grant and the
   exact digest; it atomically claims the record as `executing`, executes
   create+start (or stop/remove with `action`), persists ownership, and refuses
   stale/parallel claims with `409`. Proven pre-dispatch refusals
   (`APPROVAL_REQUIRED` or `NOT_VERIFIED`) roll the claim back to the previous
   state; ambiguous outcomes mark `interrupted` and are never retried
   automatically; restart marks active records `interrupted` and ownership
   PID/start prevents adoption.

Executor choice:

- **Production default-deny.** `--r8a-config` with `"allow_real_execution":
  true` is rejected at load with `NOT_VERIFIED`, even if test-mode fields are
  present. Production runtime certification has not been performed; the daemon
  never constructs a production real executor. The default executor is
  `ApprovalGatedExecutor` (`APPROVAL_REQUIRED`, no runtime call).
- **Limited disposable test mode (NOT certification).** A separate
  `runtime_test_mode` object enables `CertifiedRuntimeExecutor` only for
  future disposable runtime tests through the shipped API, under separate
  T3–T5 owner approval. It requires `acknowledge_disposable_environment: true`
  and `acknowledge_not_certified: true`; `environment_id` must equal the actual
  local runtime provider environment (`host_environment_id(current_host())`
  used by `refresh_inventory`, not merely a valid configured ID);
  `load_r8a_config` rejects a valid but foreign `environment_id` at the daemon
  boundary (hermetic tests inject the provider identity), and the daemon
  `refresh_inventory`/config boundary is the authority. The effective local
  endpoint and `daemon_id` are accepted only as test-fixture identity and are
  not evidence of production capabilities, ownership or enforcement. Evidence
  from this mode must be labeled `TEST MODE / NOT CERTIFICATION`.
- **Immutable identity check.** Before every mutation (create, start after
  create, stop, remove), Core requires the stored ownership `execution_mode`,
  runtime, environment, endpoint and daemon id to match the active test-mode
  config, and the executor must present the same pinned identity
  (`runtime_execution_identity`: runtime/endpoint/daemon id); an executor
  A → B swap (even with unchanged config) is refused `501` before any call, so
  daemon B receives zero mutations. Legacy/`plan_only` records without identity
  are refused `501` and require a new plan + approval. `CertifiedRuntimeExecutor` validates the exact
  executable, mandatory `-H`/`--url` endpoint prefix, action/subcommand
  mapping, container id for lifecycle actions, and rejects conflicting global
  selectors (`-H`, `--host`, `--context`, `--url`, `--connection`, etc.) before
  the image; workload arguments after the pinned image are not treated as
  runtime globals. Then it runs `<runtime> info --format {{.ID}}` and requires
  exit status 0, `truncated == false`, and exact `daemon_id`; mismatch,
  truncation, nonzero exit or runner error is `NOT_VERIFIED` with zero mutation
  calls. Podman fixture paths (`podman` executable + `--url <local unix>`) are
  covered by a recorder without invoking native CLI.
- **Residual TOCTOU.** `info` and the following mutation are separate CLI
  invocations against the same endpoint. If the daemon is replaced or restarted
  between them, the later mutation can observe the new daemon; there is no
  daemon-side fencing in this implementation. Test mode is limited to the
  isolated disposable environment for this reason.
- **Host runtime socket isolation.** bind mounts whose source is a runtime
  socket, a canonical alias/symlink resolving to it, or any directory that
  contains a standard or effective-env runtime socket are rejected; socket/FIFO/
  device sources are rejected (`403`). Endpoint parsing is one strict canonical
  validator for Docker/Podman/config/plans.

## Operator configuration

Production default-deny example (`harnessportd --r8a-config <json>`):

```json
{
  "mount_roots": ["/mnt/f/_Project"],
  "profiles": [
    {
      "id": "sandbox-basic",
      "image": "ghcr.io/acme/sandbox@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
      "network": "none",
      "cpu_millis": 500,
      "memory_mb": 512,
      "pids": 64,
      "user": "65532:65532",
      "mounts": [],
      "writable_root": true,
      "command": ["/bin/sleep", "300"]
    }
  ],
  "grants": [{"permission": "sandbox.create", "environment_id": "env-host"}]
}
```

Limited disposable test mode example (separate object; NOT production
certification; use only in the approved isolated `r8a-runtime` environment):

```json
{
  "mount_roots": ["/mnt/f/_Project"],
  "profiles": [
    {
      "id": "sandbox-basic",
      "image": "ghcr.io/acme/sandbox@sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
      "network": "none",
      "cpu_millis": 500,
      "memory_mb": 512,
      "pids": 64,
      "user": "65532:65532",
      "mounts": [],
      "writable_root": true
    }
  ],
  "grants": [{"permission": "sandbox.create", "environment_id": "local-provider-env"}],
  "runtime_test_mode": {
    "environment_id": "local-provider-env",
    "runtime": "docker",
    "endpoint": "unix:///var/run/docker.sock",
    "daemon_id": "replace-with-docker-info-format-ID",
    "acknowledge_disposable_environment": true,
    "acknowledge_not_certified": true
  }
}
```

`allow_real_execution: true` is always rejected with `NOT_VERIFIED` until
production certification exists (not in this PR). `runtime_test_mode` is never
production certification and does not change the default-deny behavior when
absent. In the test-mode example, `local-provider-env` is a placeholder for the
actual local runtime provider environment (`host_environment_id`): the daemon
rejects any mismatch, including a syntactically valid foreign ID. `command` is optional bounded workload argv (≤16 args, each ≤256 chars,
no control chars) appended after the pinned image; empty means the image
default CMD. `task_id` on sandbox create must exist in the R7 Task Registry and
belong to the same environment (`404`/`400` otherwise).

Allowed R8a permissions are exactly `container.probe`, `container.attach`,
`container.inspect`, `sandbox.create`, `sandbox.approve`, `sandbox.stop`,
`sandbox.remove`, `sandbox.mount_write` and `sandbox.reconcile`. Owned read-only
inspect requires `container.inspect`; interrupted reconciliation requires
`sandbox.reconcile`. Unknown fields, invalid profiles, missing/non-canonical
mount roots, broad roots and foreign permissions stop the daemon (fail-closed).

## Scenario A packaging (T4 source recipe; actual build/run NOT VERIFIED)

Files:

- `packaging/container/Dockerfile` — multi-stage build with
  `rust:1.100.1-bookworm` (matches `rust-toolchain.toml`), runtime
  `debian:bookworm-slim`, `ca-certificates` + `curl`, non-root `65532:65532`,
  read-only friendly layout, state dir `0700` at `/var/lib/harnessport`,
  `STOPSIGNAL SIGTERM`, `HEALTHCHECK` against `127.0.0.1:41801/v1/health`.
- `packaging/container/entrypoint.sh` — execs `harnessportd` on loopback
  (`HARNESSPORT_BIND`, default `127.0.0.1:41801`) with state volume.
- `packaging/container/compose.yaml` — isolated base: `network_mode: none`, no
  published port, no host home/socket/privileged mounts, named `core-state`
  volume, `read_only`, `cap_drop: [ALL]`, `no-new-privileges`, tmpfs `/tmp`,
  healthcheck, `restart: "no"`.
- `packaging/container/compose.host-loopback.yaml` — explicit opt-in override
  setting only `network_mode: host`; intended for native Linux/WSL2 Linux
  environments where host loopback is shared. Docker Desktop Windows/macOS
  host networking and Windows/WSL daemon de-duplication are **NOT VERIFIED**;
  do not publish a LAN listener.
- `.dockerignore` — excludes `.git`, `.dsh*`, `target`, `node_modules`, logs
  and local state from the build context.

Build/run (only after exact owner approval; no automatic platform setup):

```sh
docker build -f packaging/container/Dockerfile -t harnessport-core:r8a .
# Isolated base: no host network at all; local access via exec/health only.
docker compose -f packaging/container/compose.yaml up -d
# Linux/WSL2 only, explicit opt-in host loopback:
docker compose -f packaging/container/compose.yaml \
  -f packaging/container/compose.host-loopback.yaml up --build -d
curl --fail --silent --show-error http://127.0.0.1:41801/v1/health
```

Auth/token retrieval: the bearer token is created inside the state volume as
`/var/lib/harnessport/api-token` (0600) and is never printed by the daemon.
Retrieve it out-of-band without committing it, e.g.
`docker compose cp core:/var/lib/harnessport/api-token ./api-token` then
`chmod 600 ./api-token`; do not paste it into logs/evidence. The token survives
state-volume restarts; use a disposable volume for tests and destroy only
resources created by the approved run.

Trusted host connector/provider: packaging Core alone does **not** sandbox
external agents and does **not** provide host Docker/Podman access. Host runtime
access requires a separate, explicitly opted-in trusted connector/provider or
the host daemon outside this container recipe; no such connector is installed
or packaged here. Do not mount the host daemon socket into this recipe.

Platform differences and release gates:

| Platform | Base isolated recipe | Host loopback override | Status |
|---|---|---|---|
| Native Linux | source contract only | intended path; actual run unverified | **NOT VERIFIED** |
| WSL2 (Linux distro / Docker Engine inside) | source contract only | intended path; actual run unverified | **NOT VERIFIED** |
| Windows + Docker Desktop | source contract only | host networking unsupported / unverified | **NOT VERIFIED / UNSUPPORTED as documented** |
| macOS + Docker Desktop | source contract only | host networking differs; unverified | **NOT VERIFIED** |

Release gates before claiming scenario A: exact owner approval for image
build/run; pin/record base image digests and build toolchain; verify actual
startup, `/v1/health` 200, auth 401/200 boundary, restart/persistent state,
state dir 0700, no host home/socket/privilege access, and cleanup. Until then
the recipe and contract tests are **source PASS, runtime NOT VERIFIED/BLOCKED**.

## Verification plan (needs separate owner approval; T3–T5)

1. Runtime: rootful Docker Engine 29.1.3 inside the isolated disposable WSL2
   distro `r8a-runtime` on F: (owner decision 2026-12-23; no third-party
   rootless-extras installed). Podman 4.9.3 in the same distro is only a
   **candidate for future testing, not a certified/supported runtime** and not a
   claim that the ≥5 requirement is met or lowered. Services are currently
   stopped/disabled.
2. Images: pre-pull by digest (`@sha256:`), sandbox runs `--network none`.
3. Commands: A — `docker compose -f packaging/container/compose.yaml up --build -d`
   for the isolated base, or the explicit `compose.host-loopback.yaml`
   override on Linux/WSL2, then `curl 127.0.0.1:41801/v1/health` (host loopback)
   and `down`; B/C — plan → approve with exact digest → observable
   `ps`/`inspect` checks. Every B run must use the limited `runtime_test_mode`,
   be labeled TEST MODE / NOT CERTIFICATION, and verify daemon identity +
   zero-mutation refusals.
4. Limits: ≤0.5 CPU, ≤512 MiB, pids ≤64 per sandbox; one container per run;
   network none; user 65532:65532; no host secrets/home/socket.
5. Cleanup: only containers/volumes created in the run; nothing else touched.
6. Rollback: `docker rm`/`podman rm` of created resources, `compose down -v` for A.
7. Cost: infrastructure only; no paid API/CI.

## Fixture-covered checks

- Both providers: argv flags, `--pull never`, exact CPU, non-root, mount
  rejections (socket, broad root, comma, missing source, symlink), runtime
  socket paths/aliases, strict endpoint validation, digest scope.
- Ownership inspect: container-only `inspect --type container` with full 64-hex
  ID equality and `harnessport.owner`/`harnessport.sandbox` label matching;
  mismatched IDs/labels block stop/remove with zero mutation and state restore.
- Bounded waits: hung pre-stop/remove inspect returns `504`, restores state and
  dispatches no cleanup; post-dispatch timeout marks `interrupted`, preserves
  container id, refuses replay and does not retry.
- Reconciliation: only `interrupted` with durable container id, current/dead
  owner and matching owned inspect; unknown inspect state stays interrupted;
  scoped GET/inspect require `environment_id`; `container.inspect` and
  `sandbox.reconcile` grants are enforced.
- Task lifecycle: Task must exist, belong to the environment and be
  non-terminal (`409` for all terminal states); active Task allows create;
  completion does not block cleanup.
- Shipped-daemon hermetic fixture: actual `harnessportd` binary with fake
  `docker`/`podman` on PATH. Docker fixture covers both-provider inventory,
  Docker C detail/attach/probe-plan/detach observe-only, full Docker B
  create/start/inspect/stop/remove, restart → interrupted → reconcile, actual
  `-H`/create/start/stop/rm argv and flags, negative auth/no-grant. Podman
  fixture covers B create/start/inspect with `--url`/flags, Podman inventory
  discovery, wrong-runtime plan-only/approve denial and wrong-env attach
  denial. Podman stop/remove, Podman restart/reconcile and successful Podman C
  attach/probe-plan/detach are **not covered**; scenario A is source contract
  only (`r8a_packaging`), not a runtime fixture.
- Approval: atomic create, tombstone, claim/parallel approve, ambiguous create
  → interrupted, restart Executing → interrupted, grant/env mismatch denials,
  observe-only attach/detach, probe without execution, remote endpoint refusal.
- Test-mode identity: immutable runtime/environment/endpoint/daemon id/mode in
  ownership and digest; daemon A→B on same endpoint refused before start and
  stop/remove; legacy `plan_only` records refused until a new plan/approval.
- Executor validation: wrong executable/prefix/subcommand/container id/extra
  args/conflicting selectors/unpinned image rejected with zero runtime calls;
  workload args after image accepted; caller-supplied extra fields rejected by
  strict request schemas (`422`).
- Container recipe: static contract test only (toolchain pin, non-root, read-only,
  cap-drop, no host mounts, loopback, healthcheck, network isolation/opt-in
  override); actual OCI build/run **NOT VERIFIED**.
- Not covered: R8a event payload emission, probe `exec` execution, native
  Windows/macOS runtime smoke, real Docker/Podman A/B/C, Task-in-container
  execution, production certification.
