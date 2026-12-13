# R8a — local container runtimes API

Status: **implementation + fixture gate only**. Actual Docker/Podman A/B/C was
not executed on this host (no runtime installed): native gate **BLOCKED /
NOT VERIFIED**. Fixture coverage is not a native evidence.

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
  limits (CPU formatted with exact millisecond precision). Mounts must exist,
  must not be symlinks, must not contain `,` or `..`, must not be broad roots,
  must canonicalize inside an operator root, and target only `/workspace` or
  `/data`; writable mounts additionally require `sandbox.mount_write`.
- The real executor reports `requires_runtime`; approve refuses it with `501`
  before any process call. Real execution is blocked until runtime certification;
  the default executor always returns `APPROVAL_REQUIRED`.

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

- Task existence/registry lookup is not performed: Task scope is enforced only
  against granted Task ids stored in ownership/grants.
- No reconciliation of an `interrupted` record: operator must supply a new plan
  (new `request_key`) after manual inspection.
- Containerized scenario A is a recipe only; Docker Desktop host-network and
  Windows/WSL daemon de-duplication are not claimed.
