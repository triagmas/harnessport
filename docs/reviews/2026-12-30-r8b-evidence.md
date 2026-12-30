# R8b evidence — 2026-12-30

Status: **implementation branch for Issue #23; one grouped PR, not merged
yet**. Fixture/hermetic gates PASS; **real SSH/network/remote host, real
remote Docker/Podman, real remote Engine Adapters/Tasks and Windows/macOS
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
  QEMU/KVM, no C: writes, no system install/change, no paid CI. All work and
  logs are on F:; only ephemeral hermetic test state used `/tmp`.
- Environment: Ubuntu 26.04.1 LTS on Linux
  6.18.58.1-microsoft-standard-WSL2 x86_64. `rustc 1.100.1
  (20ddd0171 2026-11-25)`, `cargo 1.100.1 (3acc79c0c 2026-11-05)`,
  Node `v22.23.5`. `docker`/`podman` were not invoked; no real runtime or SSH
  server was used.
- Log directory:
  `/mnt/f/_tmp/r8b-impl-2026-12-30/logs/` (on F:).
- Ephemeral test state: `TMPDIR=/tmp/harnessport-r8b-test-tmp` because
  `CoreState::new`/`StateDir::open` requires POSIX `0700`, while the F: drvfs
  mount reports `0777` for directories. This follows the prior R8a evidence
  precedent; logs and repository/worktree files remain on F:, and no user or
  real runtime state was touched. This is an environment adaptation for
  hermetic tests, not weakened production permission checks; F: drvfs ACL
  enforcement remains **NOT VERIFIED**. Unit fixtures set POSIX modes so they
  pass on both drvfs and ext4.
- SSH transport tests use fake `ssh` scripts or an in-process fake peer; the
  connector tests use fake adapter/runtime fixtures and temporary journals.
  No real host key, credential, prompt, history or user data was read or
  stored. `dispatch`/state/event journals contain only synthetic test data.

## Executed gates (final runs)

| Command | Exit | Result | Log |
|---|---:|---|---|
| `cargo fmt --check` | 0 | clean | `fmt.log` |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 | clean | `clippy.log` |
| `cargo test --workspace` | 0 | **385 passed, 0 failed, 0 ignored**, 53 suites | `cargo-test-workspace.log` |
| `node --test adapters/*/test/*.test.mjs tools/scan-secrets.test.mjs` | 0 | **84 passed, 0 failed, 0 skipped** | `node-tests.log` |
| `node daemon/test/catalog.mjs` | 0 | **8/8** | `catalog.log` |
| `node tools/scan-secrets.mjs --ocr` on tracked-tree archive | 0 | **183 of 283 enumerated files scanned: 180 UTF-8 text + 3 PNG OCR; 100 skipped (99 other, including `.rs`/`.toml`, + 1 NUL-skipped `rollback.log`); no token/key-pattern matches in scanned content only** (scanner summary shows `прочее: 100` due the known double-count) | `ocr-tracked.log` |

Tracked-tree OCR method: `git archive <tree>` exported to
`/mnt/f/_tmp/r8b-impl-2026-12-30/tracked-tree/` (same method as prior R8a
evidence; untracked nested worktrees/target are never scanned). The scanner's
summary line `файлов всего: 283; текст: 181; PNG: 3; прочее: 100` sums to 284
because `docs/reviews/2026-12-28-r8a-t3-attempt1/rollback.log` is classified as
text but contains NUL, so it is appended to `skipped` without leaving
`textFiles`. Distinct archive split is 181 text-classified (180 scanned as
UTF-8 + 1 NUL-skipped), 3 PNG OCR, 99 other = 283 unique files.

Scanner source confirms the overlap: `tools/scan-secrets.mjs:109-118` classifies
text by `TEXT_EXT`, seeds `skipped` with non-text/non-PNG files, then appends a
NUL-containing text file to `skipped` without removing it from `textFiles`;
line 227 prints `textFiles.length` and `skipped.length`, yielding the
284-element sum. The 99+1 breakdown is not printed by the scanner; a separate
per-file recheck of the same 283-file archive (same basename/TEXT_EXT rules,
saved as `logs/ocr-split-check.log`) found: total 283, text 181, PNG 3,
initial other 99, NUL only `docs/reviews/2026-12-28-r8a-t3-attempt1/rollback.log`;
scanned = 180 text + 3 PNG = 183, skipped = 99 + 1 = 100, and
181 + 3 + 99 = 283. Thus the 100 skipped entries consist of 99 "other" files
plus the one NUL text file.

**Coverage limitation:** the scanner's `TEXT_EXT` list does not include
`.rs`, `.toml`, `.py`, and other extensions, so the 99 "other" files
(including Rust sources such as
`crates/harnessport-adapter-host/src/lib.rs` and `Cargo.toml`) and the
NUL-containing log were enumerated but **not scanned**. Therefore "0 matches"
means **0 matches in the 180 UTF-8 text files + 3 PNG OCR that were actually
scanned**, not across all 283 enumerated files. This is a pre-existing
limitation of `tools/scan-secrets.mjs`, unchanged in R8b; Rust/Node tests and
fmt/clippy cover code behavior but are not secret scanning.

Scans were run on the implementation commit and re-run after the docs-only
OCR qualification commit on `git archive HEAD`; all runs exited 0 with no
token/key-pattern matches in the scanned content. The pre-push history hook
likewise reported its own text/PNG scan (with binary others reported
separately) and no matches; that report covers only what the hook scanned and
does not establish coverage of unscanned files.

Focused R8b suites (all exit 0; logs in `/mnt/f/_tmp/r8b-impl-2026-12-30/logs/`):

| Suite | Result | Log |
|---|---|---|
| `cargo test -p harnessport-core --lib remote::tests` | 6 passed, 0 failed | `focused-core-unit.log` |
| `cargo test -p harnessport-core --test remote` | 10 passed, 0 failed | `focused-core-remote.log` |
| `cargo test -p harnessport-remote-connector --test connector` | 4 passed, 0 failed | `focused-connector.log` |
| `cargo test -p harnessportd --test r8b_daemon` | 3 passed, 0 failed | `focused-daemon.log` |

The workspace total includes the two `harnessport-adapter-host` unit tests and
all pre-existing Rust suites (the previous baseline was 360/0/0): 25 new R8b
tests = 6 core unit + 10 core integration + 4 connector + 2 adapter-host + 3
shipped-daemon.

Schema snapshot: generated/updated `sdk/schema/v1/remote-host-status.json`,
`remote-capabilities.json`, `remote-event.json`; additive enum/field changes
are reflected in regenerated `environment-descriptor.json`,
`jsonrpc-response.json`, `port-error.json`. The workspace suite (schema
snapshot contract) passed. `tools/scan-secrets.test.mjs`, Node tests and
catalog also passed unchanged.

## What is covered by fixtures

- **Core unit (`remote::tests`, 6):** exact pinned SSH argv and hardening
  options; active `ssh_config` rejected before spawn, comment-only config never
  passed to ssh; host key pin mismatches and unsafe paths rejected;
  `known_hosts` rejects hashed/wildcard/comma/multiple lines; strict config
  rejects unknown fields; `SshChannel` detects an already-exited ssh child
  before the next RPC.
- **Core integration (`tests/remote.rs`, 10):**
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
- **Connector (`connector.rs`, 4):** allowlist/handshake fail-closed; corrupt
  or missing expected journal fails closed; open/close refcounts share one
  adapter child; cross-process dispatch at-most-once with two connector
  processes and conflict rejection.
- **Shipped daemon (`r8b_daemon.rs`, 3):** actual `harnessportd` binary
  rejects unsafe R8b config before spawning ssh; no-config denies remote
  routes; auto-connect over fake ssh captures pinned argv and serves
  inventory over the line protocol with exactly one launch and no key canary
  in argv.
- **Observe-only/no-mutation:** all remote container tests assert only
  read-only inventory/inspect calls (and local attach/detach records); no
  remote create/start/stop/remove/exec exists in R8b.

## Issues found and corrected during this implementation

- First full workspace attempt exposed a deadlock in `CoreState::r7_binding_for`:
  it locked `r7_config` twice in one iterator expression while resolving a
  binding. Fixed to one lock; the isolated R7 headless test and then the full
  workspace suite passed. The cancelled run before the fix is not presented
  as evidence; the final clean run is `cargo-test-workspace.log`.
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
- Test fixtures set POSIX modes for fake ssh/identity files and use the
  drvfs-aware mode probe only for skipping mode assertions where the
  filesystem does not enforce POSIX modes.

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
- **R9/UI:** not started; client `/v1/events` and UI were not changed.
- **Merge:** no merge is performed; the grouped PR awaits owner review.

## Next step (proposed, not started)

After owner review/merge, await separate explicit approval for any real-host
smoke (dedicated test host/account, pinned fingerprint, read-only inventory +
observe, no user data, cleanup/rollback, logs on F:). R9/UI remains a separate
approved phase; R8a Issue #18 remains open.
