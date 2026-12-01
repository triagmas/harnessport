# R1 Linux/Windows-first closure — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: use `superpowers:subagent-driven-development` or `superpowers:executing-plans` **for the owner-directed R1 sequencing recorded below**. Track every step with `- [ ]`; do not start R2 from this document.

**Status:** **OWNER-DIRECTED R1 SEQUENCING**, 2026-12-01. Владелец уже зафиксировал Linux/WSL + Windows как текущий фокус и поручил обновить план; **повторное утверждение этого порядка не требуется**. Это не ретроактивный PASS, не разрешение на merge и не начало R2. Кодовые работы — только в рамках Issue #2 и утверждённого R1.

**Goal:** Close R1 Rust Core / Plugin SDK on the available Linux/WSL and Windows environments without turning full macOS security work into an accidental R1 dependency.

**Architecture:** Keep R1 mock-backed, standalone, and native-agent-free. Verify contracts and data safety on Linux first, check Windows portability honestly, and track macOS as a separately gated required v2 platform. A known macOS bug remains a defect; deferral changes scheduling, not security claims.

**Tech Stack:** Rust workspace (`harnessport-core`, `harnessport-registry`, `harnessport-protocol`, mock adapters), SQLite/rusqlite, Node mock IPC; no additional runtime dependencies by default.

**Spec:** `SPEC.md` §§2–4, 8, 11–13; `ROADMAP.md` R1/R2b; `AGENTS.md`; `docs/adr/0001-v2-platform-boundaries.md`; `docs/superpowers/plans/2026-11-30-r1-core-contracts.md`; [Issue #2](https://github.com/triagmas/harnessport/issues/2). macOS detail: `docs/superpowers/plans/2026-12-01-r1-macos-vfs-p1.md` (Proposed/Deferred).

## Scope and gate proposal

| Target | Current R1 requirement | Explicitly NOT claimed |
|---|---|---|
| Linux / WSL Ubuntu | Real `cargo test --workspace`, fmt, clippy, schema and mock IPC/security regression evidence | Real engine attach or Native Standalone PASS |
| Windows 11 | Real **Windows** Rust build/check and supported contract tests; document current `CoreAuth` ACL fail-closed behavior | Running Windows Core until owner-only ACL/token storage is implemented and tested |
| macOS / BSD | Keep portable interfaces and known bugs registered; optional cross-target check when feasible | macOS compiled, tested, secured or shipping-ready; path-TOCTOU P1 remains OPEN |

**Owner direction:** отсутствие Mac **не блокирует Linux R1 technical verification** и подготовку ревью. Текущий фокус — Linux/WSL, затем Windows; работа над кастомным Mac VFS отложена до отдельного macOS security gate. Проблема TOCTOU остаётся открытой; macOS не объявляется готовой. Для PR #3 merge по-прежнему нужно отдельное прямое разрешение владельца; R2 автоматически не начинается.

**Invariants:** `daemon/`, `frontend/`, `profiles/`, real DSH/Pi/OpenCode/Codex installs, native sessions, WSL distros, containers, secrets and external services are untouched. No installing engines, paid CI, native session writing, public bind, forced push, merge, or R2.

## File map

| File | Ownership in this closure |
|---|---|
| `crates/harnessport-core/src/api.rs`, `src/state_dir.rs` | Correct conditional compilation and safe state paths; Windows remains fail-closed until ACL work |
| `crates/harnessport-core/src/plugin_process.rs`, `crates/harnessport-protocol/src/ipc.rs` | Enforce engine-adapter kind/engine ownership and runtime manifest contract |
| `crates/harnessport-registry/tests/registry.rs`, `crates/harnessport-mock-adapter/tests/ipc_contract.rs` | Two-connection claims, RAM retry, plugin-kind negative tests |
| `sdk/schema/v1/plugin-manifest.json`, `crates/harnessport-protocol/tests/schema.rs` | Parity between emitted manifest schema and `validate()` behavior |
| `docs/reviews/2026-11-30-r1-evidence.md` and the future R1 handoff | Commands, platform matrix, exact version, exit codes, unsupported/blocked items |

## Review focus

1. A non-Linux Unix compilation branch must not treat `Arc<StateDir>` as `Option`; the Windows target must not compile Unix-only code (T1).
2. HTTP wildcard vs engine-scoped claims in distinct SQLite connections must never both succeed for the same **fresh** request ID (T2).
3. A refused transient SQLite reservation must not leave a permanent RAM duplicate after the pending row is released (T2).
4. `RuntimeProvider` or a missing engine must not acquire typed engine session permissions; public JSON schema must not promise a manifest that Core rejects (T2).
5. Windows without secure owner-only ACL/token handling must fail closed, not write insecure credentials or appear to have passed a working daemon smoke test (T4).

---

### Task 1: Finish portable compile hygiene, without macOS VFS work

**Files:** `crates/harnessport-core/src/api.rs`, `src/state_dir.rs`.

- [ ] Inspect HEAD: `open_state_anchor()` returns `StateAnchor = Arc<StateDir>` on Unix and `()` on Windows; it never returns an `Option`. Review `CoreState::new()` `#[cfg(all(unix, not(target_os="linux")))]` arm.
- [ ] Fix `state_guard.as_ref()` treatment: on macOS/BSD use `&StateDir` directly rather than matching `Some/None`; on Windows compile no Unix-only state-dir helper. Preserve Linux `/proc/self/fd` behavior.
- [ ] Verify `MetadataExt::dev/ino` comparisons with Apple libc widths; do not assume passing Linux clippy proves a Darwin build.
- [ ] Run `cargo check --workspace --all-targets` on Linux. If appropriate targets are **already available**, run `cargo check --target aarch64-apple-darwin -p harnessport-core` and a Windows target check. Otherwise record exact `BLOCKED / NOT VERIFIED`—no install or paid CI solely for this check.
- [ ] Commit this narrow source-only correction with a regression/evidence note. Do **not** claim macOS runtime or TOCTOU resolved.

### Task 2: Close common Core/IPC claims and verify meaningful tests

**Files:** `crates/harnessport-registry/tests/registry.rs`, `crates/harnessport-mock-adapter/tests/ipc_contract.rs`, `crates/harnessport-protocol/tests/schema.rs`, `sdk/schema/v1/plugin-manifest.json` and source files only if an actual failing test requires it.

- [ ] Check HEAD fix for `ProcessAdapter` rejecting `RuntimeProvider` manifests before process spawn and `EngineAdapter` requiring a nonblank engine. Add a negative test for another-engine history/send with environment-wide grants; ensure no bypass remains.
- [ ] Align the versioned manifest JSON Schema with runtime rules: an `engine-adapter` needs nonblank `engine`, whereas `runtime-provider` follows its own contract. Add a schema-vs-validation negative test, regenerate snapshots deliberately, record SDK compatibility implications.
- [ ] Check the two-connection regression: currently the two `http_first` branches in `wildcard_and_scoped_claims_race_with_real_overlap` reuse the same `request` for a round. Make each contender pair use a fresh key; assert **exactly one** wins and precisely one DB ledger row exists. A `Barrier` makes overlap likely but does not deterministically choose a winner—do not label thread-spawn order as a forced order.
- [ ] Include a scoped-claim-first case with a distinct ID; if reliable interleaving is required, use a test-only synchronization hook/controlled transaction rather than sleeps or pretending scheduler order is deterministic.
- [ ] Confirm `db_refusal_releases_ram_so_retry_after_release_works` and cancellation-after-claim tests; distinguish allowed eventual retry (2-second lease) from an immediate rollback claim.
- [ ] Run targeted crates/tests with real commands and exit codes, then update evidence. Never start, install or modify native agents.

### Task 3: Linux / WSL R1 evidence gate

**Files:** `docs/reviews/2026-11-30-r1-evidence.md`, R1 handoff note.

- [ ] Record `uname -a`, WSL/Ubuntu version, `rustc -V`, `cargo -V`, Node version and HEAD SHA from the executing environment.
- [ ] Run `cargo test --workspace`, `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and schema snapshot verification. Report exact test totals, exit codes and failures—not just a claimed PASS.
- [ ] Run independent Rust and Node IPC mock tests with temp state directories, auth/loopback/denied-grant/replay/dedupe checks; show no native configs or sessions were touched.
- [ ] Review the diff against PR #3 and Issue #2 scope. `git diff --check` alone does not count as a Rust test.

### Task 4: Windows portability check and explicit R1 limitation

**Files:** Windows test evidence only; any production ACL implementation requires its own approved scoped task.

- [ ] On the **real Windows 11 machine available to the executor**, record `rustc -Vv`, `cargo -V`, `rustup target list --installed`, OS version and exact terminal/PowerShell commands. Do not equate WSL's Linux build with a Windows build.
- [ ] Run a Windows native `cargo check --workspace --all-targets`; run portable protocol/registry/mock tests whose dependencies and toolchain are available. Record skips and exact failures; if the host lacks a supported Rust toolchain, mark **BLOCKED**.
- [ ] Confirm current Windows `CoreAuth::load_or_create` returns a fail-closed error because owner-only ACL token storage is not implemented. Do not treat successful compilation as a working Windows daemon or silently weaken ACLs. Track Windows token/ACL as an R2a prerequisite unless the owner explicitly expands R1 scope.
- [ ] Evidence matrix must distinguish `COMPILES`, `TESTED`, `RUNS`, `SUPPORTED` and `NOT VERIFIED` by OS; never infer one from another.

### Task 5: Keep macOS security as a separate, visible gate

**Files:** `docs/superpowers/plans/2026-12-01-r1-macos-vfs-p1.md`, dedicated future issue after owner choice.

- [ ] Keep ancestor-swap TOCTOU on macOS/BSD **OPEN (P1 for that platform)**. Do not rewrite it as fixed by inode comparison and do not implement a custom SQLite VFS inside R1 merely to clear the checklist.
- [ ] Mark VFS plan **Proposed / Deferred** for Mac readiness (R2b or dedicated pre-release gate). Its custom `fcntl` lock parity, `xShm*` WAL behavior, VFS naming/lifetime across multiple state dirs, real Mac smoke and rollback still need design review and explicit implementation approval.
- [ ] macOS release gate remains BLOCKED until real evidence, potentially with the owner's brother on Mac. `macos-latest` CI is optional **only with owner approval and cost check**; do not turn paid CI on by default.
- [ ] Record this as a conditional schedule proposal, not a weakening of `SPEC.md`/`ROADMAP.md` security or a declaration that macOS is supported.

## R1 acceptance / handoff

- [ ] T1–T4 have per-platform test logs, exit codes and explicit limitations; T5 has a tracked open Mac security item and no false PASS.
- [ ] Known regressions in Rust Core/API, engine ownership and idempotency are addressed on the tested Linux path; Windows is classified precisely (compile-only / partial / blocked), not assumed ready.
- [x] **Очередность принята владельцем:** R1 проверяется на Linux/WSL с доступными Windows build/evidence; работа над macOS VFS отложена до отдельного Mac security gate. **Повторно согласовывать эту очередность не нужно.** Фактический R1 PASS по-прежнему зависит от тестов T1–T4, а Windows/macOS не получают фиктивный PASS.
- [ ] Regardless of acceptance, **PR #3 merge requires a separate explicit owner authorization; R2 remains not authorized.**

**Rollback:** смена порядка работ сама по себе не изменяет продукт. Позднейшие изменения кода должны быть маленькими обратимыми коммитами. План macOS остаётся доступен; никакие security-факты не удаляются и не переклассифицируются как PASS.
