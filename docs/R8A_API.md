# R8a — local container runtimes API

Status: **planning/fixture foundation + T2 limited test-mode enablement code**.
T1 created the isolated `r8a-runtime` distro on F: with packages, but no
container or real runtime mutation has been executed: native gate **BLOCKED /
NOT VERIFIED** until T3–T5 with separate owner approval. Fixture coverage is
not native evidence. Production real execution remains **default-deny**; the
limited `runtime_test_mode` is **NOT production certification**.

## Security invariants

- Read-only inventory never executes `exec/start/stop`; raw inspect/env/mount
  data is never returned.
- Every container mutation (`create`, `start`, `stop`, `remove`) is two-phase:
  the API builds an exact plan + `plan_digest`; execution happens only via
  `POST /v1/sandboxes/{id}/approve` with the matching digest and `action`.
- The digest is canonical (length-delimited) over: runtime, action, environment,
  pinned endpoint, daemon id, execution mode, Task, `request_key`, profile
  fingerprint, container id and every argv element. A plan that differs in any
  field is refused before dispatch.
- Owned sandbox stores immutable identity: environment, runtime, local endpoint,
  profile fingerprint, Task, request key, execution mode and (in test mode)
  daemon id. Legacy JSON without the new fields loads as `plan_only` with no
  daemon id and is refused for real execution; it requires a new plan and
  approval. Authorization uses the stored values; a caller-supplied environment
  that differs is refused.
- Production real execution is never enabled by a daemon config in this PR:
  `allow_real_execution=true` is always rejected at load with `NOT_VERIFIED`.
  The separate `runtime_test_mode` object (`environment_id`, runtime,
  effective local endpoint, `daemon_id`,
  `acknowledge_disposable_environment=true`, `acknowledge_not_certified=true`)
  selects `CertifiedRuntimeExecutor` only for future disposable T3–T5 tests
  through the shipped API and is **not** certification. Daemon config load
  requires `environment_id` to equal the actual local runtime provider
  environment (`host_environment_id(current_host())` used by
  `refresh_inventory`); a syntactically valid but foreign ID is rejected
  fail-closed with `400`. Default config remains `ApprovalGatedExecutor`
  (`APPROVAL_REQUIRED`, zero runtime calls).
- Core re-checks stored ownership execution mode/runtime/environment/endpoint/
  daemon id against the active test mode and the executor's pinned identity
  (`runtime_execution_identity`) before every mutation (including the start
  step after create; config changes mid-approve are refused). An executor
  A → B swap or config A → B switch before approve or between create/start →
  `501` before dispatch with zero runtime calls/mutations on B. Mismatch or
  legacy record → `501` before dispatch with zero mutation calls.
- Endpoint validation is one strict canonical validator for Docker/Podman/
  config/plans: absolute local `unix://` socket (no empty/`.`/`..` components,
  no backslash/control/whitespace, ≤256) or canonical local Docker `npipe`;
  remote endpoints, invalid env values and wrong runtime forms fail closed.
  Each plan is bound via exact `-H` (Docker) / `--url` (Podman) prefix.
- `CertifiedRuntimeExecutor` validates before every run: exact executable
  (`docker`/`podman`), mandatory endpoint prefix, action↔subcommand match,
  exact container id for start/stop/rm, no extra lifecycle arguments, and no
  conflicting global selectors (`-H`, `--host`, `--context`, `--url`,
  `--connection`, unknown flags) before the image. Workload arguments after the
  pinned image are not treated as runtime global flags. Then it verifies the
  daemon id via `<runtime> info --format {{.ID}}`, requiring exit status 0,
  non-truncated (`CommandOutput.truncated == false`) output and exact daemon
  id; mismatch, truncation, nonzero exit or runner error → `NOT_VERIFIED`
  with zero mutation calls. Podman fixture paths are covered with a recorder
  (`podman` + `--url`) without invoking native CLI.
- Residual TOCTOU: `info` and the mutation are separate CLI calls on the same
  endpoint; a daemon swapped between them can receive the later call. No
  daemon-side fencing exists; test mode is restricted to the isolated
  disposable environment.
- Create is atomic (lookup + insert + persist under one lock); a removed
  resource leaves a request-key tombstone, so the same key cannot silently
  recreate it. Approve claims the record as `executing` under the shared lock;
  a concurrent approve gets `409`.
- Ambiguous executor outcome (timeout, lost response, foreign action, missing
  container id) marks the sandbox `interrupted` and is never retried
  automatically. Proven pre-dispatch refusal (`APPROVAL_REQUIRED` or
  `NOT_VERIFIED` from validator/identity check) rolls the claim back to the
  previous state without mutation.
- On restart, `running`/`created`/`executing` records become `interrupted`;
  operation additionally requires the same owner process identity, so a new Core
  does not adopt them.
- `ExecutionProfile`: digest-pinned image, numeric non-root uid[:gid],
  `network=none`, `--pull never`, cap-drop ALL, no-new-privileges, PIDs/CPU/RAM
  limits (CPU formatted with exact millisecond precision), optional `command`
  (≤16 args, each ≤256 chars, no control chars; appended after the pinned
  image). Mounts must exist, must not be symlinks, must not contain `,` or
  `..`, must not be broad roots, must canonicalize inside an operator root, and
  target only `/workspace` or `/data`; writable mounts additionally require
  `sandbox.mount_write`. Mounts whose source is a runtime socket (standard or
  effective env endpoint, including `/run/user/<uid>/…`), a canonical/symlink
  alias of it, a directory containing it, or any socket/FIFO/device are
  rejected (`403`).
- `task_id` on sandbox create is validated against the R7 Task Registry: the
  Task must exist (`404`) and belong to the same environment (`400`).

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

`401` no token; `403` missing grant, environment mismatch, mount/socket policy,
or `APPROVAL_REQUIRED` (body contains the exact plan); `409` state/idempotency/
ownership conflict or tombstone; `501` runtime/profile unsupported, runtime not
installed, production certification absent, or test-mode identity/plan
validation failure (`NOT_VERIFIED`, zero mutation calls for pre-dispatch
refusals); `400` invalid input; `504` executor timeout after dispatch (record
becomes `interrupted`).

## Known limits (not implemented)

- Production runtime certification is not implemented; production real
  execution remains blocked. `runtime_test_mode` is disposable-test-only and is
  not certification or evidence of production enforcement.
- Residual TOCTOU between `info` identity verification and each CLI mutation;
  no daemon-side fencing.
- Task existence/registry lookup is validated at sandbox create; executing an
  engine Task inside the sandbox and Task-lifecycle coupling remain not
  integrated (native Task-in-container E2E NOT VERIFIED).
- No reconciliation of an `interrupted` record: operator must supply a new plan
  (new `request_key`) after manual inspection.
- Containerized scenario A is a recipe only; Docker Desktop host-network and
  Windows/WSL daemon de-duplication are not claimed.
