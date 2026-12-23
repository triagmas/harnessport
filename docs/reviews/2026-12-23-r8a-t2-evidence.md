# R8a-runtime — T1/T2 evidence (runtime certification enablement)

## Baseline and decisions

- Baseline master: `bf993c5` (after PR #19 squash `6da9341`).
- Branch: `impl/r8a-runtime` (follow-up PR, not merged; R8b/R9 not started).
- Owner approvals: T1 environment provisioning (2026-12-23); T2 implementation
  (2026-12-23); Docker decision: rootful `dockerd` inside the isolated
  disposable WSL2 distro `r8a-runtime` on F: (no third-party rootless-extras
  installed). `HARNESSPORT_DOCKER_SOCKET` still lets an operator point Docker
  at another local socket without code change.
- Real execution in Core remains blocked by default; no real container was
  created/started/stopped/removed; no Docker/Podman daemon was started for T2.

## T1 environment (created earlier, on F:)

- Dedicated WSL2 distro `r8a-runtime`: VHDX
  `F:\WSL\r8a-runtime\ext4.vhdx` (~2.2 GiB), Ubuntu 24.04 LTS, systemd PID1,
  cgroup2, user namespaces working.
- Rootfs: official Ubuntu cloud-image WSL rootfs
  `ubuntu-noble-wsl-amd64-wsl.rootfs.tar.gz`, sha256
  `8251e27ffff381a4af5f41dcb94d867de3e0d9774a9241908ab34555d99315ea` verified.
- Packages (apt Ubuntu 24.04): podman 4.9.3, docker.io 29.1.3,
  docker-compose-v2 2.40.3, crun 1.14.1, runc, fuse-overlayfs 1.13,
  uidmap 4.13, slirp4netns 1.2.1.
- Findings: `docker.io` has no `dockerd-rootless.sh`; apt auto-started/disabled
  `docker.service`, `docker.socket`, `podman.socket`, `podman.service` were
  stopped and disabled; distro stopped after T1; rootfs tarball and temp logs
  removed; `/mnt/f/_tmp` has no leftover r8a/ocr files (checked).
- Native Windows runtime: absent; Windows-side gate requires an explicit
  exception for Windows binaries/dirs on C: or an F-only method. Not executed
  in T2.

## T2 implementation (code SHA `99726b4`)

- `crates/harnessport-runtimes/src/lib.rs`
  - `CertifiedRuntimeExecutor`: operator-configured certification executor.
    Before every mutation it runs `<runtime> info --format {{.ID}}` against the
    pinned local endpoint (`-H`/`--url`), verifies status 0 and exact
    `daemon_id`; plan runtime/endpoint mismatch fails `NOT_VERIFIED` before any
    runtime call. Then executes the exact approved argv via `OperatorExecutor`.
  - `ExecutionProfile.command` (optional, default empty): bounded argv
    (≤16 args, each ≤256 chars, no control chars) appended after the pinned
    image in `sandbox_create_argv`.
  - Docker local endpoint override: `HARNESSPORT_DOCKER_SOCKET` (non-Windows)
    accepted only if local unix endpoint; invalid/remote fails closed.
    `CliRuntimeProvider::with_docker_endpoint` uses explicit endpoint for
    discovery/identity.
- `crates/harnessportd/src/lib.rs` / `main.rs`
  - `R8aConfigFile` gains `runtime_certification` (deny_unknown_fields):
    `runtime` docker|podman, `endpoint` must equal effective local endpoint,
    `daemon_id` non-empty safe id, `acknowledge_disposable_environment: true`.
    `allow_real_execution=true` without it remains rejected `NOT_VERIFIED`;
    certification without allow_real_execution is rejected; executor becomes
    `CertifiedRuntimeExecutor`; default remains `ApprovalGatedExecutor`.
  - Inventory/doctor/daemon wiring passes `HARNESSPORT_DOCKER_SOCKET` via
    `refresh_inventory_with_runner(..., docker_endpoint)` and
    `doctor_report_with_runner(..., docker_endpoint)`.
- `crates/harnessport-core/src/r8a.rs`
  - `R8aConfig.certification: Option<RuntimeCertification>`.
  - `real_execution_gate`: requires matching certification runtime + stored
    sandbox endpoint before claim and again before start on create; mismatch or
    missing certification is `501` before dispatch (zero calls).
  - `POST /v1/sandboxes` validates `task_id` against the R7 Task Registry:
    missing task → `404`, task from another environment → `400`; stored task id
    remains part of digest/ownership.
- Docs: `docs/R8A_API.md`, `docs/R8A_CONTAINERS.md` updated.

## Tests added/updated

- runtimes unit tests: certified executor daemon-id mismatch blocks with only
  `info` call; matching id runs `info` + exact plan; endpoint/kind mismatch
  zero calls; profile command validation and argv order; provider injected
  Docker endpoint; `HARNESSPORT_DOCKER_SOCKET` env local-only test.
- daemon unit tests: valid certification enables only certified executor;
  missing ack/endpoint mismatch/bad runtime/bad daemon id/cert without allow/
  unknown field rejected.
- core unit test: `real_execution_gate` matrix.
- `r8a_api` integration: task registry missing/foreign/valid scope; certified
  docker endpoint allows approve (create+start exactly once); mismatched
  certification returns `501` with zero calls and `Planned` unchanged; existing
  `r8a_real_executor_is_blocked_before_any_call` still blocked.

## Gates on code SHA `99726b4` (Linux)

| Check | rc | Result |
|---|---|---|
| `cargo test --workspace` | 0 | **326 passed, 0 failed** (`/tmp/r8a-t2-test2.log`) |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 | `/tmp/r8a-t2-clippy2.log` |
| `cargo fmt --all -- --check` | 0 | clean |
| Node harness tests (`node --test adapters/… tools/scan-secrets.test.mjs`) | 0 | **84 passed, 0 failed** |
| `node daemon/test/catalog.mjs` | 0 | `CATALOG OK (8/8)` |

- OCR gate not re-run in T2 (docs-only edits; no new binary assets). Previous
  master `bf993c5` archive scan was rc 0 with no matches; master checkout OCR
  remains rc 2 due to pre-existing nested worktree `target/` >8 MiB (not
  deleted), tracked-tree archive is authoritative.
- Windows Rust/Node gates: **NOT RUN in T2** — running the wrapper uses
  `powershell.exe` on C:, which needs explicit owner exception under the
  F:-only rule. Status: BLOCKED/NOT VERIFIED, not PASS.
- Real Docker/Podman A/B/C: **NOT RUN — BLOCKED / NOT VERIFIED**; T2 is code +
  fixture evidence only. Issue #18 stays open.

## Rollback

- Revert commits on `impl/r8a-runtime` (branch contains `e15a244`, `6bb1698`,
  `99726b4`, plus this docs commit). No containers/images/volumes created; no
  daemon left running; `r8a-runtime` distro remains stopped on F: for T3;
  nothing was deleted on F: or C:.
