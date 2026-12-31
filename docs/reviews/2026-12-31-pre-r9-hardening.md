# Pre-R9 hardening evidence — 2026-12-31

Status: **implementation branch `impl/pre-r9-hardening` for Issue #25; one
review PR, not merged; no release; R9 not started.** Base is master
`35a3529a647f51a14255094de6139376f9818c33` (tree
`63d38a1fdc9efd158328b67e2859511a06daf0af`, R8b PR #24). Local verification was
**F:-only** on a mode-non-enforcing drvfs workspace; no semantics/security
checks were weakened and no build/test fallback outside F: was used. Logs and
build artifacts stay outside the repository and are not published.

This pass changes no native DSH/Pi/OpenCode/Codex installation, config,
profile or session, runs no real provider, no real SSH/network target, no
Docker/Podman container and no paid API. It does not open R9 and does not
redefine the accepted R8a/R8b fixture/source scope. Earlier accepted counts
(R8b: 431 passed / 1 environment-blocked; Node 84/84) remain historical and
are **not** reused as local results here.

## Baseline defects (source audit)

- History was requested under the list capability `session.read`; Core checked
  only a loose `identity_key` match, `messages` presence and the first 64 items.
  Malformed roles/blocks were skipped, missing ids became empty strings, missing
  `source` became `"adapter"`, and messages beyond item 64 were never validated.
  Adapters emitted different or unversioned shapes, and DSH claimed `source`
  without a canonical schema or `session_ref`.
- DSH send returned `accepted: true` even when the transport result was absent
  or not accepted, and SDK/web prompt shapes did not expose a strict boolean
  upstream acceptance. The Task transition itself already treated accepted-only
  as unproven, but the public docs still described it as `working`/completed,
  and the adapter could manufacture an acceptance.
- The loopback gateway compared secrets with `timingSafeEqual` on strings without
  equal byte lengths (Unicode could throw), accepted write requests with cookie
  or query credentials without a strict Origin requirement, did not require
  JSON MIME or bound body/deadline, and could redirect plugin/web side effects
  before full request validation. Watcher callbacks could act after a socket
  close/replacement; unknown DEBUG events logged raw values.
- R8b path handling followed symlinks on config/manifest/executable/state leaves,
  chmod-ed an existing state dir instead of rejecting insecure permissions, and
  did not bound symlink/ancestor traversal in state-dir creation. Core R8b state
  loading trusted symlinked state files/markers when called directly.
- No separate baseline checkout was built for this pass. Pre-fix RED totals are
  therefore not claimed; the new tests are the regression contract for the
  defects above, and source diff records the prior behavior.

## Implemented changes

1. **Canonical history (`harnessport.history.v1`).** Added
   `crates/harnessport-protocol/src/history.rs` (strict schema validation of the
   exact requested full `SessionRef`, `source`, message/block shape, all
   messages before projection, bounded text-only projection) and exported
   `sdk/schema/v1/history.json` (17 schemas total). `history.read` is now a
   distinct adapter capability; the operator authorization grant remains
   `session.read` for `/v1/sessions/history`. Core validates in plugin process
   and at the R7 route; malformed/legacy/foreign/oversized-boundary documents
   fail closed as typed `NOT_VERIFIED` (HTTP 501) without leaking messages.
   Projection is capped at 64 messages, 4096 bytes per message, 64 KiB total;
   tool-only messages and oversized messages are skipped and truncation is
   explicit.
2. **Adapters.** Pi, Codex, OpenCode, node-mock, Rust mock and DSH declare
   `history.read` and return canonical history with full `session_ref` and
   `source`. Pi walks its leaf/parent path with unknown-leaf/cycle typed errors;
   Codex adds missing `source`; OpenCode rejects empty user/assistant blocks;
   DSH normalizes its own SDK history to canonical blocks and reports web
   history as typed `UNSUPPORTED`; DSH SDK history is explicitly limited to
   own-process memory. DSH send now requires explicit upstream `accepted: true`
   and a matching session id and never fabricates acceptance; the adapter
   returns full `session_ref` when supplied.
3. **R7 Task docs/state.** Send correlation remains strict: `accepted` alone is
   `unknown` (HTTP 202) with no redispatch; `accepted:false`, missing/mismatched
   session, or corrupt correlation is `unknown` (HTTP 502) with no redispatch.
   Only an explicit terminal fixture status becomes
   `completed`/`failed`/`canceled`. R7 API docs now match this behavior.
4. **Loopback gateway.** Added `daemon/src/security.mjs`: SHA-256 constant-time
   token comparison safe for Unicode/different UTF-8 lengths; exact approved
   Origin; strict `Bearer ` credential parsing; `application/json` MIME with
   parameters; bounded JSON body reader with deadline and 413/408/400 statuses.
   `daemon/src/server.mjs` enforces CLI Bearer or browser cookie + exact Origin,
   rejects query tokens on writes and cross-site fetch metadata, validates
   auth -> MIME -> bounded body -> fields before any web/plugin side effect, and
   accepts only exact JSON field shapes. All token comparisons use the safe
   helper. Added `daemon/src/watcher.mjs` for `web_watch` generations: late
   `webAuth`/`openMux` results close and never install/stream, superseded
   watchers close mux/subscription, stale callbacks/errors are suppressed,
   stream setup failure closes the mux and emits one typed `WEB_STREAM` error.
   DEBUG unknown-event logging records only a sanitized type and safe key names,
   never values.
5. **Remote connector/Core state paths.** Connector state dir creation now walks
   from `/` with anchored `openat`/`mkdirat` (`O_DIRECTORY|O_NOFOLLOW`), creates
   missing components `0700`, rejects `.`/`..`/root/symlink ancestors and
   requires an existing final dir to be owned by the effective user with no
   group/world bits; it never chmods an existing dir. Config, manifest, runtime
   executable, journal leaves, commit marker and lock reject symlinks/non-regular
   leaves (`O_NOFOLLOW`, regular-file check on Unix); Core `R8bState::load`
   rejects symlinked state dir/state file/marker without following them.
6. **Docs.** `docs/R7_API.md` (route grant/capability split, Task
   accepted/correlation semantics, history contract), `docs/R8B_REMOTE.md`
   (state/config file checks), `README.md`/`ROADMAP.md` (R8b merged status and
   this pre-R9 pass, R9 still not started), and this evidence file.

## Changed files (47)

- Protocol/schema: `crates/harnessport-protocol/src/history.rs` (new),
  `crates/harnessport-protocol/src/lib.rs`,
  `crates/harnessport-protocol/src/schema.rs`, `sdk/schema/v1/history.json`
  (new).
- Adapters: `adapters/codex/{adapter.mjs,manifest.json}`;
  `adapters/dsh/{adapter.mjs,manifest.json,normalize.mjs}`;
  `adapters/dsh/transports/{sdk.mjs,web.mjs}`;
  `adapters/dsh/test/{adapter.test.mjs,sdk.test.mjs}`;
  `adapters/node-mock/{index.mjs,manifest.json}`;
  `adapters/opencode/{adapter.mjs,manifest.json}`;
  `adapters/pi/{adapter.mjs,manifest.json,normalize.mjs}`.
- Core/protocol integration: `crates/harnessport-core/src/plugin_process.rs`,
  `crates/harnessport-core/src/r7.rs`, `crates/harnessport-core/src/remote.rs`,
  `crates/harnessport-core/tests/fixtures/r7-adapter.mjs`,
  `crates/harnessport-core/tests/r7_api.rs`;
  `crates/harnessport-mock-adapter/src/main.rs` and its
  `tests/{codex_adapter.rs,dsh_watch_events.rs,ipc_contract.rs,pi_adapter.rs}`;
  `crates/harnessportd/tests/r7_daemon.rs`.
- Remote connector: `crates/harnessport-remote-connector/src/{config.rs,journal.rs}`,
  `crates/harnessport-remote-connector/tests/{connector.rs,dispatch.rs}`.
- Gateway: `daemon/src/{server.mjs,security.mjs,watcher.mjs}`,
  `daemon/test/{backend-install.mjs,pre-r9-hardening.mjs,pre-r9-security.mjs,pre-r9-watcher.mjs}`
  (`security.mjs`, `watcher.mjs` and the three pre-R9 test files are new).
- Documentation: `README.md`, `ROADMAP.md`, `docs/R7_API.md`,
  `docs/R8B_REMOTE.md`, `docs/reviews/2026-12-31-pre-r9-hardening.md` (new).

## Executed gates (F:-only, this pass)

Environment: Linux `6.18.58.1-microsoft-standard-WSL2` x86_64, Node `v22.23.5`,
`rustc/cargo 1.100.1`; repository on F: drvfs (mode bits not enforced); free
space checked above the 8 GiB stop threshold. Commands ran from the isolated
worktree; temporary state and target dirs were outside the repository.

| Command | Exit | Actual result |
|---|---:|---|
| `cargo fmt --all -- --check` | 0 | clean |
| `cargo check -p harnessport-protocol -p harnessport-core -p harnessport-remote-connector -p harnessport-mock-adapter -p harnessportd --all-targets` | 0 | compiled |
| `cargo clippy -p harnessport-protocol -p harnessport-core -p harnessport-remote-connector -p harnessport-mock-adapter -p harnessportd --all-targets -- -D warnings` | 0 | clean |
| `cargo test -p harnessport-protocol` | 0 | **41 passed** (15 lib incl. 5 history; 17 capability; 6 identity; 1 IPC; 2 schema/snapshot) |
| `cargo test -p harnessport-mock-adapter` (runs per target) | 1 | **51 passed, 11 failed** — all 11 failures are F: mode setup blocks at Core state creation (`0700`), not semantic assertion failures: codex 14/0, dsh 6/0, node 7/0, pi 3/0, ipc_contract 21 passed/10 failed, dsh_watch_events 0 passed/1 failed |
| `cargo test -p harnessport-core --test r7_api --no-run` | 0 | 26 tests compiled |
| `cargo test -p harnessport-core --test r7_api` | 101 | **0 passed, 26 failed**; all fail before test bodies at `CoreState` setup because F: drvfs reports `0777` for the state dir (fail-closed check) |
| `cargo test -p harnessportd --test r7_daemon --no-run` | 0 | 2 tests compiled |
| `cargo test -p harnessportd --test r7_daemon` | 101 | **0 passed, 2 failed**; daemon does not start because F: state dir mode is `0777` |
| Targeted `cargo test -p harnessport-core --lib state_load_rejects_symlinked_dir_state_and_marker_without_following` | 0 | 1 passed |
| Targeted `cargo test -p harnessport-remote-connector --lib config::tests::validate_rejects_symlink_manifest_and_runtime_executable` | 0 | 1 passed |
| Targeted `cargo test -p harnessport-remote-connector --lib journal::tests::state_dir_symlink_leaf_and_regular_file_are_rejected` | 0 | 1 passed |
| Targeted `cargo test -p harnessport-remote-connector --lib journal::tests::existing_state_dir_with_group_or_world_access_is_rejected_without_chmod` | 0 | 1 passed (mode 0777 rejected unchanged) |
| Targeted `cargo test -p harnessport-remote-connector --lib journal::tests::journal_leaf_symlinks_and_lock_symlink_are_rejected` | 101 | 0/1 passed; fixture setup rejected at F: `0777` state dir before the symlink assertions |
| Targeted `cargo test -p harnessport-remote-connector --lib journal::tests::new_state_dir_and_ancestors_are_created_owner_only` | 101 | 0/1 passed; created directory reports `0777` on F: instead of `0700` |
| `cargo test -p harnessport-remote-connector --no-run` | 0 | connector lib and `connector`/`dispatch` integration tests compiled |
| `node --check` on all changed/new `.mjs` files | 0 | syntax clean |
| `node --test adapters/*/test/*.test.mjs` | 1 | **85 passed, 1 failed**; sole failure `PATH resolver skips directory and non-executable entries` because F: drvfs treats a non-executable fixture binary as executable; the 37 DSH tests otherwise pass |
| `node daemon/test/pre-r9-security.mjs` | 0 | **7/7** |
| `node daemon/test/pre-r9-watcher.mjs` | 0 | **4/4** |
| `node daemon/test/pre-r9-hardening.mjs` | 0 | **40/40** loopback E2E checks (fake dsh/plugin/web; only loopback) |
| `bash tools/ci.sh` | 0 | syntax loop + `build-gate` **56/56** + OCR scan **12/12** |
| `node tools/scan-secrets.mjs --ocr` | 0 | 293 enumerated: 188 text files, 3 PNG OCR, 103 non-text-extension files skipped by exact-token text comparison (existing scanner limitation; key-pattern scan still walks them); 1 token compared; no token matches, no key patterns; 3/3 PNG OCR completed |
| `git diff --check` | 0 | clean |
| `cargo test --workspace --no-fail-fast -- --test-threads=4` | 101 | **277 passed, 170 failed, 0 ignored**, 54 suites (37 ok, 17 failed); 159 failure blocks directly show local F: environment constraints (132 Core/daemon `0700` state-dir checks, 14 config/ssh group/world-writable checks, 11 connector `state_dir` owner-only checks, 1 created-dir `777` mode assertion, 1 runtime Unix socket `SUN_LEN` path-too-long); the remaining 11 show only indirect symptoms and are **suspected** F: mode causes pending child stderr/RPC payload or Linux rerun (4 connector integration JSON EOF, 3 `watch_startup` daemon `Disconnected`, 2 connector `serve_io` initialize-error assertions whose error payload is not printed, 2 `PermissionRequired` vs expected `IdentityMismatch`/`InvalidInput` displacements); **not a PASS gate** |

`tools/ci.sh` and the Node tests use synthetic tokens/fixtures only and write
their state under the isolated temporary directory. `scan-secrets.mjs` output
reports paths/counts only, never token values.

## F: drvfs limits / not verified

- F: drvfs ignores `chmod` (directories/files report `0777`). Tests requiring
  `0700` state dirs, `0600` config/identity files or executable-bit fixtures fail
  closed at setup or on expected mode checks:
  - full workspace: **277 passed, 170 failed, 0 ignored**, 54 suites. **159**
    failure blocks directly show local F: environment constraints: 132
    Core/daemon state-dir `0700` checks, 14 config/ssh group/world-writable
    checks, 11 connector state-dir checks, 1 created-dir `777` mode assertion,
    1 runtime Unix socket `SUN_LEN` path-too-long. The remaining **11** blocks
    show only indirect symptoms and are **suspected** F: mode causes, not
    confirmed: 4 connector integration JSON EOF (child stderr suppressed), 3
    `watch_startup` daemon `Disconnected` (daemon stderr unread), 2 connector
    `serve_io` failures at the initialize-response assertion (the RPC error
    payload is not printed), and 2 `PermissionRequired` vs expected
    `IdentityMismatch`/`InvalidInput` code assertions (error message not
    printed). An earlier R8b run directly reproduced the connector config-mode
    EOF and watch-startup state-mode `Disconnected` classes, but this pass did
    not repeat those probes, so these 11 remain unconfirmed until child
    stderr/RPC payload or the Linux rerun resolves them. No unrelated semantic
    assertion failure was directly observed in the 159 explicit blocks; the 11
    indirect failures are not claimed as proven F: drvfs causes;
  - `r7_api`: 0/26 passed (all setup mode blocks);
  - `r7_daemon`: 0/2 passed (daemon startup mode block);
  - mock adapter: 11 failed at setup (10 `ipc_contract`, 1 `dsh_watch_events`);
  - connector lib: 6 passed / 9 failed in the full run: 6 journal fixtures
    directly rejected by the owner-only `state_dir` check, 1 created-dir
    `777` mode assertion, and 2 `serve_io` initialize-error assertions
    (suspected mode, payload not printed); the two targeted
    symlink/insecure-mode rejection tests pass;
  - connector integration `connector`: 0/4; `dispatch`: 0/5; both fail before
    handshake because the fixture config is `0777`; the connector target compiled;
  - adapter Node: 1/86 fails because non-executable fixture file is executable on
    F:;
  - remaining failures are the pre-existing environment blocks listed above
    (runtimes Unix socket path length, etc.).
- **NOT RUN / REQUIRED NEXT:** a mode-enforcing Linux coordinator must run the
  full Rust workspace, `r7_api` (26), `r7_daemon` (2), mode-dependent connector
  tests and adapter Node suite on the exact PR head, plus repository CI/catalog
  and full secret/OCR scan. Local F: results in this document are not a full
  gate pass and must not be reported as one.
- **NOT VERIFIED:** real DSH/Pi/OpenCode/Codex runs, provider models, real
  SSH/remote hosts, remote Docker/Podman, container runtime, Windows/macOS,
  actual power-loss durability, and native history/transcript completeness.
  No R9/UI work, no merge/release, no force-push, no real install/API call.

## Open review items / next step

- PR is ready for owner review only after the Linux coordinator gate above is
  green (or every remaining failure is explicitly attributed and accepted).
  Merge, release and R9 each need separate owner approval. Suggested next step:
  run the Linux coordinator gate on this PR's exact head and attach the mode-
  enforcing results.
