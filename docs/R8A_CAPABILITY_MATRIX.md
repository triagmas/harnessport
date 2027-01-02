# R8a capability matrix — 2026-12-30

Legend:

- **Fixture PASS** — hermetic contract/fixture test passed in this branch; not
  native runtime evidence.
- **Source-only PASS** — source-level recipe/contract check passed; image was
  not built/run.
- **BLOCKED / NOT VERIFIED** — requires separate exact owner approval and an
  installed/available runtime; no claim of success.
- **NOT IMPLEMENTED** — no execution path/feature exists.

Global gate status: **PR #22 merged 2026-12-30 (squash `cd2cb332`) as limited
fixture/source acceptance; Issue #18 remains OPEN**. No real Docker/Podman
container/image operation, no container image build/run and no production
certification was performed. `runtime_test_mode` is limited to disposable
fixtures and is **NOT production certification**; production
`allow_real_execution=true` remains default-deny (`NOT_VERIFIED`). R8b was
delivered separately (PR #24, merged in limited fixture/source scope); R9 is a
separate opt-in UI merged in limited scope as PR #30 (browser/visual acceptance
**NOT VERIFIED**) and does not close or change the R8a runtime gate. The
current unmerged `impl/core-hardening` branch (Issue #31) adds fixture-tested
Core hardening only; no new native runtime evidence. Issue #18 remains OPEN.

## Scenario × runtime × platform

| Scenario | Docker fixture | Podman fixture | Linux native | WSL2 Linux | Windows native | macOS native |
|---|---|---|---|---|---|---|
| A — Core in container (recipe) | Source-only PASS (`r8a_packaging`; image not built/run) | N/A (recipe is Docker build/compose only) | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED |
| B — owned sandbox (`create`/`start`) | Fixture PASS (shipped daemon fake CLI: create+start, GET, inspect, `-H`/flags) | Fixture PASS (shipped daemon fake CLI: create+start, GET, inspect, `--url`/flags, wrong-runtime approve denied) | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED |
| B — `stop`/`remove` | Fixture PASS (plans + approve, pre-mutation inspect, `rm`) | NOT COVERED by Podman fixture | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED |
| B — restart → `interrupted` → reconcile | Fixture PASS (separate shipped-daemon test) | NOT COVERED by Podman fixture (core API reconcile covered provider-independently) | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED |
| C — inventory/detail | Fixture PASS (both-provider inventory in Docker test; Docker detail) | Fixture PASS (podman inventory asserted in Docker test; no Podman detail assertion) | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED |
| C — attach/detach + probe plan | Fixture PASS (shipped daemon fake CLI Docker: attach 200, probe-plan 200, detach 200, observe-only log, wrong-env 403) | Partial negative only (Podman wrong-env attach 403); successful Podman attach/probe-plan/detach NOT COVERED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED |
| C — probe `exec` execution | NOT IMPLEMENTED | NOT IMPLEMENTED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED |
| R8a event payload stream | NOT IMPLEMENTED / NOT VERIFIED | NOT IMPLEMENTED / NOT VERIFIED | NOT IMPLEMENTED / NOT VERIFIED | NOT IMPLEMENTED / NOT VERIFIED | NOT IMPLEMENTED / NOT VERIFIED | NOT IMPLEMENTED / NOT VERIFIED |
| Owned inspect + reconcile | Fixture PASS (inspect route; stop/remove pre-inspect; restart reconcile) | Partial fixture PASS (inspect route only; pre-stop/remove inspect and reconcile NOT COVERED in Podman fixture) | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED |
| Task terminal-state gate at create | Fixture PASS (core API, provider-independent) | Fixture PASS (core API, provider-independent) | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED | BLOCKED / NOT VERIFIED |

**Shipped-daemon fixture mapping (actual tests, no extrapolation):** Docker
covers open inventory (both providers), Docker C attach/probe-plan/detach, full
Docker B lifecycle including stop/remove and restart→reconcile. Podman covers
Podman B create/start/inspect and `--url`/flags, Podman inventory discovery,
and negative wrong-runtime/wrong-env checks; Podman stop/remove,
Podman attach/probe-plan/detach success, and Podman restart/reconcile are
**NOT COVERED** by the shipped-daemon fixture. Scenario A is source-level
recipe contract only, not a runtime fixture.

## Docker vs Podman provider support

| Capability | Docker | Podman |
|---|---|---|
| Local provider discovery / sanitized inventory | Fixture PASS | Fixture PASS |
| Plan binding (`-H <unix>` / `--url <unix>`) | Fixture PASS | Fixture PASS |
| Create flags (`--network none`, `--pull never`, `--cap-drop ALL`, `--no-new-privileges`, limits, non-root) | Fixture PASS (actual fake CLI argv, full flag set) | Fixture PASS (plan full flags; actual fake CLI argv subset checked) |
| Bounded execution timeouts / pre-mutation inspect | Fixture PASS (core API + Docker stop/remove pre-inspect) | Partial (inspect route PASS; pre-stop/remove timeout path NOT COVERED in Podman fixture) |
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
