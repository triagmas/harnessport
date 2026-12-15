# R8a — local container runtimes: implementation evidence

## Scope and baseline

- Issue #18, branch `impl/r8a-local-containers`, base master `1e7a699`.
- One branch / one PR, T0–T6. R1–R7 untouched; no native agent, Docker/Podman
  installation, native config or secret change; no real container mutation or
  `exec` was executed.

## Environment audit (T0)

- WSL: `docker` and `podman` — not found in `PATH`.
- Windows: `docker`/`podman` commands and `com.docker.service` — not present.
- Disk: `F:` 60 GiB free (94% used), `/` 819 GiB free.
- Consequence: actual runtime smoke for scenarios A/B/C is **BLOCKED / NOT
  VERIFIED**; fixture contract coverage is the shipped evidence. The exact
  owner-approval plan is in `docs/R8A_CONTAINERS.md`.

## Implemented (T1–T5)

- `harnessport-runtimes`: runtime availability matrix (PATH lookup only, we
  never start the runtime), `ExecutionProfile` + `MountPolicy` validation
  (digest-pinned image, non-root, `network=none` implied, CPU/RAM/PIDs limits,
  mounts only in `/workspace`/`/data` under operator allowlist, docker/podman
  socket, `/proc`, `/sys`, `/dev`, `/run/user` rejected), exact argv plan
  builders for create/start/inspect/stop/remove/probe on both providers, and a
  `ContainerExecutor` contract. `ApprovalGatedExecutor` never mutates anything:
  it returns `APPROVAL_REQUIRED` with the exact command line.
- `harnessport-protocol`: additive `APPROVAL_REQUIRED` error code; schema
  snapshots regenerated.
- `harnessport-core/r8a`: durable ownership record (`r8a-owned.json`, atomic
  replace, restart marks `created`/`running` as `interrupted`), external
  observe attachments with `lifecycle_untouched`, ExecutionProfile list,
  idempotent sandbox creation by `request_key`, owner-scoped stop/remove, and
  grants (`container.probe`, `container.attach`, `sandbox.create`,
  `sandbox.stop`, `sandbox.remove`) scoped by environment/container/Task.
- API: `/v1/runtime-providers`, `/v1/runtimes/{kind}/containers`,
  `/v1/containers/{id}/probe-plan`, `/v1/containers/{id}/attach`,
  `/v1/execution-profiles`, `/v1/sandboxes` (+ `/{id}`, `/{id}/stop`);
  see `docs/R8A_API.md`.
- Scenario A recipe: `packaging/container/Dockerfile`, `entrypoint.sh`,
  `compose.yaml` (non-root 65532, read-only rootfs, cap-drop ALL,
  no-new-privileges, tmpfs `/tmp`, named state volume, no host home/socket
  mounts); loopback-only bind inside the container.

## Verification (Linux, code SHA `b16842e`)

Commands with their own exit codes (no pipe masking):

- `cargo test --workspace` → **rc 0**, 315 passed, 0 failed (`/tmp/r8a-t18.log`).
- `cargo clippy --workspace --all-targets -- -D warnings` → **rc 0**.
- `cargo fmt --all -- --check` → **rc 0**.
- **Linux-only** Node/OCR results, measured on `08857a8` and not re-run later
  (the delta `08857a8..5b4a138` is test-only: secure temp dir for the Windows
  smoke): `node --test adapters/… tools/scan-secrets.test.mjs` → **84/84**;
  `node daemon/test/catalog.mjs` → **8/8**; `node tools/scan-secrets.mjs --ocr`
  → no token/key matches (tracked files).
- Windows Node adapters are recorded separately in the Windows section at
  `b16842e` (`NODE_EXIT=0`, 81 passed, 0 failed, 2 skipped); they are not part
  of the Linux 84/84 / 8/8 numbers above.

New R8a tests:

- `harnessport-runtimes` lib: profile rejections (root, unpinned image, socket
  mount), create argv isolation flags for both providers, restart recovery.
- `crates/harnessport-core/tests/r8a_api.rs`: auth, provider matrix,
  grant-denied attach, observe-only attach/detach, probe plan with no executor
  call, idempotent create + profile conflict, create boundary smoke (not a
  regression detector), approval gating with exact plan,
  approve executes the saved plan exactly once and updates ownership
  (`planned → running`), wrong digest and replay refusals, missing
  `sandbox.approve` grant, restart → `interrupted`, root-profile rejection.
- `harnessportd` lib: operator config loader (valid config, default-gated and
  explicit `allow_real_execution`, root profile/unknown field/foreign
  permission fail-closed).

## Windows gate on the requested intermediate SHA `35a6ae7`

Executed in a separate detached worktree
(`.dsh-worktrees/worktree/impl/r8a-gate-35a6ae7`, HEAD `35a6ae7`) to gate exactly
that commit, before the per-sandbox approve serialization:

- `F:\_tmp\r5win.ps1` wrapper: `SHA=35a6ae7…`, `WORKSPACE_EXIT=0`,
  `NODE_EXIT=0` (`F:\_tmp\r8a-win-35a6ae7.log`).
- Rust: **246 passed, 0 failed**; Node adapters: **81 passed, 0 failed, 2 skipped**.

The result is recorded for the requested SHA only; it does not substitute for
the gates on the later code SHA.

## Verification (Windows, code SHA `b16842e`)

- `F:\_tmp\r5win.ps1` wrapper: `SHA=b16842e…`, `WORKSPACE_EXIT=0`,
  `NODE_EXIT=0` (`F:\_tmp\r8a-win15.log`).
- Rust: **259 passed, 0 failed**.
- Node adapters: **81 passed, 0 failed, 2 skipped**.

One Windows-only defect found and fixed before the green run: a POSIX socket
path is not `Path::is_absolute` on Windows, so the forbidden-host-path check now
runs before the absolute-path check (both platforms reject the docker/podman
socket).

## Approval-путь и operator-конфигурация (реализовано)

- `POST /v1/sandboxes` только планирует: durable запись `planned`, точный
  `plan_digest`; ни один runtime-вызов не выполняется.
- `POST /v1/sandboxes/{id}/approve` (grant `sandbox.approve`, Task-scope)
  исполняет ровно план, соответствующий `action` (`create`/`stop`/`remove`):
  digest сверяется, create идёт как `create`+`start` (`planned → created →
  running`), stop — `created/running → stopped`, remove — удаление owned
  контейнера и записи; повторный/чужой digest отклоняется до исполнения.
- Approve атомарно захватывает запись через state `executing` под общим std
  Mutex; параллельный approve получает `409`, отказ executor-а (APPROVAL_REQUIRED)
  возвращает запись в прежнее состояние. Один per-sandbox tokio lock оказался
  недостаточен: Windows-гейт на `eeb4857` воспроизвёл двойное исполнение
  (`ctr-1`/`ctr-2`), после чего добавлен атомарный claim (коммит `9727685`).
  Регрессия `r8a_concurrent_approve_executes_once` проверяет записанные вызовы
  executor-а: ровно create+start.
- `POST /{id}/stop` и `DELETE /{id}` только планируют и возвращают
  `plan`+`plan_digest`; предупреждение `harnessportd` и docs описывают одну и ту
  же политику: каждая контейнерная мутация — только через approve.
- `--r8a-config <json>`: `mount_roots`, `profiles`, `grants`,
  `allow_real_execution`; неизвестные поля/невалидные профили/чужие permissions —
  fail-closed. При `allow_real_execution=true` используется `OperatorExecutor`
  (argv без shell, timeout 120s, ≤1 MiB), иначе `ApprovalGatedExecutor`, и
  approve возвращает `APPROVAL_REQUIRED`.

## Closure P1-01/02/03 (code `e551a6e`)

- **P1-01:** create = atomic lookup+insert+persist; request-key tombstones block
  recreation; approve claims `executing` under the shared lock; ambiguous
  executor outcome (timeout/lost response/foreign action/no container id) →
  `interrupted`, never auto-retried; container id persisted before start; policy
  rechecked before start; `created/running/executing` recovery → `interrupted`
  with owner PID/start guard; per-sandbox lock map removed.
- **P1-02:** ownership persists environment, runtime, pinned local endpoint,
  profile fingerprint, Task and request key; all checks use stored identity
  (body environment mismatch is refused); canonical length-delimited digest over
  scope+argv; create re-checks `sandbox.create`; attach/probe accept exact id
  only, reject non-local endpoints; plans bound via `-H`/`--url`; scoped
  list/get; writable mounts need `sandbox.mount_write`.
- **P1-03:** mount sources must exist, be absolute, symlink-free, comma-free,
  outside broad roots and canonicalize under an operator root; `--pull never`;
  exact millisecond CPU formatting; strict numeric `uid[:gid]`; real executor
  declares `requires_runtime` and approve fails closed with `501` when the CLI
  is absent; scenario docs now state A = recipe only, B = fixtures only,
  C = observe/probe plan only.
- **Tests:** 16 `r8a_api` cases; concurrent create runs on a 4-worker runtime
  with a server-side barrier before the ownership lock (one insert + one replay),
  concurrent approve is multi-threaded with recorded executor calls, ambiguous create, environment substitution, writable
  mount grant, remote endpoint, stop/remove approve, recovery) + unit tests for
  broad/comma/missing mounts and `executing` recovery.

## Mutation check of the create-race test (negative result)

Requested check: does the concurrency regression fail if lookup and insert are
split into two critical sections? Experiment on the local closure commit:

- split into two `Mutex` sections (check, release, insert) → test **passed**;
- same split with `tokio::task::yield_now()` between the sections → test
  **passed**.
- Cause: each critical section is still serialized; both handlers' window never
  overlaps. Therefore the test is a **boundary smoke**, not regression
  detection. Atomicity is guaranteed structurally by the single critical
  section; no deterministic regression detector is claimed.
- Barrier seam status: on PR HEAD `c8b862c` the field was production-visible
  (`pub(crate)`) and the setter was `pub fn` (doc-hidden) — i.e. the barrier was
  reachable in a non-test build. Pushed closure (`e6d50fa`, included in
  `08857a8`/`5b4a138`) makes the field, initializer, setter and wait point
  `#[cfg(test)]` + `pub(crate)`; `cargo check -p harnessport-core` passes
  without the symbol, so the barrier is absent from the production API.

## Final safety closure (review №2)

- **Claim covers create+start:** after create the record stays `executing` with
  the persisted container id; competing `stop`/`remove` see `409` while start is
  in flight (deterministic gated-executor test). `created/running/stopped` are
  the only claimable resolved states.
- **Ambiguous start:** timeout/lost response/foreign start action → `interrupted`
  with the container id preserved; a proven pre-dispatch `APPROVAL_REQUIRED`
  leaves `created`. `set_state` now propagates save errors instead of ignoring
  them.
- **Remove revalidates under the lock:** a stale clone cannot delete a newer
  `executing` record; cleanup-only deletion is limited to `planned`/`stopped`
  without container id; `interrupted` without id is kept for reconciliation.
- **Real execution blocked:** `--r8a-config` with `allow_real_execution=true` is
  rejected with `NOT_VERIFIED`; any executor with `requires_runtime` is refused
  with `501` before dispatch (create and start), so zero process calls occur.
  Plans/fixture executor are unchanged.
- **Tests:** recorder asserted in the concurrent-approve test (`create`+`start`
  exactly once); new gated-executor handshake, ambiguous-start and
  blocked-real-executor tests (19 `r8a_api` cases total).

## Closure №3 (code `b16842e`)

- Successful `start` must return the owned container id: foreign or missing id
  → `interrupted` with the original owned id preserved (targeted regression for
  both cases).
- `r8a_concurrent_approve_executes_once` directly asserts recorded
  `create`+`start` exactly once and the matching container id.
- The out-of-scope handshake tweak (`notify_one`/timeouts in the start-in-flight
  test) was reverted in `b16842e`; the PR carries exactly the two authorized
  fixes. Known limitation: that helper test retains `notify_waiters()` and an
  unbounded wait, deferred to a separate approved change.
- Real execution remains blocked; no other components changed.

## Не реализовано / не проверено (явно)

- Реальное исполнение approve-пути на docker/podman: на хосте нет runtime,
  поэтому **NOT VERIFIED**; fixtures проверяют исполнение, переходы ownership и
  отказ по digest.
- Reconciliation с ручным исполнением вне Core (оператор запустил argv сам)
  отсутствует: ownership меняется только через approve Core.
- `stop`/`remove` исполняются тем же approve-путём; в дефолтной конфигурации
  approve возвращает `APPROVAL_REQUIRED`, реально — только при
  `allow_real_execution=true`.
- Task existence/registry lookup не реализован: Task scope проверяется только
  по сохранённым grant/Task id. Reconciliation `interrupted`-записи вручную;
  автоматического пере-исполнения нет.

## Not verified / limits

- Actual docker/podman discovery, create/start/stop/remove, `exec` probe, and
  scenario A/B/C smoke: **NOT VERIFIED — BLOCKED** on this host.
- Docker Desktop host-network behavior and Windows/WSL daemon de-duplication:
  not claimed.
- Containerized native engine provisioning, MCP inside containers, remote
  endpoints (R8b), frontend (R9): not implemented/started.
- Registry is not a transaction; ownership file is atomic-replace, not a DB
  transaction.


## Final integration (post-merge, master)

- Squash merge PR #19 → master `6da9341` (2026-12-15, review №4 ACCEPTED,
  limited scope: planning/fixture foundation). Verified PR head
  `7c34975a1ff4fff135162053c185856826f10d80`; code SHA `b16842e`; branch
  `impl/r8a-local-containers` retained (not deleted).
- Post-merge gates on `6da9341` (Linux): `cargo test --workspace` → **rc 0**,
  315 passed, 0 failed; clippy/fmt rc 0; `node --test …` 84/84; catalog 8/8.
- Post-merge gates on `6da9341` (Windows wrapper): Rust **259 passed, 0 failed**,
  Node **81 passed, 0 failed, 2 skipped**, `WORKSPACE_EXIT=0`, `NODE_EXIT=0`
  (`F:\_tmp\r8a-post-win.log`).
- OCR: on a tracked-tree archive of `6da9341` → rc 0, no token/key matches
  (3 screenshots). Running OCR in the master checkout returns rc 2 because the
  scanner intentionally walks nested worktree `target/` artifacts >8 MiB
  (pre-existing, preserved per owner instruction); no findings.
- Real Docker/Podman execution remains blocked; runtime gate (A/B/C, native
  runtime, Task registry integration, cross-process reconciliation) stays open
  in Issue #18. **Not full R8a completion.**
