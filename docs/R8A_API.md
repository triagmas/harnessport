# R8a — local container runtimes API

Status: **PR #22 merged in master 2026-12-30 (squash `cd2cb332`, PR HEAD
`5478762`) as limited fixture/source acceptance**: T3 fixture implementation,
T4 container recipe (source-only), T5 shipped-daemon portable fixture
integration and T6 evidence/report are recorded; no real runtime operation was
executed: native gate **BLOCKED / NOT VERIFIED** and requires separate owner
approval. Fixture coverage is not native evidence. Production real execution
remains **default-deny**; the limited `runtime_test_mode` is **NOT production
certification**. Issue #18 remains OPEN. R8b was delivered separately (PR #24,
merged 2026-12-31 in limited fixture/source scope); R9 is a separate opt-in UI
merged in limited scope as PR #30 (browser/visual acceptance **NOT VERIFIED**).
The unmerged `impl/core-hardening` branch (Issue #31) adds fixture-tested
recovery/replay/authorization hardening only; it does not certify real runtime
execution or close Issue #18.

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
- Before every stop/remove mutation, Core runs a bounded container-only
  `inspect --type container --format ...` through the executor and requires the
  returned full 64-hex container ID to equal the durable receipt and the
  ownership labels (`harnessport.owner=core`, `harnessport.sandbox=<request_key>`)
  to match. Mismatch or timeout restores the previous state and dispatches no
  mutation.
- `GET /v1/sandboxes/{id}/inspect?environment_id=…` performs the same owned
  inspect read-only under a scoped `container.inspect` grant; it never mutates
  ownership or state.
- On restart, `running`/`created`/`executing` records become `interrupted`;
  `stopped` records stay `stopped`. Mutating routes require either the current
  owner process identity or an orphaned record (owner PID dead or reused with a
  different process start time) in `planned`/`stopped`/`interrupted`. A new Core
  never adopts a live foreign owner (PID alive with matching start) — `409`
  before any inspect/stop/remove. `POST /v1/sandboxes/{id}/reconcile` (grant
  `sandbox.reconcile`) adopts an `interrupted` record or an orphaned `stopped`
  record only after a bounded matching owned inspect; only
  `running`/`exited`/`stopped`/`created` map to a state, anything else stays
  `interrupted`; a post-await recheck refuses concurrent changes. An orphaned
  stopped record with a durable container id can also be removed directly: the
  remove plan still requires approve and the bounded owned inspect runs before
  `remove`. A planned/stopped record without a container id remains a
  cleanup-only delete (no runtime call).
- Core holds an exclusive OS lock (`core.lock`) on its state directory for its
  lifetime; Unix `Drop` explicitly releases `flock` with `LOCK_UN` (Windows
  uses `UnlockFileEx`) so a fork-inherited descriptor copy cannot keep the lock
  held after the Core's own descriptor closes. A second Core for the same state
  is rejected with typed `CONFLICT` before token/registry/R8a state mutation,
  and unsupported platforms fail closed. The shipped daemon validates all
  operator configs and reserves its loopback listener before state, config or
  child-process setup; a busy port or invalid config exits without side
  effects. R8a config is strict (`deny_unknown_fields`); validation happens
  before `CoreState::new` mutates any state.
- Task lifecycle: `create` requires the referenced R7 Task to exist, belong to
  the same environment, and not be in a terminal state (`completed`, `failed`,
  `canceled`, `disconnected`, `unknown`). Completing a Task after create does
  not block stop/remove cleanup. The sandbox has a separate Container
  environment ref (`container://<runtime>/<request_key>`); executing an engine
  Task inside the sandbox remains not integrated.
- `ExecutionProfile`: digest-pinned image, numeric non-root uid[:gid],
  `network=none`, `--pull never`, cap-drop ALL, no-new-privileges, PIDs/CPU/RAM
  limits (CPU formatted with exact millisecond precision), optional `command`
  (≤16 args, each ≤256 chars, no control chars; appended after the pinned
  image). Mounts must exist, must not be symlinks, must not contain `,` or
  `..`, must not be broad roots, must canonicalize inside an operator root, and
  target only `/workspace` or `/data`; writable mounts additionally require
  `sandbox.mount_write`. Operator `allowed_roots` are validated at config load
  and profile validation: broad roots (`/`, `/home`, `/root`, `/etc`, `/usr`,
  `/var`, `/var/run`, `/run`), traversal/commas, control characters, relative
  paths and a canonical root that resolves outside its checked path are
  rejected (`403`). Mounts whose source is a runtime socket (standard or
  effective env endpoint, including `/run/user/<uid>/…`), a canonical/symlink
  alias of it, a directory containing it, or any socket/FIFO/device are
  rejected (`403`).
- `task_id` on sandbox create is validated against the R7 Task Registry: the
  Task must exist (`404`), belong to the same environment (`400`) and not be
  terminal (`409`).

## Routes

| Method | Path | Purpose |
|---|---|---|
| GET | `/v1/runtime-providers` | Docker/Podman availability (PATH lookup only) |
| GET | `/v1/runtimes/{docker\|podman}/containers` | sanitized external inventory |
| GET | `/v1/runtimes/{docker\|podman}/containers/{id}` | sanitized candidate detail (exact id, observed inventory) |
| POST | `/v1/containers/{id}/probe-plan` | exact read-only probe plan (only running, exact id, local endpoint) |
| POST/DELETE | `/v1/containers/{id}/attach` | observe-only attach/detach (lifecycle untouched) |
| GET | `/v1/execution-profiles` | configured profiles + mount roots |
| POST | `/v1/sandboxes` | plan an owned sandbox (atomic, idempotent by `request_key`) |
| GET | `/v1/sandboxes?environment_id=…` | scoped list |
| GET | `/v1/sandboxes/{id}?environment_id=…` | scoped read |
| GET | `/v1/sandboxes/{id}/inspect?environment_id=…` | read-only owned inspect (`container.inspect` grant) |
| POST | `/v1/sandboxes/{id}/stop` | stop plan (approve required) |
| DELETE | `/v1/sandboxes/{id}` | remove plan / cleanup of unstarted record |
| POST | `/v1/sandboxes/{id}/approve` | execute exact plan (`action`: create/stop/remove) |
| POST | `/v1/sandboxes/{id}/reconcile` | adopt `interrupted` or orphaned `stopped` after matching owned inspect (`sandbox.reconcile` grant) |

## Errors

`401` no token; `403` missing grant, environment mismatch, mount/socket policy,
or `APPROVAL_REQUIRED` (body contains the exact plan); `409` state/idempotency/
ownership conflict, terminal Task, or tombstone; `501` runtime/profile
unsupported, runtime not installed, production certification absent, or
test-mode identity/plan validation failure (`NOT_VERIFIED`, zero mutation calls
for pre-dispatch refusals); `400` invalid input; `422` unknown request fields
(`#[serde(deny_unknown_fields)]` rejects caller-supplied executable/argv/image/
endpoint/path/socket fields); `504` bounded executor or inspect timeout
(pre-inspect timeout restores state and dispatches no mutation; post-dispatch
timeout marks `interrupted`).

## Known limits (not implemented)

- Production runtime certification is not implemented; production real
  execution remains blocked. `runtime_test_mode` is disposable-test-only and is
  not certification or evidence of production enforcement.
- Residual TOCTOU between `info` identity verification and each CLI mutation;
  no daemon-side fencing.
- Task existence/registry/terminal-state checks are validated at sandbox create
  and cleanup is allowed after Task completion; executing an engine Task inside
  the sandbox and full Task-lifecycle coupling remain not integrated (native
  Task-in-container E2E NOT VERIFIED).
- Reconciliation is bounded and conservative: it needs a durable container id,
  a matching owned inspect and a current or dead owner; an interrupted record
  without a container id, or with an unknown inspect state, still requires a
  new plan (`request_key`) and manual operator action. Post-restart reclaim of
  orphaned `stopped` records is fixture-tested only; no real runtime operation
  was verified.
- R8a does not emit a dedicated container/sandbox event payload yet. Task-scoped
  authorization uses the existing R7 Task registry binding; the R8a event
  stream is **NOT IMPLEMENTED / NOT VERIFIED**.
- Probe execution remains plan-only: `/v1/containers/{id}/probe-plan` returns an
  exact plan and never runs `exec`; explicit probe execution is **NOT
  IMPLEMENTED / NOT VERIFIED**.
- Containerized scenario A is a recipe with source-level contract tests only;
  Docker image build/run, Docker Desktop host-network, Windows/macOS host
  loopback and Windows/WSL daemon de-duplication are **NOT VERIFIED**.
- Bounded execution is implemented with configurable `inspect_timeout` (15 s)
  and `execution_timeout` (120 s) in `R8aConfig`; a real runtime's behavior
  under those bounds is fixture-tested only and **NOT VERIFIED** natively.
