# R8a — local container runtime scenarios and verification plan

Status: **T1 environment provisioned on F:; T2 limited test-mode code and
fixtures only; native gate BLOCKED / NOT VERIFIED**. T1 created the isolated
disposable WSL2 distro `r8a-runtime` on F: with Ubuntu 24.04 packages
(Docker 29.1.3, compose 2.40.3; Podman 4.9.3 is installed only as a **candidate
for future testing, not a certified or supported runtime**); apt-started services were stopped
and disabled, the distro was stopped, and no container/image was created or
started. Real Docker/Podman A/B/C remains unexecuted and requires separate
owner approval for T3–T5. Fixtures validate the contract, not the runtime.

## Scenario status (actual)

- **A — Core in a container.** Recipe only: `packaging/container/*` (non-root
  65532, read-only rootfs, cap-drop ALL, no-new-privileges, tmpfs `/tmp`, named
  state volume, no host home/socket mounts, loopback bind). Never built/run.
- **B — owned sandbox.** Implemented at API level and verified with fixtures:
  `create` plans, `approve` executes the exact saved plan
  (`planned→created→running`), `stop`/`remove` plan and execute only via
  `approve`. Real Docker/Podman execution: **NOT VERIFIED**.
- **C — external container.** Read-only inventory, observe-only attach/detach,
  probe plan (running, exact id, local endpoint). No stop/remove path exists;
  actual `exec` not executed.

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

Unknown fields, invalid profiles, missing/non-canonical mount roots, broad roots
and foreign permissions stop the daemon (fail-closed).

## Verification plan (needs separate owner approval; T3–T5)

1. Runtime: rootful Docker Engine 29.1.3 inside the isolated disposable WSL2
   distro `r8a-runtime` on F: (owner decision 2026-12-23; no third-party
   rootless-extras installed). Podman 4.9.3 in the same distro is only a
   **candidate for future testing, not a certified/supported runtime** and not a
   claim that the ≥5 requirement is met or lowered. Services are currently
   stopped/disabled.
2. Images: pre-pull by digest (`@sha256:`), sandbox runs `--network none`.
3. Commands: A — `docker compose -f packaging/container/compose.yaml up --build -d`,
   `curl 127.0.0.1:41801/v1/health`, `down`; B/C — plan → approve with exact
   digest → observable `ps`/`inspect` checks. Every B run must use the limited
   `runtime_test_mode`, be labeled TEST MODE / NOT CERTIFICATION, and verify
   daemon identity + zero-mutation refusals.
4. Limits: ≤0.5 CPU, ≤512 MiB, pids ≤64 per sandbox; one container per run;
   network none; user 65532:65532; no host secrets/home/socket.
5. Cleanup: only containers/volumes created in the run; nothing else touched.
6. Rollback: `docker rm`/`podman rm` of created resources, `compose down -v` for A.
7. Cost: infrastructure only; no paid API/CI.

## Fixture-covered checks

- Both providers: argv flags, `--pull never`, exact CPU, non-root, mount
  rejections (socket, broad root, comma, missing source, symlink), runtime
  socket paths/aliases, strict endpoint validation, digest scope.
- Approval: atomic create, tombstone, claim/parallel approve, ambiguous create
  → interrupted, restart Executing → interrupted, grant/env mismatch denials,
  observe-only attach/detach, probe without execution, remote endpoint refusal.
- Test-mode identity: immutable runtime/environment/endpoint/daemon id/mode in
  ownership and digest; daemon A→B on same endpoint refused before start and
  stop/remove; legacy `plan_only` records refused until a new plan/approval.
- Executor validation: wrong executable/prefix/subcommand/container id/extra
  args/conflicting selectors/unpinned image rejected with zero runtime calls;
  workload args after image accepted.
