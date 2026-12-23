# R8a — local container runtime scenarios and verification plan

Status: **implementation ready, native gate BLOCKED**. `docker` and `podman`
are absent in WSL and Windows on this host; no create/start/stop/remove/exec was
executed. Fixtures validate the contract, not the runtime.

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
   exact argv and digest. Grants: `sandbox.create` (+`sandbox.mount_write` for
   writable mounts).
2. `POST /{id}/stop` and `DELETE /{id}` only return a plan + digest (grants
   `sandbox.stop`/`sandbox.remove`); `DELETE` for an unstarted record only
   removes the record and keeps a request-key tombstone.
3. `POST /{id}/approve` requires `sandbox.approve` plus the action grant and the
   exact digest; it atomically claims the record as `executing`, executes
   create+start (or stop/remove with `action`), persists ownership, and refuses
   stale/parallel claims with `409`. Ambiguous outcomes mark `interrupted` and
   are never retried automatically; restart marks active records `interrupted`
   and ownership PID/start prevents adoption.

Executor choice: default `ApprovalGatedExecutor` refuses every mutation
(`APPROVAL_REQUIRED`). Real execution is **blocked by default until explicit
runtime certification**: `--r8a-config` with `"allow_real_execution": true`
without a complete `runtime_certification` block is rejected with
`NOT_VERIFIED`; certification requires one runtime (`docker|podman`), an
effective local endpoint (`HARNESSPORT_DOCKER_SOCKET` /
`HARNESSPORT_PODMAN_SOCKET` or default local socket), an expected `daemon_id`
and `acknowledge_disposable_environment: true`. With it the daemon builds
`CertifiedRuntimeExecutor`, which runs `<runtime> … info --format {{.ID}}`
before every mutation and refuses before dispatch if kind/endpoint/daemon id
differs; Core additionally requires the certification to match the sandbox
runtime and stored endpoint (otherwise `501` before claim, including the start
step after a config change). Availability in PATH is never proof of
capabilities, daemon ownership or enforcement. Plans and the fixture executor
remain available; no runtime call is made by this repository's tests.

## Operator configuration

`harnessportd --r8a-config <json>`:

```json
{
  "mount_roots": ["/mnt/f/_Project"],
  "profiles": [{"id":"sandbox-basic","image":"repo@sha256:<64 hex>","network":"none","cpu_millis":500,"memory_mb":512,"pids":64,"user":"65532:65532","mounts":[],"writable_root":true,"command":["/bin/sleep","300"]}],
  "grants": [{"permission":"sandbox.create","environment_id":"env-host"}],
  "allow_real_execution": false,
  "runtime_certification": {
    "runtime": "docker",
    "endpoint": "unix:///var/run/docker.sock",
    "daemon_id": "<ID from docker info --format {{.ID}}>",
    "acknowledge_disposable_environment": true
  }
}
```

`runtime_certification` is accepted only together with
`allow_real_execution: true`; default value `false` keeps real execution
blocked. `command` is optional (≤16 args, each ≤256 chars, no control chars)
and is appended to the exact create argv after the pinned image; empty means
the image default CMD. `task_id` on sandbox create must exist in the R7 Task
Registry and belong to the same environment.

Unknown fields, invalid profiles, missing/non-canonical mount roots, broad roots
and foreign permissions stop the daemon (fail-closed).

## Verification plan (needs separate owner approval)

1. Runtime: Docker Engine ≥27 or Podman ≥5 in the isolated disposable
   `r8a-runtime` WSL2 distro on F:. Docker cert decision 2026-12-23: rootful
   `dockerd` inside that disposable distro (no third-party rootless-extras
   package); Podman rootless endpoint must be passed explicitly.
2. Images: pre-pull by digest (`@sha256:`), sandbox runs `--network none`.
3. Commands: A — `docker compose -f packaging/container/compose.yaml up --build -d`,
   `curl 127.0.0.1:41801/v1/health`, `down`; B/C — plan → approve with exact
   digest → observable `ps`/`inspect` checks.
4. Limits: ≤1 CPU, ≤512 MiB, pids ≤64 per sandbox; one container per run.
5. Cleanup: only containers/volumes created in the run; nothing else touched.
6. Rollback: `docker rm`/`podman rm` of created resources, `compose down -v` for A.
7. Cost: infrastructure only; no paid API/CI.

## Fixture-covered checks

- Both providers: argv flags, `--pull never`, exact CPU, non-root, mount
  rejections (socket, broad root, comma, missing source, symlink), digest scope.
- Lifecycle: atomic create, tombstone, claim/parallel approve, ambiguous create
  → interrupted, restart Executing → interrupted, grant/env mismatch denials,
  observe-only attach/detach, probe without execution, remote endpoint refusal.
