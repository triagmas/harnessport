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
(`APPROVAL_REQUIRED`). Real execution is **blocked until runtime certification**:
`--r8a-config` with `"allow_real_execution": true` is rejected at load with
`NOT_VERIFIED`, and any programmatically configured executor that declares
`requires_runtime` is refused with `501` before dispatch (including the start
step after a config change). Availability in PATH is not treated as proof of
capabilities, daemon ownership or enforcement. Plans and the fixture executor
remain available; no runtime call is made by this repository's tests.

## Operator configuration

`harnessportd --r8a-config <json>`:

```json
{
  "mount_roots": ["/mnt/f/_Project"],
  "profiles": [{"id":"sandbox-basic","image":"repo@sha256:<64 hex>","network":"none","cpu_millis":500,"memory_mb":512,"pids":64,"user":"65532:65532","mounts":[],"writable_root":true}],
  "grants": [{"permission":"sandbox.create","environment_id":"env-host"}],
  "allow_real_execution": false  // true отклоняется: real execution BLOCKED
}
```

Unknown fields, invalid profiles, missing/non-canonical mount roots, broad roots
and foreign permissions stop the daemon (fail-closed).

## Verification plan (needs separate owner approval)

1. Runtime: Docker Engine ≥27 (rootless preferred) or Podman ≥5.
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
