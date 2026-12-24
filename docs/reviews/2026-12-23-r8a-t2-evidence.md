# R8a-runtime — T1/T2 evidence and closure #1–#3

## Baseline, code SHA, decisions

- Baseline master: `bf993c5` (PR #19 squash `6da9341`), unchanged by this PR.
- Follow-up branch: `impl/r8a-runtime` (PR #20, **not merged**). T2 head
  `7ee7bed` (code `99726b4`), closure #1 code `0c9815c` and closure #2 code
  `0b6d7cd` are **superseded** by closure #3.
- Closure #3 code SHA (Linux gates below):
  `2e5976f854dd5c6e56597141869fe9fd222f21a9` (closure #1 commits `ec014a2`,
  `cc04d52`, `0c9815c`; closure #2 `0b6d7cd`; closure #3 code commit
  `2e5976f`; evidence commit follows and is reported separately).
- Owner approvals: T1 environment provisioning, T2, closure #1 and closure #2
  review cycles (2026-12-23 / 2026-12-24). Real Docker/Podman runs (T3–T5)
  remain **not authorized**; no package installed and no container/runtime
  mutation run. Scope stayed T2: no production certification, daemon-side
  fencing or cross-process reconciliation was added.
- Docker decision: rootful `dockerd` inside the isolated disposable WSL2 distro
  `r8a-runtime` on F:, accepted for future testing (no third-party
  `docker-ce-rootless-extras` installed).
- Production real execution remains **default-deny**. `allow_real_execution:
  true` is always rejected with `NOT_VERIFIED`; production runtime
  certification is not implemented in this PR.

## T1 environment (created on F:)

- Dedicated WSL2 distro `r8a-runtime`: `F:\WSL\r8a-runtime\ext4.vhdx`
  (~2.2 GiB), Ubuntu 24.04 LTS, systemd PID1, cgroup2, user namespaces working.
- Rootfs: official Ubuntu cloud-image WSL rootfs
  `ubuntu-noble-wsl-amd64-wsl.rootfs.tar.gz`, sha256
  `8251e27ffff381a4af5f41dcb94d867de3e0d9774a9241908ab34555d99315ea` verified.
- apt packages: docker.io **29.1.3**, docker-compose-v2 **2.40.3**, podman
  **4.9.3**, crun 1.14.1, runc, fuse-overlayfs 1.13, uidmap 4.13,
  slirp4netns 1.2.1. Podman 4.9.3 is installed only as a **candidate for
  future testing, not a certified or supported runtime**; its presence does
  not satisfy or lower any Podman ≥5 requirement.
- `docker.io` has no `dockerd-rootless.sh`; apt-started `docker.service`,
  `docker.socket`, `podman.socket`, `podman.service` were stopped and disabled;
  distro stopped; rootfs tarball removed (T1). No daemon is running.

## Closure #1 implementation (code `0c9815c`, retained)

- **P1-01:** `load_r8a_config` rejects `allow_real_execution=true` with
  `NOT_VERIFIED` unconditionally. Separate limited `runtime_test_mode`
  (environment_id, runtime, effective endpoint, daemon_id,
  `acknowledge_disposable_environment=true`, `acknowledge_not_certified=true`)
  selects `CertifiedRuntimeExecutor` only for future disposable T3–T5 tests
  through the shipped API and is **NOT certification**. Default remains
  `ApprovalGatedExecutor` (`APPROVAL_REQUIRED`, zero runtime calls).
- **P1-02:** `OwnedSandbox` stores `execution_mode` (`plan_only` default /
  `runtime_test`) and `daemon_id`; environment/runtime/endpoint/daemon/mode are
  bound into durable ownership and canonical `plan_digest`. Create binds test
  identity only on config match; legacy JSON loads as `plan_only`/`None` and
  requires a new plan + approval (same key with different identity → `409`).
  Pre-dispatch `NOT_VERIFIED` rolls ownership back without mutation.
- **P1-03:** `validate_certified_plan` checks exact executable, mandatory
  `-H`/`--url` prefix, action↔subcommand, container id/exact lifecycle argv,
  create flag allowlist before pinned image, rejects conflicting global
  selectors; workload args after the pinned image are accepted.
- **P2:** removed unsafe process-env mutation test (pure endpoint helpers);
  one strict canonical endpoint validator for Docker/Podman/config/binder/
  executor; bind mounts of runtime sockets, canonical/symlink aliases,
  containing directories and socket/FIFO/device rejected; config loader passes
  effective endpoints/sockets.
- **Residual TOCTOU documented:** `info` and the mutation are separate CLI
  calls on the same endpoint; a daemon replaced between them can receive the
  mutation. No daemon-side fencing; test mode is limited to the isolated
  disposable environment.

## Closure #2 (code `0b6d7cd`) — targeted residuals

### Actual local provider environment binding

- `harnessportd::local_runtime_environment_id()` resolves the actual local
  runtime provider environment via
  `host_environment_id(current_host())` — the same identity
  `refresh_inventory` passes to `CliRuntimeProvider` for Docker/Podman.
- `load_r8a_config` computes that identity and calls
  `load_r8a_config_for_environment(path, &actual)`. A valid but foreign
  `runtime_test_mode.environment_id` fails closed with `InvalidInput` (`400`);
  only equality with the actual provider identity is accepted.
  `load_r8a_config_for_environment` injects the actual identity for hermetic
  tests without depending on host OS.
- Tests (`runtime_test_mode_environment_must_match_actual_local_provider`):
  injected provider identity matches; syntactically valid foreign
  `env-foreign-valid` rejected with `InvalidInput`; shipped wrapper accepts
  configured actual host id and rejects valid foreign id through the same
  boundary. No Docker/Podman CLI call.

### Truncated output, runner failure/nonzero, Podman fixture path

- `CertifiedRuntimeExecutor::verify_daemon` now rejects
  `CommandOutput.truncated == true` with `NOT_VERIFIED` (message mentions
  усечённый вывод) before trusting the ID, in addition to exit status 0,
  exact daemon id and runner-error mapping.
- Recorder tests (`verify_daemon_rejects_truncated_error_and_nonzero_exit_without_mutation`)
  cover truncation, runner `Err`, and nonzero exit status: each returns
  `NOT_VERIFIED` and records exactly one `info` call, no mutation.
- Podman fixture test
  (`podman_fixture_path_uses_url_prefix_and_podman_executable_without_cli`)
  runs create + stop with `CertifiedRuntimeExecutor` for `RuntimeKind::Podman`
  on `unix:///run/user/1000/podman/podman.sock`: all four recorded calls use
  `--url <endpoint>` and executable `podman`, no native CLI is spawned;
  `runtime_execution_identity` reports Podman/endpoint/daemon; a Podman plan
  tampered to `-H` is rejected `NOT_VERIFIED` with zero runtime calls.

### Executor identity and deterministic A→B switch tests

- `ContainerExecutor::runtime_execution_identity` returns optional pinned
  runtime/endpoint/daemon id; `CertifiedRuntimeExecutor` returns its pinned
  identity. Core `real_execution_gate` requires this identity to match stored
  ownership/test mode before claim and again before start after create, in
  addition to config environment/runtime/endpoint/daemon/mode.
- Four deterministic `ScriptedRunner` integration tests (separate A and B
  recorders; B calls/mutations asserted empty):
  1. operator config A→B before approve → `501`, state `Planned`, zero B calls;
  2. executor A→B before approve (config test mode A unchanged) → `501`,
     state `Planned`, zero B calls;
  3. operator config A→B between create and start (hook after A's `create`
     switches config) → `501`, state `Created`, A mutations only `create`,
     zero B calls, no `start`;
  4. executor A→B between create and start (config test mode A unchanged,
     executor swapped by hook) → `501`, state `Created`, A mutations only
     `create`, zero B calls, no `start`.
- Existing daemon A→B same-endpoint recorder tests (start, stop, remove) and
  legacy-record/new-plan tests remain in place.

### Podman version wording

- T1 installed Podman 4.9.3 is labeled **candidate for future testing only**,
  not a certified/supported runtime; no claim that the Podman ≥5 requirement
  is met or lowered. `docs/R8A_CONTAINERS.md`, `docs/R8A_API.md` and this
  evidence use that wording.

## Closure #3 (code `2e5976f`) — mandatory executor identity

- `real_execution_gate` now requires `runtime_execution_identity() == Some(...)`
  whenever `config.executor.requires_runtime()` is true: `None` returns
  `NOT_VERIFIED` before claim/dispatch (message names
  `runtime_execution_identity`). This closes the identity-less `OperatorExecutor`
  replacement path; default `ApprovalGatedExecutor` (`requires_runtime=false`)
  and fixture paths are preserved.
- Positive core unit mock `RuntimeExecutor` now declares the matching
  `RuntimeExecutionIdentity` (Docker, `unix:///var/run/docker.sock`, `daemon-A`);
  the gate unit test additionally asserts an identity-less requires-runtime
  executor is rejected even with matching test mode/ownership.
- Two deterministic http integration regression tests use the public
  `OperatorExecutor<ScriptedRunner>` (requires_runtime=true, identity None) in
  matching test mode:
  1. before approve: `501`, zero calls (`calls` empty, zero mutations),
     ownership preserved `Planned`;
  2. between create and start (hook swaps config after A's `create`): `501`,
     zero calls to identity-less executor, ownership preserved `Created`,
     A mutations only `["create"]`, no `start`, B untouched.
- Linux gates rerun at `2e5976f`: Rust `cargo test --workspace` rc0
  **340 passed / 0 failed / 0 ignored** (+2 vs closure #2); clippy rc0; fmt
  rc0. Node harness tests and catalog were also rerun at this same SHA
  (84/84 rc0; `CATALOG OK (8/8)` rc0) rather than inherited.
- Logs preserved on F: at `/mnt/f/_tmp/r8a-closure3-2e5976f/`:
  `cargo-test-workspace.log`, `cargo-clippy.log`, `cargo-fmt-check.log`,
  `node-tests.log`, `catalog.log`, `meta.txt` (plus the closure #3 pre-push
  log written by the push step).

## OCR reconciliation (closure #1 pushes)

Captured pre-push hook job outputs (the hook scans branch history/archive with
OCR):

| Push / evidence HEAD | Exit | Objects / unique blobs | Text | PNG (OCR) | Other binary | Matches |
|---|---|---|---|---|---|---|
| `7035d5f` (closure #1 evidence commit) | **0** | 3835 / 3835 | 1300 | 11 (11) | 0 | нет |
| `febe31d` (OCR attribution doc commit) | **0** | 3840 / 3840 | 1301 | 11 (11) | 0 | нет |

- The two counts differ by +5 objects / +1 text between the evidence-only
  commits; each belongs to its exact push SHA. PR body previously cited only
  3840 while evidence cited only 3835; both are now listed per SHA.
- **Source-log limitation:** the original `/tmp/closure1-push.log` and
  `/tmp/closure1-push2.log` were removed by the closure #1 cleanup; they are
  not available for re-audit. The per-SHA values above are captured job
  outputs and are marked **not independently verified from a preserved source
  log (count unverified)** until reproduced.
- Prior OCR rc0/no-match attribution to master `bf993c5` archive is historical
  and not re-verified here. If that scan followed the post-merge `6da9341`
  archive it needs separate evidence; it is not relabeled and not used as
  closure code evidence.
- A code-archive OCR at `0c9815c` was not separately run. The main-checkout
  archive OCR remains rc 2 because of pre-existing nested worktrees' `target/`
  >8 MiB (not deleted). The new closure #2 evidence push hook result is
  reported separately after push (not a per-commit code gate).

## Closure matrix (final)

| Finding | Status | Fix / evidence |
|---|---|---|
| Closure #1 P1-01 certification boundary | fixed / accepted | production `allow_real_execution=true` always `NOT_VERIFIED`; env-bound limited `runtime_test_mode`, NOT certification |
| Closure #1 P1-02 immutable identity | fixed / accepted | mode/daemon/environment/runtime/endpoint in ownership+digest; A→B recorder tests; legacy needs new plan; residual TOCTOU documented |
| Closure #1 P1-03 executor validation | fixed / accepted | exact executable/prefix/action/container id/pre-image flag allowlist/conflicting selectors; workload args after image allowed |
| Closure #1 P2 hermeticity/isolation | fixed / accepted | no unsafe env mutation; unified strict endpoint validator; socket/alias/containing-dir/device mounts rejected |
| Closure #2 actual environment binding | **fixed** | `local_runtime_environment_id` + injected `load_r8a_config_for_environment`; valid foreign `environment_id` rejected at daemon boundary; named negative test |
| Closure #2 truncated/error/nonzero + Podman fixture | **fixed** | explicit `CommandOutput.truncated` check; recorder tests for truncation/error/nonzero with zero mutations; Podman `--url`/`podman` fixture path without CLI |
| Closure #2 deterministic config/executor A→B | **fixed** | `runtime_execution_identity` checked in Core gate; 4 deterministic tests before approve and between create/start assert zero B calls/mutations |
| Closure #2 evidence/OCR/Podman | **fixed (log caveat)** | per-SHA OCR counts 3835@7035d5f / 3840@febe31d, source log unavailable → count unverified; Podman 4.9.3 labeled candidate/test-only not supported runtime |
| Closure #3 mandatory `runtime_execution_identity` | **fixed** | requires_runtime=true + identity None → `NOT_VERIFIED` before dispatch; positive mock declares identity; 2 OperatorExecutor regression tests (before approve / between create/start) assert 501, zero calls, ownership Planned/Created; gates 340/0/0 at `2e5976f`; logs on F: |

## Gates

Environment: Linux WSL2 (F:-only worktree), rustc 1.100.1
(`20ddd0171`, 2026-11-25), cargo 1.100.1, Node v22.23.5.

Closure #1 final gates at `0c9815c52962a0a0bd930d8f04137897b5917bcb` were:
`cargo test --workspace` rc0 331/0/0; clippy rc0; fmt rc0; Node 84/84 rc0;
catalog 8/8 rc0. Earlier clippy rc101 failures in `ec014a2` were fixed in
`cc04d52` and `0c9815c`.

Closure #3 final gates at code SHA
`2e5976f854dd5c6e56597141869fe9fd222f21a9` (logs preserved under
`/mnt/f/_tmp/r8a-closure3-2e5976f/`):

| Command | Exit code | Result |
|---|---|---|
| `cargo test --workspace` | **0** | **340 passed, 0 failed, 0 ignored** |
| `cargo clippy --workspace --all-targets -- -D warnings` | **0** | clean |
| `cargo fmt --all -- --check` | **0** | clean |
| Node harness tests (`node --test adapters/codex/test/*.test.mjs adapters/opencode/test/*.test.mjs adapters/pi/test/*.test.mjs adapters/dsh/test/*.test.mjs tools/scan-secrets.test.mjs`) | **0** | **84 passed, 0 failed** (rerun at `2e5976f`) |
| `node daemon/test/catalog.mjs` | **0** | `CATALOG OK (8/8)` (rerun at `2e5976f`) |

- Closure #2 historical gates at `0b6d7cd` were test rc0 338/0/0, clippy rc0,
  fmt rc0, Node 84/84, catalog 8/8. Test count grew 338 → 340 (+2 closure #3
  OperatorExecutor regression tests).
- **Windows gate:** NOT RUN — wrapper requires `powershell.exe` on C:, still
  under the owner's F:-only restriction; status **BLOCKED / NOT VERIFIED**.
- **Real Docker/Podman A/B/C:** NOT RUN — **BLOCKED / NOT VERIFIED**; T3–T5
  need separate owner approval. Fixture/unit/integration evidence is not
  native PASS. Issue #18 remains OPEN.

## Rollback

- Revert commits `ec014a2`, `cc04d52`, `0c9815c`, `0b6d7cd`, `2e5976f` and the
  closure evidence commits on `impl/r8a-runtime` (no force-push). No
  containers/images/volumes created; no daemon started; `r8a-runtime` distro
  remains stopped on F:; no packages installed or removed in closure #3;
  closure #3 gate logs are preserved at `/mnt/f/_tmp/r8a-closure3-2e5976f/`
  (not deleted); nothing deleted on F: or C:.

## Post-merge acceptance and sync — PR #20 (2026-12-24)

- **Pre-merge verification:** base `master` `bf993c5f6d86a1b1632c6b6cca7a03e6142f1914`,
  PR HEAD `62ec64e4b2a8b52eb6745584d6dc8870a6a40213`, `mergeable=true`,
  `mergeable_state=clean`; final review №4 (`6489827049`, COMMENTED body
  **ACCEPTED for T2 limited disposable runtime test-mode foundation**) covered
  exact code `2e5976f854dd5c6e56597141869fe9fd222f21a9` and PR HEAD above.
- **Merge:** owner-authorized squash merge of PR #20 strictly at verified HEAD
  `62ec64e4b2a8b52eb6745584d6dc8870a6a40213` produced merge commit
  `2e04a626d5c6b37a19ff21b67da1fa27cf1fbaf1` (`mergedAt`
  `2026-12-24T02:25:03Z`); PR state **MERGED**. Source branch
  `impl/r8a-runtime`, local branch and worktree
  `.dsh-worktrees/worktree/impl/r8a-runtime` were preserved.
- **Master sync:** local `master` fast-forwarded `bf993c5` → `2e04a62` with
  pre-existing local `.gitignore` modification (`.dsh-worktrees/`) and
  `stash@{0}` preserved untouched; no force-push, no hook changes.
- **Post-merge Linux gates at exact merge SHA
  `2e04a626d5c6b37a19ff21b67da1fa27cf1fbaf1`** (logs preserved on F: at
  `/mnt/f/_tmp/r8a-postmerge-2e04a62/`: `cargo-test-workspace.log`,
  `cargo-clippy.log`, `cargo-fmt-check.log`, `node-tests.log`, `catalog.log`,
  `meta.txt`):
  - `cargo test --workspace` → rc **0**, **340 passed, 0 failed, 0 ignored**.
  - `cargo clippy --workspace --all-targets -- -D warnings` → rc **0**.
  - `cargo fmt --all -- --check` → rc **0**.
  - Node harness tests → rc **0**, **84 passed, 0 failed**.
  - `node daemon/test/catalog.mjs` → rc **0**, `CATALOG OK (8/8)`.
  - Environment: rustc 1.100.1 (`20ddd0171`), cargo 1.100.1, Node v22.23.5,
    Linux WSL2.
- **Acceptance boundaries:** this accepts only the limited T2 disposable
  `runtime_test_mode` foundation. Production runtime certification is **not**
  claimed; `allow_real_execution=true` remains `NOT_VERIFIED`; native
  Docker/Podman A/B/C are **NOT RUN / BLOCKED / NOT VERIFIED**; Windows gate
  remains **BLOCKED**; daemon-side fencing, cross-process reconciliation and
  residual TOCTOU remain outside scope/unimplemented. T3–T5, R8b/R9 are not
  started; **Issue #18 remains OPEN**.
- **Post-merge documentation:** README, ROADMAP, this evidence, the Issue #18
  status comment and the proposed T3 plan
  (`docs/superpowers/plans/2026-12-24-r8a-t3-docker-runtime.md`) are a
  docs-only follow-up commit on `master` after the post-merge gates; code tree
  remains the exact merge SHA above. The T3 plan is **PROPOSED / NOT
  AUTHORIZED / NOT STARTED** and requires separate owner approval. The pre-push
  OCR hook result for this docs-only push is reported separately on PR #20 and
  does not replace the post-merge gate logs.
