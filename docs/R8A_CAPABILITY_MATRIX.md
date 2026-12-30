# R8a capability matrix — 2026-12-30

Legend:

- **Fixture PASS** — hermetic contract/fixture test passed in this branch; not
  native runtime evidence.
- **Source-only PASS** — source-level recipe/contract check passed; image was
  not built/run.
- **BLOCKED / NOT VERIFIED** — requires separate exact owner approval and an
  installed/available runtime; no claim of success.
- **NOT IMPLEMENTED** — no execution path/feature exists.

Global gate status: **Issue #18 remains OPEN**. No real Docker/Podman
container/image operation, no container image build/run and no production
certification was performed on this branch. `runtime_test_mode` is limited to
disposable fixtures and is **NOT production certification**; production
`allow_real_execution=true` remains default-deny (`NOT_VERIFIED`).

## Scenario × runtime × platform

| Scenario | Docker fixture | Podman fixture | Linux native | WSL2 Linux | Windows native | macOS native |
|---|---|---|---|---|---|---|
| A — Core in container (recipe) | Source-only PASS | N/A (Dockerfile/compose use Docker build) | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED |
| B — owned sandbox lifecycle (`create`/`start`/`stop`/`remove`) | Fixture PASS (shipped daemon, fake CLI) | Fixture PASS (shipped daemon, fake CLI) | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED |
| C — external inventory + attach/detach + probe plan (no probe execution) | Fixture PASS (shipped daemon, fake CLI) | Fixture PASS (shipped daemon, fake CLI) | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED |
| C — probe `exec` execution | NOT IMPLEMENTED | NOT IMPLEMENTED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED |
| R8a event payload stream | NOT IMPLEMENTED / NOT VERIFIED | NOT IMPLEMENTED / NOT VERIFIED | NOT IMPLEMENTED / NOT VERIFIED | NOT IMPLEMENTED / NOT VERIFIED | NOT IMPLEMENTED / NOT VERIFIED | NOT IMPLEMENTED / NOT VERIFIED |
| Owned inspect + reconcile | Fixture PASS | Fixture PASS | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED |
| Task terminal-state gate at create | Fixture PASS | Fixture PASS | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED |

## Docker vs Podman provider support

| Capability | Docker | Podman |
|---|---|---|
| Local provider discovery / sanitized inventory | Fixture PASS | Fixture PASS |
| Plan binding (`-H <unix>` / `--url <unix>`) | Fixture PASS | Fixture PASS |
| Create flags (`--network none`, `--pull never`, `--cap-drop ALL`, `--no-new-privileges`, limits, non-root) | Fixture PASS | Fixture PASS |
| Bounded execution timeouts / pre-mutation inspect | Fixture PASS | Fixture PASS |
| Real daemon smoke (A/B/C) | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED (Podman 4.9.3 is installed only as a test candidate, not certified) |
| Production certification | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED |
| Host loopback access for scenario A | Linux/WSL2 override path documented; actual run BLOCKED / NOT VERIFIED | N/A |

## Platform notes

- **Native Linux:** intended target for local Docker/Podman; only fixture tests
  ran in this environment. Host-loopback compose override is documented for
  Linux/WSL2 only and remains unverified.
- **WSL2:** treated as a Linux environment; WSL2/Docker Desktop host-network
  and daemon de-duplication are **NOT VERIFIED**. No WSL distro was started.
- **Windows native:** Rust/Node gates are **NOT RUN / BLOCKED** on this branch
  environment (Linux-only execution). Windows package release gates remain
  required before any platform claim.
- **macOS native:** **NOT VERIFIED**; Docker Desktop host networking differs
  and is not claimed.

## Fixture evidence scope actually executed

- `cargo test -p harnessport-runtimes --lib`
- `cargo test -p harnessport-core` (including `r8a_api` fixture suite)
- `cargo test -p harnessportd` (including `r8a_daemon` and `r8a_packaging`)
- `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`
- Node adapter/scanner tests, `daemon/test/catalog.mjs`, OCR scan
- Exact command lines, versions, exit codes and totals are recorded in
  `docs/reviews/2026-12-30-r8a-t3-t6-evidence.md`.

No fabricated runtime PASS: every native/real-runtime cell above remains
BLOCKED / NOT VERIFIED or NOT IMPLEMENTED.
