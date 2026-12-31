# Pre-R9 hardening evidence — 2026-12-31

Status: **implementation branch `impl/pre-r9-hardening` for Issue #25; one
review PR, not merged at the time of the original pass; no release; R9 not
started then.** PR #26 was subsequently merged at exact `82d56ed` — see
"Post-merge update" below. Base is master
`35a3529a647f51a14255094de6139376f9818c33` (tree
`63d38a1fdc9efd158328b67e2859511a06daf0af`, R8b PR #24). Local verification was
**F:-only** on a mode-non-enforcing drvfs workspace; no semantics/security
checks were weakened and no build/test fallback outside F: was used. Logs and
build artifacts stay outside the repository and are not published.

This document preserves the original pass measured at
`f261388899681e3e802af9b480da9a0a3c758b53`, its docs-only qualification
`093d6bbdf02ebacdaa00518577c4583707ab654c`, Rework #1 (`9e12eb6`) and its
docs-only qualification `db78633`. **Rework #2** is applied on top of those
preserved commits (no rollback/rewrite); full-workspace F: and earlier cloud
gate counts in the original sections are historical results for `f261388`
only, not results for the rework heads. The independent Linux gate on
code-identical `9e12eb6` and the test-only Rework #2 fix are recorded below.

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
   own-process memory. In the original pass DSH send required explicit
   upstream `accepted: true` and a matching session id, and the adapter
   returned full `session_ref` when supplied. Rework #1 below tightens this
   further: DSH web/SDK transports surface explicit upstream `sessionId`/
   `requestId` fields instead of overriding or falling back to requested
   identity, and contradictory fields are rejected (accepted stays false,
   never a completion). Omitted IDs are only RPC-envelope-correlated acks.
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
   Rework #1 documents the residual state-path lifetime/ancestor assumption:
   the preflight dirfds are closed and later operations reopen by string path,
   so trusted owner-controlled ancestry is assumed and the exact TOCTOU limit
   is recorded in `docs/R8B_REMOTE.md` (no anchored-lifetime, real power-loss
   durability or native Windows ACL/reparse claim).
6. **Docs.** `docs/R7_API.md` (route grant/capability split, Task
   accepted/correlation semantics, history contract), `docs/R8B_REMOTE.md`
   (state/config file checks), `README.md`/`ROADMAP.md` (R8b merged status and
   this pre-R9 pass, R9 still not started), and this evidence file.

## Changed files (initial pass 47; rework adds 2 new files → 49 total)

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
- Rework #1 adds `adapters/dsh/test/correlation.test.mjs` and
  `crates/harnessport-core/tests/fixtures/r7-dsh-mixed-adapter.mjs`; it also
  updates the DSH adapter/transports, R7 fixture/tests, journal comment and
  connector dispatch test, and the two API docs listed in the rework section.

## Executed gates at f261388 (pre-rework, F:-only)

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
| `cargo test -p harnessport-core --test r7_api` | 101 | **0 passed, 26 failed**; all fail before test bodies at `CoreState` setup because F: drvfs reports `0777` for the state dir (fail-closed check). Rework #1 adds one test (27 compiled); not rerun on F: |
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
  - `r7_api`: at `f261388`, 26 compiled and 0/26 passed (all setup mode blocks);
  Rework #1 adds one test (27 compiled) and was not run on F: because every
  test would still fail at `CoreState` setup mode check;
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
  full Rust workspace, `r7_api` (27 after rework #1), `r7_daemon` (2),
  mode-dependent connector tests including `dispatch` (5), adapter Node suite
  and the new DSH mixed/correlation tests on the exact PR head, plus repository
  CI/catalog and full secret/OCR scan. Local F: results in this document are not
  a full gate pass and must not be reported as one.
- **NOT VERIFIED:** real DSH/Pi/OpenCode/Codex runs, provider models, real
  SSH/remote hosts, remote Docker/Podman, container runtime, Windows/macOS,
  actual power-loss durability, and native history/transcript completeness.
  No R9/UI work, no merge/release, no force-push, no real install/API call.

## Rework #1 (2026-12-31, applied on preserved 093d6bb)

Rework base is the preserved local commit
`093d6bbdf02ebacdaa00518577c4583707ab654c` (docs-only qualification; its parent
is `f261388899681e3e802af9b480da9a0a3c758b53`). No rollback/rewrite or
force-push was performed. Rework adds two files and modifies the DSH
adapter/transports/tests, R7 fixture/tests, journal documentation comment,
connector dispatch test and API docs; branch diff vs master is 49 files.

### Rework #1 changes (local Rust runtime pending; independent gate in Rework #2)

1. **R7 noncanonical history fixture (`r7_api.rs`).**
   `manifest_with_env` now JSON-encodes every extra-env key and value
   (`process.env[JSON_KEY] = JSON_VALUE`) instead of emitting unquoted JS
   identifiers for values `legacy`/`foreign`/`malformed`/`unsupported`.
   Numeric-string settings remain valid because the fixture uses `Number(...)`.
   The fixture records an optional `R7_FIXTURE_HISTORY_TRACE` startup/`getHistory`
   marker. The four-mode test now contains assertions that each mode's fixture
   actually started, that `legacy`/`foreign`/`malformed` reached `getHistory`,
   that `unsupported` was rejected before `getHistory` by the capability
   pre-check, and that every mode returned HTTP 501 with no fixture transcript
   text. These Rust assertions were compiled only and have not been executed;
   their runtime result is pending the Linux gate.
2. **Terminal journal-save regression (`dispatch.rs`).**
   The production fail-close was preserved: `journal.json` is a directory after
   the gated overwrite, so `Connector::load` fails up front with typed
   `JournalUnavailable` instead of constructing a connector that only fails at
   initialize. The regression now asserts that typed load refusal, retained
   directory path, retained readable durable backup containing the dispatch id,
   and `send_count == 1`; a duplicate dispatch through the stale connector is
   also expected to fail closed without reaching the adapter. The updated
   regression was compiled only and not executed locally; runtime confirmation
   is pending the Linux gate. R8a's Unix-socket EPERM test was not touched (#18
   remains OPEN).
3. **DSH history capability truthfulness (`adapters/dsh/adapter.mjs`).**
   `history.read` is advertised as supported only for a standalone SDK-only
   adapter (`own_process_memory_only`). When a web transport is configured,
   discovery lists web sessions; DSH now reports engine-level `history.read`
   unsupported (no limits) with a reason explaining web sessions and
   own-process SDK memory. Default `getHistory` for a discovered web session
   returns typed `UNSUPPORTED`; explicit standalone SDK history remains, with
   no new native features, no retained adapter processes and no history
   storage. Rework adds an actual mixed SDK+web fixture (real `DshAdapter`,
   `DshSdkTransport` and `DshWebTransport` with injected RPC) and an R7
   regression that expects the discovered capability to be false, the web
   session to be listed, and `/v1/sessions/history` to return HTTP 501
   `UNSUPPORTED` instead of an empty successful document. A direct local Node
   stdio smoke of the fixture confirmed only the fixture's own capability,
   session-list and default-`getHistory` behavior; the Rust R7 route regression
   itself was compiled only and not executed.
4. **DSH prompt correlation (`adapters/dsh/transports/{web,sdk}.mjs`,
   `adapter.mjs`).**
   Transports no longer override upstream `sessionId` with the requested ref or
   fall back to requested identity on missing fields; explicit upstream
   `sessionId`/`requestId` fields are surfaced (or `null` when omitted) with
   upstream acceptance derived from explicit `accepted:true` or the documented
   `messageId` ack shape. The adapter validates explicit fields: any
   contradictory or malformed explicit `sessionId`/`requestId` yields
   `accepted:false` with the actual upstream values, a mismatch correlation and
   no claimed `session_ref`; omitted IDs use only `rpc_envelope` correlation,
   never explicit identity proof. Derived `accepted` is never a terminal
   status, so accepted-only remains unknown for R7; cached completion prevents
   blind resend and ambiguous transport errors remain ambiguous. New
   transport-backed tests cover the actual `DshWebTransport` with injected
   fake RPC (`{accepted:true,sessionId:"different",requestId:"foreign"}`, single
   field contradictions, `null` identity), actual `DshSdkTransport` with a fake
   stdio process (`{messageId}`, omitted fields, contradictory fields), and
   positive explicit/omitted semantics showing no invented `status`.
5. **P2 state-path/documented limits.**
   `docs/R8B_REMOTE.md` and `journal.rs` now state explicitly that the
   anchored `openat`/`mkdirat` walk is a validation preflight only: all dirfds
   close on return, `Journal` stores a `PathBuf`, and `inspect`, lock/action,
   commit-marker and write operations reopen string paths. Security assumes
   `state_dir` is under trusted owner-controlled ancestry; if an untrusted
   party replaces an ancestor between preflight and a later reopen, locks/reads
   can be redirected (residual TOCTOU). No anchored-lifetime rewrite was made
   because rejecting writable shared temp roots would change existing/F:
   behavior and a full dirfd-handle rewrite is out of scope. No real power-loss
   durability or native Windows ACL/reparse-point protection is claimed;
   Windows remains NOT VERIFIED. `docs/R7_API.md` now states that Core validates
   `parent_id`/`ordinal` only (not `timestamp`; `timestamp` is not part of the
   canonical schema/projection), matching `history.rs`.

### Rework #1 local verification (F:-only, targeted; full workspace not rerun)

Environment: WSL2 Linux `6.18.58.1-microsoft-standard-WSL2` x86_64, Node
`v22.23.5`, `rustc/cargo 1.100.1`; F: drvfs; temporary files/TMPDIR under the
F: scratch root; reused existing F: target directory; free space 11 GiB at
completion (above the 8 GiB stop threshold). No full-workspace or new target
build was performed in rework #1.

| Command | Exit | Result |
|---|---:|---|
| `cargo fmt --all -- --check` | 0 | clean |
| `cargo test -p harnessport-protocol` | 0 | **41 passed** (15 lib incl. history, 17 capability, 6 identity, 1 IPC, 2 schema) |
| `cargo test -p harnessport-core --test r7_api --no-run` | 0 | 27 tests compiled (not run on F:; would fail `CoreState` 0700 setup) |
| `cargo test -p harnessport-remote-connector --test dispatch --no-run` | 0 | 5 tests compiled (not run on F:; fixture config 0777 mode setup) |
| `cargo clippy -p harnessport-core -p harnessport-remote-connector --tests -- -D warnings` | 0 | clean |
| `cargo test -p harnessport-mock-adapter --test pi_adapter --test codex_adapter` | 0 | **17 passed** (codex 14/14, pi 3/3) through production `ProcessAdapter` |
| `node --test adapters/dsh/test/adapter.test.mjs adapters/dsh/test/web.test.mjs adapters/dsh/test/correlation.test.mjs` (F: TMPDIR) | 0 | **35 passed** (includes 5 new transport-backed correlation/history tests); `sdk.test.mjs` still has the known F: executable-bit fixture limitation, and full Node suite was not rerun |
| `node --test adapters/pi/test/*.test.mjs adapters/codex/test/*.test.mjs adapters/opencode/test/*.test.mjs` (F: TMPDIR) | 0 | **48 passed** |
| `node --check` on changed/new JS/mjs files | 0 | syntax clean |

Local Node stdio smoke of the new mixed fixture (actual `DshAdapter` with
actual SDK+Web transports, injected web RPC) also returned `history.read`
`{supported:false, limits:null}`, listed `web-1`, and returned typed
`UNSUPPORTED` from default `getHistory`. That smoke checked only the mixed
fixture's direct JSON-RPC behavior, not the Rust R7 HTTP route or the four-mode
history fixture. Target-specific Rust regressions — `r7_api` (27 tests,
including the four-mode history and mixed DSH route cases) and `dispatch`
(5 tests, including terminal-save) — were compiled with `--no-run` only and
produced no runtime pass/fail result locally. They were subsequently executed
by the independent Linux coordinator gate on code-identical `9e12eb6`; results
are recorded in Rework #2 below. Local F: remains compile/Node-only.

### Earlier historical and external gate status (f261388; superseded by Rework #2 for 9e12eb6)

- **Original local F: full workspace at exact `f261388`:** 277 passed, 170
  failed, 0 ignored (54 suites); 159 failure blocks directly show F: mode/path
  constraints and 11 are *suspected* F: causes pending child stderr/RPC payload
  or Linux rerun (see original section). Not a PASS gate and not repeated for
  rework #1.
- **`093d6bb`:** only `docs/reviews/2026-12-31-pre-r9-hardening.md` qualification
  changed relative to `f261388`; code was identical.
- **Independent cloud/Linux gate at exact `f261388` (reported by owner):**
  444 passed, 3 failed, 0 ignored across 54 suites; fmt/fetch/clippy
  all-targets/build bins rc0; Node 87/87 including scanner; catalog 6+1
  explicit skip; alignment/gateway/watcher checks and OCR/archive scans
  reported green. **Cloud gate was NOT PASS (444/3)**: failures were
  `r7_history_fails_closed_on_noncanonical_documents`,
  `terminal_save_failure_returns_error_keeps_unknown_and_never_redispatches`,
  and R8a `mount_rejects_runtime_sockets_canonical_dirs_and_aliases` (known
  Unix socket environment, #18 OPEN). Rework #1 directly addresses the first
  two; the third remains unchanged. That cloud result was the prior baseline
  for `f261388`; the Linux coordinator later repeated the full gate on
  code-identical `9e12eb6` (see Rework #2), including 27 `r7_api`, 5 `dispatch`,
  the DSH mixed regression and the four history modes, and must repeat it again
  on the final Rework #2 head.
- **NOT VERIFIED:** real DSH/Pi/OpenCode/Codex runs, native history, real
  SSH/remote/Docker/Podman, Windows/macOS (including native ACL/reparse
  protection), real power-loss durability. No merge/release, no R9, no new
  Issue/PR, no force-push.

## Rework #2 (2026-12-31; test-only fixture fix and independent gate record)

Preserved base: published `db78633a36da528bb1a63c45e62f1b8dfe75bb1f` (docs-only
descendant of `9e12eb6233cbd3142dbba8e8b62e330b73d0b2d6`; base master
`35a3529a647f51a14255094de6139376f9818c33`). No reset/rewrite; previous commits
preserved; no product code changed.

### Independent full Linux gate on exact code `9e12eb6`

Results reported by the independent Linux coordinator (not run locally in this
rework; local F: remains narrow compile/static only):

- `fmt`/`fetch`/`clippy` workspace all-targets/build bins: rc 0.
- Rust: 54 suites, **446 passed / 2 failed / 0 ignored**.
- `r7_api`: **26 passed / 1 failed**. Passed
  `r7_history_fails_closed_on_noncanonical_documents` and
  `r7_dsh_mixed_sdk_web_reports_history_unsupported_not_empty_success`.
  Failed `r7_discovery_two_installations_in_one_environment_are_distinct` at
  `r7_api.rs:1764` with `PermissionRequired` `"discovery вернул сессию чужого binding"`.
- `dispatch` (remote connector): **5/5**, including
  `terminal_save_failure_returns_error_keeps_unknown_and_never_redispatches`.
  That test belongs to `crates/harnessport-remote-connector/tests/dispatch.rs`,
  not to `r7_api`; the earlier attribution was corrected here without changing
  the historical gate result.
- Node: **92/92**; catalog: 6 fixture + 1 real skip; gateway:
  **7/7 + 4/4 + 40/40**.
- Actual synthetic web response with contradictory IDs was rejected with
  preserved foreign identity (`accepted:false`); mixed SDK+web capability was
  false and returned `UNSUPPORTED`.
- Archive: 294/294 blobs; OCR 3, 288 generic non-PNG non-NUL with 0 key hits,
  3 NUL excluded; no real token lookup.
- Independent re-review (Astra) of the exact delta found no additional product
  blockers.
- Second failure: pre-existing R8a `UnixListener` socket EPERM (Issue #18),
  left unchanged; no bypass.

### Cause and test-only fix

`r7_api.rs:1730-1731` in `installation_binding` passed
`&format!("{installation:?}")` and `&format!("{session_id:?}")` into
`manifest_with_env`, which after Rework #1 JSON-encodes every `extra_env` value.
The values were therefore double-encoded and contained literal quote characters;
the fixture's discovery session identities did not match the bindings, so the
existing fail-close rejected them with `PermissionRequired`. Rework #2 passes
the raw `installation` and `session_id` values, keeping `manifest_with_env` as
the single JSON-encoding boundary and leaving the fail-close and assertions
unchanged. Inspection of all other `extra_env` callers found only raw values:
static history-mode strings, numeric strings/delays, a trace path, and fixture
list delay; none were pre-quoted. No product code changed.

### Rework #2 local verification (F:-only, narrow; runtime not run locally)

Environment: same WSL2 Linux/Node/rustc stack; F: drvfs; reused existing F:
target; TMPDIR under F: scratch root; free space 11 GiB; no full F tests, no new
target, no cleanup, no C: builds/tmp, no runtime/SSH/paid API.

| Command | Exit | Result |
|---|---:|---|
| `cargo fmt --all -- --check` | 0 | clean |
| `cargo test -p harnessport-core --test r7_api --no-run` | 0 | 27 tests compiled only; runtime NOT RUN locally |
| `cargo clippy -p harnessport-core --tests -- -D warnings` | 0 | clean |

`r7_api` was not executed locally because F: drvfs does not enforce the 0700
Core state-dir setup. The Linux coordinator must repeat the exact independent
full gate on the final Rework #2 head and record actual results; local
compiled-only checks are not a runtime PASS.

## Post-merge update: PR #26 accepted and merged

PR #26 merged as exact
`82d56ed97fc2512876d24ab90bdc7c0935cc6e0c` (tree
`a68e9032329bdd0b3010a3bf05d1a75902aa6599`), parent
`35a3529a647f51a14255094de6139376f9818c33`. Final independent fixture/source
acceptance was recorded at exact head
`22d000871a4da89c525a72421ac8ed3c9a304b24`: Rust **447 passed, 1 pre-existing
R8a Unix-socket EPERM, 0 ignored**; Node **92/92**; R7 **27/27**; dispatch
**5/5**; gateway **51/51**; build, fmt and clippy passed. The full workspace
gate remains non-green only because of the documented Issue #18 environment
limitation; Issue #18 stays OPEN and real runtime/remote/native platform
acceptance remains outstanding. R9 was not started at PR #26 merge.

The Rework #2 fixture fix above is what moved the independent R7 result from
26/1 to 27/27. R9 is a separate phase: design was approved 2026-12-31 18:25
Vladivostok, plan approved 18:28:57 (Sentinel
`7dc0f651ef488191b2b907b9b10635c0`), and the R9 implementation is Issue #27 on
a separate branch/PR. R9 results are recorded in
`docs/reviews/2026-12-31-r9-frontend.md` and are not added to or reused as
pre-R9 counts.

## Open review items / next step

- Rework #2 is a test-only fix on top of published `db78633`; prior commits are
  preserved and no product code was changed.
- The independent Linux gate on `9e12eb6` was 446 passed / 2 failed: the
  `r7_discovery_two_installations_in_one_environment_are_distinct` fixture
  double-encoding failure is addressed by Rework #2; the remaining R8a
  `UnixListener` EPERM failure is the known environment limitation (Issue #18
  OPEN, not bypassed). The Linux coordinator must repeat the exact independent
  full gate on the final Rework #2 head and attach the mode-enforcing results.
- PR is ready for owner review only after that gate is green (or every remaining
  failure is explicitly attributed and accepted). Merge, release and R9 each
  need separate owner approval.
