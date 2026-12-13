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

## Verification (Linux, code SHA `b3d9763`)

Commands with their own exit codes (no pipe masking):

- `cargo test --workspace` → **rc 0**, 296 passed, 0 failed.
- `cargo clippy --workspace --all-targets -- -D warnings` → **rc 0**.
- `cargo fmt --all -- --check` → **rc 0**.
- `node --test adapters/… tools/scan-secrets.test.mjs` → **84/84**.
- `node daemon/test/catalog.mjs` → **8/8**.
- `node tools/scan-secrets.mjs --ocr` → no token/key matches (tracked files).

New R8a tests:

- `harnessport-runtimes` lib: profile rejections (root, unpinned image, socket
  mount), create argv isolation flags for both providers, restart recovery.
- `crates/harnessport-core/tests/r8a_api.rs`: auth, provider matrix,
  grant-denied attach, observe-only attach/detach, probe plan with no executor
  call, idempotent create + profile conflict, approval gating with exact plan,
  restart → `interrupted`, root-profile rejection.

## Verification (Windows, code SHA `b3d9763`)

- `F:\_tmp\r5win.ps1` wrapper: `SHA=b3d9763…`, `WORKSPACE_EXIT=0`,
  `NODE_EXIT=0` (`F:\_tmp\r8a-win2.log`).
- Rust: **240 passed, 0 failed**.
- Node adapters: **81 passed, 0 failed, 2 skipped**.

One Windows-only defect found and fixed before the green run: a POSIX socket
path is not `Path::is_absolute` on Windows, so the forbidden-host-path check now
runs before the absolute-path check (both platforms reject the docker/podman
socket).

## Не реализовано в R8a (явно)

- Исполнение согласованного плана: production `ApprovalGatedExecutor` всегда
  возвращает `APPROVAL_REQUIRED`; approve-маршрута и применения результата к
  ownership-файлу нет, sandbox остаётся `planned`. Внешнее ручное выполнение
  argv не наблюдается Core (reconciliation отсутствует). Сценарий B в части
  реального lifecycle — UNIMPLEMENTED.
- Operator-конфигурация R8a (profiles/grants/mount roots) в `harnessportd`
  пока не задаётся CLI/env: конфиг выставляется только программно (state setter);
  для реального развёртывания нужен отдельный operator-путь.

## Not verified / limits

- Actual docker/podman discovery, create/start/stop/remove, `exec` probe, and
  scenario A/B/C smoke: **NOT VERIFIED — BLOCKED** on this host.
- Docker Desktop host-network behavior and Windows/WSL daemon de-duplication:
  not claimed.
- Containerized native engine provisioning, MCP inside containers, remote
  endpoints (R8b), frontend (R9): not implemented/started.
- Registry is not a transaction; ownership file is atomic-replace, not a DB
  transaction.
