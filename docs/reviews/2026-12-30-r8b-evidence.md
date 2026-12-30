# R8b evidence — 2026-12-30

Status: **implementation branch for Issue #23; one grouped PR, not merged
yet**. Rework (2026-12-30) was verified **F:-only** with no C: fallback and no
weakened mode checks. Fixture/direct gaps: in-memory/direct unit suites pass,
while mode-dependent fixtures and suites requiring 0700 state dirs or
executable bits are **BLOCKED** on F: drvfs. **Real SSH/network/remote host,
real remote Docker/Podman, real remote Engine Adapters/Tasks and Windows/macOS
gates are BLOCKED / NOT VERIFIED**. This is not production certification and
does not close the R8a runtime gate (Issue #18 remains OPEN). R9/UI was not
started.

## Scope and invariants

- Branch `impl/r8b-remote` in isolated worktree
  `.dsh-worktrees/worktree/impl/r8b-remote`; base
  `f89234ae4f71acab9af00f1daa000ec77da833a6`. Main checkout dirty state,
  existing stash, hooks and worktrees were preserved. No merge/force-push.
- One grouped implementation PR per approved plan
  `docs/superpowers/plans/2026-12-30-r8b-remote-hosts.md` (Issue #23,
  approval comment `8210040791`; review acceptance criteria `8209975925`).
- No real SSH/network connection, no real remote host/connector installation,
  no Docker/Podman container/image operation, no WSL distro start, no
  QEMU/KVM, no C: writes, no system install/change, no paid CI. All rework
  work, test state and logs are on F:; the earlier pre-rework run used
  ephemeral `/tmp` for hermetic test state only and is superseded.
- Environment: Ubuntu 26.04.1 LTS on Linux
  6.18.58.1-microsoft-standard-WSL2 x86_64. `rustc 1.100.1
  (20ddd0171 2026-11-25)`, `cargo 1.100.1 (3acc79c0c 2026-11-05)`,
  Node `v22.23.5`. `docker`/`podman` were not invoked; no real runtime or SSH
  server was used.
- Rework worktree: same `impl/r8b-remote` worktree, base
  `f89234ae4f71acab9af00f1daa000ec77da833a6`, pre-rework branch tip
  `ba33671b2f4f1aba572056322e16d11900f6e5e1`. Rework edits are committed
  normally on top; no merge/force-push/Issue/PR changes beyond updating the
  existing PR #24 and Issue #23 comment.
- Log directory for rework: `/mnt/f/_tmp/r8b-rework-2026-12-30/logs/` (F:).
  Earlier pre-rework logs remain in `/mnt/f/_tmp/r8b-impl-2026-12-30/logs/`
  and are historical only.
- Rework test state and `TMPDIR` are under
  `/mnt/f/_tmp/r8b-rework-2026-12-30/tmp` (F:). No `/tmp` or C: build/test
  fallback was used. F: 9p drvfs reports `0777 triag:triag` for every file/dir
  after `chmod`; `fsync` on files/dirs succeeds but POSIX mode/executable bits
  are not enforced. `mount -o loop` for an ext4 scratch image failed with rc
  32; no remote runtime/WSL/QEMU/loop workaround was used, so mode-dependent
  positive tests are honestly **BLOCKED** on F: rather than waived. The prior
  pre-rework 385-pass run on ext4 `/tmp` is superseded by this F:-only
  rework gate and is not reused as current evidence.
- Rework RED/GREEN: the 15 new Core regression tests were first run against
  the pre-rework code (`red-core-remote-tests.log`): **14 failed, 7 passed**
  (6 pre-existing tests + 1 new test passed; the other 14 new tests failed).
  After implementation (`core-lib-tests-all-1.log`): Core `remote::tests`
  **15 passed, 6 failed**; all 6 remaining failures are F: drvfs mode blocks
  (5 pre-existing + 1 new mode-gated ssh argv test), and the Core lib total is
  **28 passed, 11 failed** where the other 5 failures are pre-existing 0700
  state-dir checks. Connector journal/framing/dispatch tests were added
  alongside their fixes; there is **no pre-fix RED run** for those connector
  tests (they did not replace an earlier green test) and they are reported
  GREEN only.
- SSH transport tests use fake `ssh` scripts or an in-process fake peer; the
  connector tests use fake adapter/runtime fixtures and temporary journals.
  No real host key, credential, prompt, history or user data was read or
  stored. `dispatch`/state/event journals contain only synthetic test data.

## Executed gates (rework final runs, F:-only)

| Command | Exit | Result | Log |
|---|---:|---|---|
| `cargo fmt --all -- --check` | 0 | clean | `fmt-check-final.log` |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 | clean | `clippy-workspace-final.log` |
| `cargo test --workspace --no-fail-fast -- --test-threads=4` | 101 | **256 passed, 151 failed, 0 ignored**, 54 suites; all 151 failures diagnostically attributed to F: drvfs environment blocks (table and per-test diagnostics below); **not a PASS gate** | `full-cargo-test-workspace-2.log` |
| `node --test adapters/*/test/*.test.mjs tools/scan-secrets.test.mjs` | 1 | **83 passed, 1 failed, 0 skipped**; failure `PATH resolver skips directory and non-executable entries` because F: drvfs does not enforce executable bits (input `hp-dsh-noexec-*/dsh` was treated as executable) | `node-tests.log` |
| `node daemon/test/catalog.mjs` | 0 | **8/8** | `node-catalog.log` |
| `node tools/scan-secrets.mjs --ocr` on tracked-tree archive | 0 | **183 of 284 enumerated files scanned: 180 UTF-8 text + 3 PNG OCR; 101 skipped (100 other, including `.rs`/`.toml` and new `tests/dispatch.rs`, + 1 NUL-skipped `rollback.log`); no token/key-pattern matches in scanned content only** | `ocr-tracked.log` |

### F: drvfs workspace failures (all environment-blocked)

`cargo test --workspace` was run entirely on F:. Full test names are in
`full-cargo-test-workspace-2.log`; suite breakdown:

| Package / target | Passed / failed | Cause on F: |
|---|---:|---|
| harnessport-core lib | 28 / 11 | 5 pre-existing 0700 state-dir checks; 6 `remote::tests` local file mode checks |
| core tests `auth_security` | 2 / 4 | 0700 state dir rejected |
| core tests `local_api` | 6 / 24 | 0700 state dir rejected |
| core tests `r7_api` | 0 / 22 | 0700 state dir rejected |
| core tests `r8a_api` | 0 / 40 | 0700 state dir rejected |
| core tests `remote` | 0 / 10 | 1 state-dir 0700 check; 9 R8b config file `0777` rejected fail-closed |
| mock-adapter `dsh_watch_events` | 0 / 1 | 0700 state dir/core start rejected |
| mock-adapter `ipc_contract` | 21 / 10 | 0700 state dir/core start rejected |
| connector tests `connector` | 0 / 4 | connector config `0777` rejected before handshake (empty JSON response) |
| harnessport-runtimes lib | 13 / 1 | `bind unix socket` returns `EOPNOTSUPP` on F: |
| harnessportd `doctor` | 2 / 12 | 0700 state dir/daemon start rejected |
| harnessportd `r7_daemon` | 0 / 2 | daemon start 0700 state dir rejected |
| harnessportd `r8a_daemon` | 0 / 4 | daemon start 0700 state dir rejected |
| harnessportd `r8b_daemon` | 0 / 3 | daemon state dir 0700 rejected |
| harnessportd `watch_startup` | 0 / 3 | state dir 0700 rejected at daemon start (client sees `Disconnected`) |
| all other 39 suites | pass | — |

No semantic assertion failure other than the expected mode-code displacement
(existing `InvalidInput`/`IdentityMismatch` expectations now hit
`PermissionRequired` first) was observed in these F: failures.

**Diagnostic attribution of all 151 failures (not inferred from suite counts):**
`failure-diagnostics.log` parses the 151 `test ... FAILED` lines and matches
all 151 to their corresponding 151 `---- <name> stdout ----` panic blocks
(sequence match per suite), yielding: **128** explicit 0700 state-dir checks
(`небезопасные права каталога состояния / нужен доступ только владельцу`),
**13** explicit mode permission errors (`не должен быть group/world-writable`),
**1** explicit unix-socket `EOPNOTSUPP`, **2** mode-code assertion displacement
(`PermissionRequired` vs `InvalidInput`/`IdentityMismatch`), **4** connector
tests whose captured panic is `json response: EOF` because the test fixture
suppresses child stderr, and **3** `watch_startup` tests whose captured panic
is `daemon не сообщил адрес: Disconnected` because the daemon's stderr is piped
but unread. The last two groups are indirect in the test output; both are
resolved by direct reproduction on the exact fixture artifacts from that run
(`diagnostic-repros.log`): all 4 connector configs have mode `777` and the
shipped binary exits 1 with `remote config не должен быть group/world-writable`;
all 3 watch state dirs have mode `777` and `harnessportd` exits 1 with
`небезопасные права каталога состояния: нужен доступ только владельцу (0700)`.
These attributions sum to 128 + 13 + 1 + 2 + 4 + 3 = **151**; the confirmed
gate result remains **256 passed, 151 failed, 0 ignored** (not a PASS).

### Focused rework suites

| Suite | Result | Log |
|---|---|---|
| `cargo test -p harnessport-core --lib remote::tests::` | **15 passed, 6 failed** (6 are F: mode blocks: config/ssh argv/pin/channel-exit); 14 of 15 new tests pass, the one new mode-gated positive ssh argv test is F:-blocked; `known_hosts` is the only pre-existing passing test on F: | `core-lib-tests-all-1.log`, pre-fix RED `red-core-remote-tests.log` |
| `cargo test -p harnessport-remote-connector --lib` + `--test dispatch` | **5 passed, 0 failed** and **4 passed, 0 failed** (7 added connector tests: journal atomic-write fault injection, 2 framing, 4 dispatch; direct config/journal fixtures bypass config-file mode check; production `ConnectorConfig::load` remains fail-closed) | `connector-lib-dispatch-tests-2.log` |

Tracked-tree OCR method: `git archive HEAD` exported to an F: scratch
directory (same method as prior R8a evidence; untracked nested worktrees/target
are never scanned). The scanner's summary line `файлов всего: 284; текст: 181;
PNG: 3; прочее: 101` sums to 285 because
`docs/reviews/2026-12-28-r8a-t3-attempt1/rollback.log` is classified as text
but contains NUL, so it is appended to `skipped` without leaving `textFiles`.
Distinct archive split is 181 text-classified (180 scanned as UTF-8 + 1
NUL-skipped), 3 PNG OCR, 100 other (the previous 99 plus new untracked-now-
tracked `crates/harnessport-remote-connector/tests/dispatch.rs`) = 284 unique
files.

Scanner source confirms the overlap: `tools/scan-secrets.mjs:109-118` classifies
text by `TEXT_EXT`, seeds `skipped` with non-text/non-PNG files, then appends a
NUL-containing text file to `skipped` without removing it from `textFiles`;
line 227 prints `textFiles.length` and `skipped.length`, yielding the
285-element sum. The 100+1 breakdown is not printed by the scanner; a separate
per-file recheck of the same 284-file archive (same basename/TEXT_EXT rules,
saved as `ocr-split-check.log` with inline per-file classification output)
found: total 284, text 181, PNG 3, initial other 100, NUL only
`docs/reviews/2026-12-28-r8a-t3-attempt1/rollback.log`; scanned = 180 text + 3
PNG = 183, skipped = 100 + 1 = 101, and 181 + 3 + 100 = 284.

**Coverage limitation:** the scanner's `TEXT_EXT` list does not include
`.rs`, `.toml`, `.py`, and other extensions, so the 100 "other" files
(including all Rust sources such as
`crates/harnessport-adapter-host/src/lib.rs`, the new
`crates/harnessport-remote-connector/tests/dispatch.rs`, and `Cargo.toml`) and
the NUL-containing log were enumerated but **not scanned**. Therefore "0
matches" means **0 matches in the 180 UTF-8 text files + 3 PNG OCR that were
actually scanned**, not across all 284 enumerated files. This is a pre-existing
limitation of `tools/scan-secrets.mjs`, unchanged in R8b; Rust/Node tests and
fmt/clippy cover code behavior but are not secret scanning.

Scans were run on the rework implementation/docs commit `git archive HEAD`;
the run exited 0 with no token/key-pattern matches in the scanned content. The
pre-push history hook likewise reported its own text/PNG scan (with binary
others reported separately) and no matches; that report covers only what the
hook scanned and does not establish coverage of unscanned files.

Pre-rework focused suites (all exit 0 on ext4 `/tmp`; superseded by the
F:-only rework table above and kept only as history) were: Core unit 6/0,
Core integration 10/0, connector binary 4/0, shipped daemon 3/0. The workspace
total then was 385 tests (25 new R8b implementation tests on the earlier
360-test baseline). The rework adds 15 Core unit tests and 7 connector
unit/direct tests (journal atomic-write, 2 framing, 4 dispatch = 22 new;
385 + 22 = 407 total enumerated by the F: workspace run, which reports 256
passed/151 failed, and 54 suites).

Schema snapshot: generated/updated `sdk/schema/v1/remote-host-status.json`,
`remote-capabilities.json`, `remote-event.json`; additive enum/field changes
are reflected in regenerated `environment-descriptor.json`,
`jsonrpc-response.json`, `port-error.json`. In the F: rework run
`harnessport-protocol` `tests/schema.rs` passed (2/0). `tools/scan-secrets.test.mjs`
passed; Node tests are 83/84 with the one exec-bit test blocked on F: and
catalog 8/8 passed.

## What is covered by fixtures

- **Core unit (`remote::tests`, 21; 15 pass / 6 F:-blocked):**
  - original 6: exact pinned SSH argv and hardening options; active
    `ssh_config` rejected before spawn, comment-only config never passed to
    ssh; host key pin mismatches and unsafe paths rejected; `known_hosts`
    rejects hashed/wildcard/comma/multiple lines; strict config rejects
    unknown fields; `SshChannel` detects an already-exited ssh child before
    the next RPC.
  - rework 15: no mode-probe canary/symlink clobber (mode checks unconditional);
    local path ambiguity/spaces/escapes/OpenSSH `%` tokens rejected;
    exact `-i` identity and `UserKnownHostsFile` effective path argv
    (F: blocked by mode); Core state save ignores pre-existing fixed `.tmp`
    symlink and never clobbers canary; failed state save cleans only its own
    unique temp; `SshInner::read_line` bounds oversized no-newline frame and
    keeps normal frame; poll events revocation/expiry/channel-replacement
    during await returns no events and does not advance cursor; refresh
    inventory config-change fails closed without stale cache; stale adapter
    transport fails closed after config change before send; dispatch config
    change during await is `unknown` with no result; detach ambiguity without
    `daemon_id` fails closed without mutation; refresh inventory invalidates
    observe attachments when daemon changes; attach rejects candidate absent
    from latest inventory.
- **Core integration (`tests/remote.rs`, 10; all 10 F:-blocked by config
  mode):**
  - trusted peer: capabilities flags, configured→online with one launch,
    sanitized runtime/container/detail, observe attach/detach, only
    `runtime.inventory`/`container.inspect` calls, no mutation methods,
    attachment marked interrupted after state reload, offline detach makes zero
    RPCs;
  - handshake mismatch (env/connector/host OS/protocol/epoch) fails closed
    before inventory; zero channel calls;
  - pinned epoch mismatch on reconnect returns `JOURNAL_UNAVAILABLE` with no
    peer calls and keeps persisted epoch;
  - exact container identity/grants: wrong daemon after inspect → `403`,
    wrong returned container id → `501 NOT_VERIFIED`, missing/expired inspect
    grant → `403` before inspect, no persisted attachment;
  - bearer/grant enforcement before remote RPC: no grants → `403` and zero
    launches/calls; missing bearer → `401`; expired inventory grant → `403`
    before RPC;
  - events: foreign env/epoch/stream filtered, `host_id` rewritten from Core
    config, duplicate `event_id` deduped, wrong epoch → `409` pre-RPC, foreign
    connector journal epoch → `409`, cursor/epoch/seen ids persist across
    state copy + Core restart;
  - reconnect: bounded `max_attempts: 2`/10ms–20ms test config produces initial
    launch + 2 retries then `offline`, sanitized `REMOTE_UNAVAILABLE`, no
    further launches; identity mismatch during reconnect stops retries;
  - no config/active ssh_config/bad pin never spawns the marker ssh script;
  - remote R7 Task dispatch: fake adapter discovery; remote engine appears
    under `/v1/remote-hosts/prod/engines` and is filtered from local
    `/v1/engines`; Task POST completes with `sendCount: 1` and exactly one
    peer send; duplicate Task POST and direct duplicate send do not resend;
    simulated ambiguous EngineError stores `unknown` and duplicate returns
    `{accepted:false, status:"outcome_unknown"}` with no peer dispatch;
    unsupported method returns `Unsupported`; copied state + Core restart +
    fresh fake peer replays stored completed result/conflict and duplicate
    Task without a new peer dispatch.
- **Connector binary (`connector.rs`, 4; all 4 F:-blocked at config `0777`):**
  allowlist/handshake fail-closed; corrupt or missing expected journal fails
  closed; open/close refcounts share one adapter child; cross-process dispatch
  at-most-once with two connector processes and conflict rejection.
- **Connector unit/direct rework (`--lib` 5/5, `tests/dispatch.rs` 4/4):**
  token/runtime validation; dispatch result sanitization; journal atomic-write
  fault injection at write/file-sync/rename/parent-sync points propagates
  errors, cleans only its own temp and preserves previous target on pre-rename
  failure; `serve_io` processes a normal initialize frame then bounds a
  just-above-limit payload with and without newline and terminates; direct
  dispatch is sanitized/idempotent and rejects changed fingerprint without a
  second send; terminal journal-save failure returns `JOURNAL_UNAVAILABLE`,
  keeps one send, duplicate/restart fail closed on corrupt journal; corrupt or
  partial journal and missing-half journal fail closed with zero adapter calls.
  These direct tests construct `ConnectorConfig` in memory; production
  `ConnectorConfig::load` fail-closed mode path is blocked on F:.
- **Shipped daemon (`r8b_daemon.rs`, 3; all 3 F:-blocked):** actual
  `harnessportd` binary rejects unsafe R8b config before spawning ssh;
  no-config denies remote routes; auto-connect over fake ssh captures pinned
  argv and serves inventory over the line protocol with exactly one launch and
  no key canary in argv.
- **Observe-only/no-mutation:** all remote container tests assert only
  read-only inventory/inspect calls (and local attach/detach records); no
  remote create/start/stop/remove/exec exists in R8b.

## Issues found and corrected during this implementation

- First full workspace attempt exposed a deadlock in `CoreState::r7_binding_for`:
  it locked `r7_config` twice in one iterator expression while resolving a
  binding. Fixed to one lock; the isolated R7 headless test and then the full
  workspace suite passed. The cancelled run before the fix is not presented
  as evidence; the final clean pre-rework run on ext4 `/tmp` was
  `cargo-test-workspace.log` (superseded by the F:-only rework records).
- Clippy caught collapsible `if`s, an unnecessary `format!`, a manual
  `contains`, `Vec::new`+pushes, `filter(...).last()/next_back()` lint, and an
  internal `too_many_arguments`; tests and `plugin_process` re-exports were
  adjusted without changing behavior (existing `PluginProcess` public path
  preserved for existing adapter tests).
- `SshChannel` originally noticed a dead ssh child only on the next failed
  RPC; added `try_wait`-based child-exit detection and a focused test so the
  reconnect monitor reacts between calls.
- Persisted event streams are re-subscribed on connect/reconnect while keeping
  Core's confirmed cursor (the subscribe response cursor is not allowed to
  skip undelivered events); replayed events still go through `events.poll`.
- Rework superseded the earlier drvfs mode probe and waiver: the predictable
  `.r8b-mode-probe-PID` write/chmod/remove was removed from both Core remote
  config and connector config; POSIX mode checks are now unconditional and
  fail closed on F: drvfs. On F: this intentionally blocks positive fixtures
  instead of skipping assertions. Local path validation now rejects spaces,
  escapes, shell metacharacters and OpenSSH `%` tokens; exact `-i` and
  `UserKnownHostsFile` argv paths are covered by tests.
- Rework hardened durable writes: Core state uses unique `create_new` temp +
  `0600` + file fsync + rename + parent fsync with propagated errors; connector
  journal atomic writes likewise propagate parent open/sync and permission
  errors and clean only their own temp. Dispatch claim failure rolls back with
  zero adapter calls; terminal save/auth failure yields `unknown`/error, never
  false success; connector terminal save failure returns
  `JOURNAL_UNAVAILABLE` and never resends; corrupt/partial journals fail
  closed. Bounded `fill_buf`/`consume` framing prevents accumulating frames
  over `MAX_FRAME_BYTES` in both Core and connector; oversize/no-newline
  terminates the channel. Authz gains post-await grant/generation/channel
  binding rechecks before parsing/response/cursor/state, fresh-inventory gating
  for detail/attach, durable stale-attachment invalidation on daemon change,
  and ambiguity-safe local-only detach (`daemon_id`).
- A rework full-workspace run exposed a test-only flake: the 120 ms poll grant
  TTL test could expire before the gated call started under parallel F: load,
  leaving `channel.started` un-notified (the targeted run passed). The test now
  expires all grants deterministically under the config lock without changing
  generation (test-only `GrantStore::expire_all_for_test`), so it exercises
  expiry during the awaited poll without wall-clock sleep; the full F: run
  completed with the fixed test.

## Not verified / blockers unchanged

- **Real SSH/network:** outbound SSH to any real host, real host-key/auth
  handshake, real network loss/reconnect, and remote connector installation
  are **BLOCKED / NOT VERIFIED**; only fake ssh/peer tests ran.
- **Real remote runtimes/containers:** real remote Docker/Podman inventory/
  inspect and observe attach/detach are **BLOCKED / NOT VERIFIED**; R8b never
  performs remote container mutations/probe exec (not implemented).
- **Real remote Engine Adapters/Tasks:** real remote R7 discovery/session/Task
  E2E, remote MCP (not implemented), remote cancel (not implemented/verified)
  and Task-in-container (not implemented) are **BLOCKED / NOT VERIFIED**.
- **R8a gate:** Issue #18 remains **OPEN**; R8a native runtime A/B/C and OCI
  build/run remain **BLOCKED / NOT VERIFIED** (R8b does not close them).
- **Platforms:** Windows native and macOS gates were **NOT RUN / BLOCKED** in
  this Linux/WSL2 environment; F: drvfs POSIX ACL enforcement is **NOT
  VERIFIED**. Real remote host smoke requires separate exact owner approval
  and a dedicated test host/account with cleanup/rollback and F: logs.
- **F: mode-enforced positive gates:** the rework was verified F:-only. On F:
  drvfs `0777` is reported for every file/dir and executable/private bits are
  not enforced, so mode-dependent positive fixtures (0700 state dirs, 0600
  config/identity, executable ssh program, connector binary config check),
  Unix-socket daemon tests and the Node exec-bit test are **BLOCKED / NOT
  VERIFIED**; exact failing suites/counts are in the table above. No mode
  check was weakened and no `/tmp` or C: fallback was used.
- **R9/UI:** not started; client `/v1/events` and UI were not changed.
- **Merge:** no merge is performed; the grouped PR awaits owner review.

## Next step (proposed, not started)

After owner review/merge, await separate explicit approval for any real-host
smoke (dedicated test host/account, pinned fingerprint, read-only inventory +
observe, no user data, cleanup/rollback, logs on F:). R9/UI remains a separate
approved phase; R8a Issue #18 remains open.
