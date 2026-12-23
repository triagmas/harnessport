# R8a — local container runtimes API

Status: **planning/fixture foundation + T2 certification enablement code**.
T1 created the isolated `r8a-runtime` environment on F: with packages, but no
container or real runtime mutation has been executed: native gate **BLOCKED /
NOT VERIFIED** until T3–T5 with separate owner approval. Fixture coverage is not
native evidence.

## Security invariants

- Read-only inventory never executes `exec/start/stop`; raw inspect/env/mount
  data is never returned.
- Every container mutation (`create`, `stop`, `remove`) is two-phase: the API
  builds an exact plan + `plan_digest`; execution happens only via
  `POST /v1/sandboxes/{id}/approve` with the matching digest and `action`.
- The digest is canonical (length-delimited) over: runtime, action, environment,
  pinned endpoint, Task, `request_key`, profile fingerprint, container id and
  every argv element. A plan that differs in any field is refused before
  dispatch.
- Owned sandbox stores immutable identity: environment, runtime, local endpoint,
  profile fingerprint, Task, request key. Authorization uses the stored values;
  a caller-supplied environment that differs is refused.
- Only local endpoints are accepted (`unix:///…`, `npipe:////…`); each plan is
  bound to the endpoint via `-H`/`--url`. Remote endpoints are rejected.
- Create is atomic (lookup + insert + persist under one lock); a removed
  resource leaves a request-key tombstone, so the same key cannot silently
  recreate it. Approve claims the record as `executing` under the shared lock;
  a concurrent approve gets `409`.
- Ambiguous executor outcome (timeout, lost response, foreign action, missing
  container id) marks the sandbox `interrupted` and is never retried
  automatically. Only a proven pre-dispatch refusal (`APPROVAL_REQUIRED`) rolls
  the claim back.
- On restart, `running`/`created`/`executing` records become `interrupted`;
  operation additionally requires the same owner process identity, so a new Core
  does not adopt them.
- `ExecutionProfile`: digest-pinned image, numeric non-root uid[:gid],
  `network=none`, `--pull never`, cap-drop ALL, no-new-privileges, PIDs/CPU/RAM
  limits (CPU formatted with exact millisecond precision), optional `command`
  (appended to argv after the image). Mounts must exist, must not be symlinks,
  must not contain `,` or `..`, must not be broad roots, must canonicalize
  inside an operator root, and target only `/workspace` or `/data`; writable
  mounts additionally require `sandbox.mount_write`.
- `task_id` on sandbox create is validated against the R7 Task Registry: the
  Task must exist (`404`) and belong to the same environment (`400`).
- The real executor reports `requires_runtime`; approve refuses it with `501`
  before any process call unless operator config carries `runtime_certification`
  matching the sandbox runtime and effective local endpoint. A certified
  executor re-checks runtime kind, pinned endpoint and daemon id (`info
  --format {{.ID}}`) before every mutation; mismatch is `501` with zero
  mutation calls. Default config remains `ApprovalGatedExecutor`
  (`APPROVAL_REQUIRED`); this is not runtime PASS evidence.

## Routes

| Method | Path | Purpose |
|---|---|---|
| GET | `/v1/runtime-providers` | Docker/Podman availability (PATH lookup only) |
| GET | `/v1/runtimes/{docker\|podman}/containers` | sanitized external inventory |
| POST | `/v1/containers/{id}/probe-plan` | exact read-only probe plan (only running, exact id, local endpoint) |
| POST/DELETE | `/v1/containers/{id}/attach` | observe-only attach/detach (lifecycle untouched) |
| GET | `/v1/execution-profiles` | configured profiles + mount roots |
| POST | `/v1/sandboxes` | plan an owned sandbox (atomic, idempotent by `request_key`) |
| GET | `/v1/sandboxes?environment_id=…` | scoped list |
| GET | `/v1/sandboxes/{id}?environment_id=…` | scoped read |
| POST | `/v1/sandboxes/{id}/stop` | stop plan (approve required) |
| DELETE | `/v1/sandboxes/{id}` | remove plan / cleanup of unstarted record |
| POST | `/v1/sandboxes/{id}/approve` | execute exact plan (`action`: create/stop/remove) |

## Errors

`401` no token; `403` missing grant, environment mismatch, or
`APPROVAL_REQUIRED` (body contains the exact plan); `409` state/idempotency/
ownership conflict or tombstone; `501` runtime/profile unsupported or runtime
not installed; `400` invalid input; `504` executor timeout after dispatch
(record becomes `interrupted`).

## Known limits (not implemented)

- Task existence/registry lookup is validated at sandbox create; executing an
  engine Task inside the sandbox and Task-lifecycle coupling remain not
  integrated (native Task-in-container E2E NOT VERIFIED).
- No reconciliation of an `interrupted` record: operator must supply a new plan
  (new `request_key`) after manual inspection.
- Containerized scenario A is a recipe only; Docker Desktop host-network and
  Windows/WSL daemon de-duplication are not claimed.
