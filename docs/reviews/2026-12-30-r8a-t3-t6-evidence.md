# R8a T3–T6 evidence — 2026-12-30

Status: **PR #22 merged 2026-12-30 as limited fixture/source acceptance;
fixture/source gates PASS; native container runtime and OCI build/run
BLOCKED / NOT VERIFIED**. Issue #18 remains **OPEN**; R8b plan is PROPOSED in
Issue #23; no R8b/R9 implementation was started. Historical branch evidence is
retained below; the post-merge record is in the addendum at the end.

## Scope and invariants

- At review time, branch: `impl/r8a-t3-t6` in isolated worktree
  `.dsh-worktrees/worktree/impl/r8a-t3-t6`; base/HEAD
  `335657c2adb34614f85d59d6c152b41ae833149e` before this branch's commit.
- Main checkout untouched; no real Docker/Podman daemon, container, image,
  socket, WSL distro or host service was started or modified. No QEMU/KVM.
- Worktree environment: Ubuntu 26.04.1 LTS on
  Linux 6.18.58.1-microsoft-standard-WSL2 x86_64; `docker` and `podman` are not
  installed/on PATH in this environment (`docker: command not found`,
  `podman: command not found`). `r8a-runtime` was not started. This is a
  hermetic fixture/source run, not native evidence.
- Production `allow_real_execution=true` remains rejected; only
  `runtime_test_mode` fixtures ran, explicitly **TEST MODE / NOT
  CERTIFICATION**.
- Tool versions: `rustc 1.100.1 (20ddd0171 2026-11-25)`,
  `cargo 1.100.1 (3acc79c0c 2026-11-05)`, `node v22.23.5`.
- Log directory: `/mnt/f/_tmp/r8a-t3-t6-2026-12-30-01/`.
- Ephemeral shipped-daemon test state uses the OS temp directory (`/tmp`)
  because `StateDir::open` requires POSIX `0700`; the F: drvfs mount reports
  `0777` for directories. Test logs and all repository/worktree files are on
  F:, and no real runtime state is touched.

## Executed gates (final runs)

| Command | Exit | Result | Log |
|---|---:|---|---|
| `cargo fmt --check` | 0 | clean | `fmt.log` (empty) |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 | clean | `clippy.log` |
| `cargo test --workspace` | 0 | **360 passed, 0 failed, 0 ignored** across 45 suites | `cargo-test-workspace.log` |
| `node --test adapters/*/test/*.test.mjs tools/scan-secrets.test.mjs` | 0 | **84 passed, 0 failed, 0 skipped** | `node-tests.log` |
| `node daemon/test/catalog.mjs` | 0 | **8/8** | `catalog.log` |
| `node tools/scan-secrets.mjs --ocr` | 0 | 173 text + 3 PNG OCR + 88 other files (263 total); no token matches / no key patterns | `ocr.log` |

Key focused suites inside `cargo test --workspace`:

- `harnessport-runtimes`: 14 library tests passed (entrypoint validation/
  emission, full-ID create receipt, container-only owned inspect with label/
  ID equality, podman fixture path) plus 12 inventory tests passed.
- `harnessport-core --test r8a_api`: **40 passed, 0 failed** (ownership inspect
  mismatch, reconciliation, Task terminal states, profile removal cleanup,
  bounded inspect/executor timeouts, new detail/inspect routes, Podman flags,
  strict unknown-field rejection).
- `harnessportd --test r8a_daemon`: **4 passed, 0 failed** (shipped binary +
  fake `docker`/`podman` on PATH). Actual scenario/provider coverage:
  Docker — inventory of both providers, C detail/attach/probe-plan/detach
  observe-only, full B create/start/inspect/stop/remove, restart → interrupted
  → reconcile, missing-grant denial; Podman — B create/start/inspect with
  `--url`/flags, Podman inventory discovery, negative wrong-runtime
  plan-only/approve denial and wrong-env attach denial. Podman stop/remove,
  Podman restart/reconcile, and successful Podman C attach/probe-plan/detach
  are **not covered** by this shipped-daemon fixture.
- `harnessportd --test r8a_packaging`: **4 passed, 0 failed** (source-level
  container recipe contract; no image built/run).
- `cargo fmt` was run after the first formatting failure (`FMT_RC=1` on
  `fmt-first.log`); the final `fmt.log` check is clean. Iterative fixture
  harness failures (drvfs state-dir 0700 enforcement and custom env stripping by
  `SystemCommandRunner`) were fixed in the test fixture, not by weakening
  production checks.

## What is actually covered by fixtures

- T3: ExecutionProfile `entrypoint` validation/emission; create full 64-hex
  receipt; container-only inspect format/argv; durable ownership + labels;
  pre-stop/remove inspect identity mismatch blocks mutation and restores
  state; bounded inspect/executor timeouts; interrupted reconciliation only
  after matching owned inspect; Task terminal-state create denial with cleanup
  allowed; separate Container environment ref; fail-closed error paths.
- T4: Dockerfile Rust toolchain pin ↔ `rust-toolchain.toml`, non-root 65532,
  read-only/cap-drop/no-new-privileges, state volume 0700, healthcheck,
  loopback entrypoint, isolated base compose (`network_mode: none`), explicit
  opt-in host-loopback override (Linux/WSL2 only, Docker Desktop NOT VERIFIED),
  no host home/socket/privilege mounts, `.dockerignore`.
- T5: additive candidate detail route, scoped owned inspect route
  (`container.inspect`), reconcile route (`sandbox.reconcile`), observe-only
  attach/probe-plan/detach with grants, strict `deny_unknown_fields` request
  schemas rejecting caller-supplied executable/argv/image/endpoint/path/socket
  fields, opaque local inventory endpoint handling in the shipped daemon,
  Docker/Podman provider independence, auth 401 boundary, missing-grant 403
  before runtime calls, bounded waits, restart recovery.

## Not verified / blockers

- **Real Docker/Podman A/B/C:** BLOCKED / NOT VERIFIED. No real daemon was
  available on PATH in this environment; no container/image was created,
  started, stopped, removed or inspected against a real runtime. Runtime
  Provider rows in `docs/R8A_CAPABILITY_MATRIX.md` remain BLOCKED.
- **Scenario A OCI build/run:** BLOCKED / NOT VERIFIED; only source contract
  tests ran. Base-image digest pinning and actual health/auth/restart/no-host-
  access checks remain release gates requiring exact approval.
- **Windows native Rust/Node gates:** NOT RUN / BLOCKED (Linux-only execution
  environment). **macOS:** NOT VERIFIED. **Windows Rust gates** remain needed
  before a Windows platform claim.
- **Probe `exec`:** NOT IMPLEMENTED; probe-plan is returned only, never
  executed.
- **R8a event stream:** NOT IMPLEMENTED / NOT VERIFIED; Task-scoped binding is
  validated through the R7 Task registry only.
- **Task-in-container execution / native Task E2E:** NOT VERIFIED.
- **Production certification:** not performed; `runtime_test_mode` is not
  certification. `allow_real_execution=true` remains default-deny.

No runtime PASS is fabricated; the feature gate remains open in Issue #18
until separate owner approval performs the real native smoke/cleanup.

## Post-merge addendum (2026-12-30)

- **PR #22 merged:** squash-merged into `master` at
  `cd2cb332cb8c9bcd0a3e631e702b275a89049e86` (merged
  2026-12-30T01:30:30Z). Reviewed PR HEAD:
  `54787627ac196a5a31b0a84e2b788d12cd484083`; implementation commit:
  `476f466b6e8273fc870ec290a3d69fbeb0b6856a`. Owner acceptance was limited to
  the reported fixture/source scope:
  <https://github.com/triagmas/harnessport/issues/18#issuecomment-8206145989>
  and merge record:
  <https://github.com/triagmas/harnessport/issues/18#issuecomment-8206167268>.
  This is **not** full R8a acceptance, native runtime evidence or production
  certification.
- **Local synchronization:** `master` fast-forwarded from
  `335657c2adb34614f85d59d6c152b41ae833149e` to
  `cd2cb332cb8c9bcd0a3e631e702b275a89049e86` without reset/cleanup.
  Preserved local modifications/state: `.gitignore` remains modified adding
  `.dsh-worktrees/` (SHA-256
  `cd17bafe7dcfeef9f6240c748dd00f9eb06220f8acc57c1019d4c16c24353aee`),
  `stash@{0}`, hooks, worktrees and untracked
  `tools/r8a-t3-watchdog/__pycache__/`.
- **Post-merge gates executed on exact merge SHA** (Linux/WSL: Ubuntu 26.04.1
  LTS, kernel `6.18.58.1-microsoft-standard-WSL2` x86_64, `rustc 1.100.1`,
  `cargo 1.100.1`, Node `v22.23.5`; `docker`/`podman` absent). Logs:
  `/mnt/f/_tmp/r8a-postmerge-2026-12-30-01/`.

| Command | Exit | Result | Log |
|---|---:|---|---|
| `cargo fmt --check` | 0 | clean (empty log) | `fmt.log` |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 | clean | `clippy.log` |
| `cargo test --workspace` | 0 | **360 passed, 0 failed, 0 ignored**, 45 suites | `cargo-test-workspace.log` |
| `node --test adapters/*/test/*.test.mjs tools/scan-secrets.test.mjs` | 0 | **84 passed, 0 failed, 0 skipped** | `node-tests.log` |
| `node daemon/test/catalog.mjs` | 0 | **8/8** | `catalog.log` |
| `node tools/scan-secrets.mjs --ocr` on tracked-tree archive | 0 | 262 unique files; 3 PNG OCR; no token matches / key patterns (scanner categories: 173 text-classified, 3 PNG, 87 reported other; distinct split 173 + 3 + 86 = 262) | `ocr-tracked.log` |

  The whole-tree OCR attempt was stopped because it descends untracked nested
  `.dsh-worktrees/*/target`; the authoritative tracked-tree run used
  `git archive HEAD` extracted under `/mnt/f/_tmp/r8a-postmerge-2026-12-30-01/tracked-tree/`
  (same tracked-tree method as prior evidence). This exact-merge run (log
  mtime 2026-12-30 11:47 local) is the source of the figures; later docs-push
  pre-push scans (264 files) are not. The scanner's summary line
  `файлов всего: 262; текст: 173; PNG: 3; прочее: 87` sums to 263 because
  `docs/reviews/2026-12-28-r8a-t3-attempt1/rollback.log` is classified as text
  but contains NUL, so it is appended to `skipped` without being removed from
  `textFiles`. Distinct archive split: 173 text-classified (172 scanned as
  UTF-8 + 1 NUL-skipped), 3 PNG OCR, 86 other = 262 unique files.
- **Still not verified / blockers unchanged:** real Docker/Podman A/B/C and
  OCI build/run remain **BLOCKED / NOT VERIFIED**; Windows native Rust/Node
  gates were **NOT RUN / BLOCKED**; macOS **NOT VERIFIED**; R8a event stream
  and probe `exec` are **NOT IMPLEMENTED**; Task-in-container and production
  certification are **NOT VERIFIED**. Issue #18 remains **OPEN**.
- **Next phase:** R8b implementation plan is **PROPOSED** in Issue #23 and
  `docs/superpowers/plans/2026-12-30-r8b-remote-hosts.md`. No R8b source
  changes, R9 work or merge were performed; separate owner acceptance is
  required before one implementation PR.
