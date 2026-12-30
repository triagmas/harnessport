# R8b evidence — 2026-12-30

Status: **implementation branch for Issue #23; one grouped PR, not merged
yet**. Three narrow rework passes plus one post-acceptance fix pass were
verified **F:-only** with no fallback outside F: or on C:, and no weakened mode
checks. The second rework code commit
`e176d2fde7022d2d10893e7fcd1a67285efc293c` hardened atomic dispatch
claims/retention, reconciliation authority, connect config snapshots and
post-rename commit recovery in Core and the remote connector. The third rework
commit `0b98cdd93f83b276c8b391e96a11bcf51b3e3e7d` closes the remaining connection lifecycle race: checked
epoch+install under one `state`→`hosts`→`config` transition, exact captured
binding across post-connect helpers and monitor lifecycle, no retarget/panic on
replacement/removal, terminal dispatch updates that conflict instead of
downgrading reconciliation, and post-unlink marker cleanup classification. The
fourth, post-acceptance fix commit
`87b0b62da427e04e1fd00c218b07f566c325fcde` makes `disconnect` capture the
exact generation/sequence and offline status, verify exact authority after
channel close, and return typed `DISCONNECTED` (never a replacement/new
connection's status or a panic); it also sets fixture-only Unix modes in
`write_test_file` (0700 for shebang ssh stubs, 0600 otherwise) and hardens the
negative argv test to require the intended `INVALID_INPUT`/field cause.
Production validation was not changed.
**Independent Linux acceptance reported by the owner at prior HEAD
`b544f06d8d372d14518af746e461a0cbc078657a`** (not a local run by this
workspace): 54 suites, **428 passed / 2 failed / 0 ignored**; workspace
fmt/clippy all-targets and build bins exit 0; Node 84/84; catalog fixture 6/6
plus real skipped (7/7 checks); 284/284 blobs scanned; OCR 3/3 and generic
patterns no hits. That full gate is **428/2, NOT PASS**: one failure is the ssh
fixture mode defect fixed here in the fourth pass; the other is
`R8a certified_tests::mount_rejects_runtime_sockets_canonical_dirs_and_aliases`
(`UnixListener::bind` `EPERM` in the cloud sandbox), which is an environment
failure and was **not** fixed or worked around. The owner repeats the Linux
fixture gate separately on this new HEAD; no result for the new HEAD is
predicted here.
**RED/GREEN status:** the first, third and fourth passes have pre-fix RED runs;
the 14 second-rework tests were added together with their fixes, so **pre-fix
RED for the second rework is OUTSTANDING / NOT PERFORMED** and those tests are
GREEN-only. The third rework's 8 Core lifecycle tests have a recorded pre-fix
RED (24 passed, 14 failed) and post-fix GREEN (32 passed, 6 failed; all 6
remaining are pre-existing F: drvfs mode blocks); its one connector
post-unlink cleanup test was added after the fix and is GREEN-only. The fourth
pass adds 2 Core `disconnect` tests with recorded pre-fix RED (0 passed, 2
failed) and post-fix GREEN (2 passed, 0 failed); the fourth pass's `remote::tests`
result on F: is **33 passed / 7 failed** of 40 (the same 6 pre-existing mode
blocks plus the negative argv test, which now fails on F: for a mode reason
instead of passing accidentally). Fixture/direct gaps: in-memory/direct unit
suites pass, while mode-dependent fixtures and suites requiring 0700 state dirs
or executable bits are **BLOCKED** on F: drvfs. **Real SSH/network/remote host,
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
  ephemeral scratch outside F: for hermetic test state only and is superseded.
- Environment: Ubuntu 26.04.1 LTS on Linux
  6.18.58.1-microsoft-standard-WSL2 x86_64. `rustc 1.100.1
  (20ddd0171 2026-11-25)`, `cargo 1.100.1 (3acc79c0c 2026-11-05)`,
  Node `v22.23.5`. `docker`/`podman` were not invoked; no real runtime or SSH
  server was used.
- Rework worktree: same `impl/r8b-remote` worktree, base
  `f89234ae4f71acab9af00f1daa000ec77da833a6`, pre-rework branch tip
  `ba33671b2f4f1aba572056322e16d11900f6e5e1`. The first rework produced code
  commit `552698a6ab8b475fce7ce0a2de00600cb09398f6` and docs diagnostics commit
  `7d430f13aaaac620665da20aaf9f23d9c3666d9e`; the second rework code commit is
  `e176d2fde7022d2d10893e7fcd1a67285efc293c`, followed by docs/evidence
  updates; the third rework code commit is
  `0b98cdd93f83b276c8b391e96a11bcf51b3e3e7d` and the fourth (post-acceptance)
  code commit is `87b0b62da427e04e1fd00c218b07f566c325fcde`. Commits are
  normal; no merge/force-push/Issue/PR changes beyond updating the existing PR
  #24 and Issue #23 comment.
- Log directory for the rework runs is on the F: volume; log names in this
  document are relative to that directory. Earlier pre-rework logs are kept
  separately as historical only.
- Rework test state and `TMPDIR` are in an F:-only scratch tree. No build/test
  fallback outside F: or on C: was used. F: 9p drvfs reports `0777` for every
  file/dir after `chmod`; `fsync` on files/dirs succeeds but POSIX
  mode/executable bits are not enforced. `mount -o loop` for an ext4 scratch
  image failed with rc 32; no remote runtime/WSL/QEMU/loop workaround was
  used, so mode-dependent positive tests are honestly **BLOCKED** on F:
  rather than waived. The earlier pre-rework 385-pass run on ephemeral ext4
  scratch is superseded by the F:-only rework gates and is not reused as
  current evidence.
- Rework RED/GREEN: the first rework's 15 new Core regression tests were
  first run against the pre-rework code (`red-core-remote-tests.log`): **14
  failed, 7 passed** (6 pre-existing tests + 1 new test passed; the other 14
  new tests failed). After first implementation (`core-lib-tests-all-1.log`):
  Core `remote::tests` **15 passed, 6 failed**; all 6 remaining failures were
  F: drvfs mode blocks (5 pre-existing + 1 new mode-gated ssh argv test), and
  the Core lib total was **28 passed, 11 failed** where the other 5 failures
  were pre-existing 0700 state-dir checks. The second rework adds **9 Core
  `remote::tests` + 5 connector tests** (4 library + 1 direct dispatch) = 14
  tests, all GREEN. **Pre-fix RED for the second rework is OUTSTANDING / NOT
  PERFORMED**: the tests were written together with their fixes, so only the
  GREEN phase is evidenced and the second-pass RED/GREEN requirement is not
  complete. Second-rework focused results were Core `remote::tests` **24 passed,
  6 failed**, connector `--lib` **9 passed, 0 failed** and direct dispatch **5
  passed, 0 failed**. The third rework adds **8 Core lifecycle tests + 1
  connector marker-cleanup test** = 9 tests. The 8 Core tests have a recorded
  pre-fix RED run (`rework3-red-core-remote.log`: **24 passed, 14 failed**,
  where the 14 failures are the 8 new tests plus the 6 pre-existing F: mode
  blocks) and post-fix GREEN (`rework3-core-remote-final.log`: **32 passed, 6
  failed**, all 6 failures the same pre-existing F: drvfs mode blocks). The
  connector post-unlink dir-sync test was added after its fix and is
  GREEN-only; connector `--lib` is **10 passed, 0 failed** and direct dispatch
  remains **5 passed, 0 failed**. The fourth pass adds 2 Core `disconnect`
  lifecycle tests: pre-fix RED (`rework4-red-disconnect.log`: **0 passed, 2
  failed**; removal panicked at the post-close `status` lookup, replacement
  returned the new host's status) and post-fix GREEN
  (`rework4-green-disconnect.log`: **2 passed, 0 failed**). On F: the full
  `remote::tests` run is **33 passed, 7 failed** of 40; all 7 failures are F:
  drvfs mode checks (the same 6 as before plus the hardened negative argv
  test, which now fails on F: instead of passing accidentally because its valid
  ssh stub is non-executable). Connector suites were not changed or rerun in
  the fourth pass. The full F: workspace gate was not rerun after the third or
  fourth rework and remains **BLOCKED**; the owner's independent Linux result
  at prior HEAD `b544f06` was **428 passed / 2 failed** and is not a PASS.
- SSH transport tests use fake `ssh` scripts or an in-process fake peer; the
  connector tests use fake adapter/runtime fixtures and temporary journals.
  No real host key, credential, prompt, history or user data was read or
  stored. `dispatch`/state/event journals contain only synthetic test data.

## Executed gates (second rework final runs, F:-only)

| Command | Exit | Result | Log |
|---|---:|---|---|
| `cargo fmt --all -- --check` | 0 | clean | `rework2-fmt-check-final.log` |
| `cargo clippy --workspace --all-targets -- -D warnings` | 0 | clean | `rework2-clippy-final.log` |
| `cargo test --workspace --no-fail-fast -- --test-threads=4` | 101 | **270 passed, 151 failed, 0 ignored**, 54 suites; all 151 failures diagnostically attributed to F: drvfs environment blocks (table and per-test diagnostics below); **not a PASS gate** | `rework2-full-workspace.log` |
| `node --test adapters/*/test/*.test.mjs tools/scan-secrets.test.mjs` | 1 | **83 passed, 1 failed, 0 skipped** (stable rerun); failure `PATH resolver skips directory and non-executable entries` because F: drvfs does not enforce executable bits (input `hp-dsh-noexec-*/dsh` was treated as executable) | `rework2-node-tests-retry.log` |
| `node daemon/test/catalog.mjs` | 0 | **8/8** | `rework2-node-catalog-final.log` |
| `node tools/scan-secrets.mjs --ocr` on tracked-tree archive | 0 | **183 of 284 enumerated files scanned: 180 UTF-8 text + 3 PNG OCR; 101 skipped (100 other, including `.rs`/`.toml`, + 1 NUL-skipped `rollback.log`); no token/key-pattern matches in scanned content only** | `rework2-ocr-tracked.log` |

Node note: a first combined Node run that overlapped the full Rust workspace
compile logged 84/84 (`rework2-node-tests-final.log`), but it was not
reproducible: running the DSH test file alone and a quiet combined rerun both
fail the exec-bit test as expected on F: drvfs. The conservative,
reproducible Node result reported here is **83/84**.

### F: drvfs workspace failures (all environment-blocked)

`cargo test --workspace` was run entirely on F:. Full test names are in
`rework2-full-workspace.log`; suite breakdown:

| Package / target | Passed / failed | Cause on F: |
|---|---:|---|
| harnessport-core lib | 37 / 11 | 5 pre-existing 0700 state-dir checks; 6 `remote::tests` local file mode checks |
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
`rework2-failure-diagnostics.log` parses the 151 `test ... FAILED` lines and matches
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
resolved by direct reproduction on the exact fresh fixture artifacts from that run
(`rework2-diagnostic-repros.log`): all 4 connector configs have mode `777` and the
shipped binary exits 1 with `remote config не должен быть group/world-writable`;
all 3 watch state dirs have mode `777` and `harnessportd` exits 1 with
`небезопасные права каталога состояния: нужен доступ только владельцу (0700)`.
These attributions sum to 128 + 13 + 1 + 2 + 4 + 3 = **151**; the confirmed
gate result remains **270 passed, 151 failed, 0 ignored** (not a PASS).

### Focused rework suites

| Suite | Result | Log |
|---|---|---|
| `cargo test -p harnessport-core --lib remote::tests::` | **24 passed, 6 failed** (30 tests total; 6 are F: mode blocks: config rejection, ssh argv/profile/pin and channel-exit; all 9 second-pass tests pass as GREEN-only (pre-fix RED outstanding); `known_hosts` is one of the pre-existing passing tests on F:) | `rework2-core-remote-tests-final.log`; first-pass pre-fix RED `red-core-remote-tests.log` |
| `cargo test -p harnessport-remote-connector --lib` + `--test dispatch` | **9 passed, 0 failed** and **5 passed, 0 failed** (12 connector tests added across both reworks: journal atomic-write fault injection, 2 framing, terminal commit-marker recovery fault tests, 6 dispatch/direct tests; the 5 second-pass connector tests are GREEN-only with pre-fix RED outstanding; direct config/journal fixtures bypass the config-file mode check; production `ConnectorConfig::load` remains fail-closed) | `rework2-connector-lib-final.log`, `rework2-connector-dispatch-final.log` |

**RED outstanding:** the 14 second-rework tests above are GREEN-only; no
pre-fix RED run was performed for them, so the second-pass RED/GREEN gate is
not complete.

Third-rework focused runs (F:-only, code commit
`0b98cdd93f83b276c8b391e96a11bcf51b3e3e7d`):

| Command | Exit | Result | Log |
|---|---:|---|---|
| `cargo fmt --all -- --check` | 0 | clean | `rework3-fmt-final.log` |
| `cargo clippy -p harnessport-core -p harnessport-remote-connector --all-targets -- -D warnings` | 0 | clean | `rework3-clippy.log` |
| `cargo test -p harnessport-core --lib remote::tests --no-fail-fast` | 101 | **32 passed, 6 failed, 0 ignored** (38 tests total; all 6 failures are the same F: drvfs mode blocks; the 8 third-rework tests pass) | `rework3-core-remote-final.log`; pre-fix RED `rework3-red-core-remote.log` (24 passed, 14 failed) |
| `cargo test -p harnessport-remote-connector --lib --no-fail-fast` | 0 | **10 passed, 0 failed** (includes 1 third-rework post-unlink marker test, GREEN-only) | `rework3-connector-lib-final.log` |
| `cargo test -p harnessport-remote-connector --test dispatch --no-fail-fast` | 0 | **5 passed, 0 failed** | `rework3-connector-dispatch-final.log` |

The full F: workspace gate (last measured **270 passed, 151 failed** on the
second rework) was not rerun after this narrow rework and remains **BLOCKED**.
Node/catalog suites were not changed by this rework and were not rerun. The
tracked-tree OCR run below remains the second-rework archive result; no new
full-archive OCR claim is made for the third rework.

Fourth (post-acceptance) focused runs (F:-only, code commit
`87b0b62da427e04e1fd00c218b07f566c325fcde`, base `b544f06`):

| Command | Exit | Result | Log |
|---|---:|---|---|
| `cargo fmt --all -- --check` | 0 | clean | `rework4-fmt-check.log` |
| `cargo clippy -p harnessport-core -p harnessport-remote-connector --all-targets -- -D warnings` | 0 | clean | `rework4-clippy.log` |
| `cargo test -p harnessport-core --lib remote::tests::disconnect_ --no-fail-fast` | 0 | **2 passed, 0 failed** (post-fix GREEN) | `rework4-green-disconnect.log`; pre-fix RED `rework4-red-disconnect.log` (0 passed, 2 failed) |
| `cargo test -p harnessport-core --lib remote::tests --no-fail-fast` | 101 | **33 passed, 7 failed, 0 ignored** (40 tests total; all 7 failures are F: drvfs mode blocks: 6 pre-existing + the hardened negative argv test) | `rework4-core-remote-final.log` |

Connector tests and Node/catalog/OCR suites were not changed or rerun in the
fourth pass. The full F: workspace gate was not rerun; the owner's independent
Linux gate at prior HEAD `b544f06d8d372d14518af746e461a0cbc078657a` reported
**54 suites, 428 passed / 2 failed / 0 ignored** (fmt/clippy workspace
all-targets + build bins exit 0; Node 84/84; catalog 7/7 checks; 284/284 blobs;
OCR 3/3 with no token/key-pattern hits). That gate is **NOT PASS**: one failure
is the ssh fixture mode defect fixed in the fourth pass; the other is the R8a
`mount_rejects_runtime_sockets_canonical_dirs_and_aliases` `UnixListener::bind`
`EPERM` environment failure, left unfixed. The owner will repeat the Linux
fixture gate separately on the new HEAD; this document does not predict that
result.

Tracked-tree OCR method: `git archive HEAD` of the second-rework final tree
was exported to an F: scratch directory (same method as prior R8a evidence;
untracked nested worktrees/target are never scanned). The scanner's summary
line `файлов всего: 284; текст: 181; PNG: 3; прочее: 101` sums to 285 because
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
saved as `rework2-ocr-split.log` with inline per-file classification output)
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

Scans were run on the second-rework final tracked-tree archive; the run exited
0 with no token/key-pattern matches in the scanned content. Pre-push hooks
were not bypassed; the hook's own text/PNG scan covers only what that hook
scanned and does not establish coverage of unscanned files.

Pre-rework focused suites (all exit 0 on ephemeral ext4 scratch; superseded by
the F:-only rework table above and kept only as history) were: Core unit 6/0,
Core integration 10/0, connector binary 4/0, shipped daemon 3/0. The workspace
total then was 385 tests (25 new R8b implementation tests on the earlier
360-test baseline). The first rework added 15 Core unit tests and 7 connector
unit/direct tests (journal atomic-write, 2 framing, 4 dispatch = 22 new;
385 + 22 = 407 total enumerated by its F: run: **256 passed, 151 failed, 0
ignored**, 54 suites). The second rework adds 9 Core unit tests and 5
connector tests = 14 new, so the fresh F: run enumerates **421 tests: 270
passed, 151 failed, 0 ignored**, 54 suites. All 14 new tests pass; the 151
failures are the same F: environment-blocked tests as the first run. The third
rework adds 8 Core tests and 1 connector test = 9 new, and the fourth adds 2
Core tests (a fresh full F: run would enumerate 432 tests, but it was not
rerun; only the focused suites above were executed).

Schema snapshot: generated/updated `sdk/schema/v1/remote-host-status.json`,
`remote-capabilities.json`, `remote-event.json`; additive enum/field changes
are reflected in regenerated `environment-descriptor.json`,
`jsonrpc-response.json`, `port-error.json`. In the fresh F: run
`harnessport-protocol` `tests/schema.rs` passed (2/0). The scanner's own Node
tests pass; the stable Node suite result is 83/84 with the one exec-bit test
blocked on F: drvfs, and catalog is 8/8.

## What is covered by fixtures

- **Core unit (`remote::tests`, 40; 33 pass / 7 F:-blocked on the final F:
  run):**
  - original 6: exact pinned SSH argv and hardening options; active
    `ssh_config` rejected before spawn, comment-only config never passed to
    ssh; host key pin mismatches and unsafe paths rejected; `known_hosts`
    rejects hashed/wildcard/comma/multiple lines; strict config rejects
    unknown fields; `SshChannel` detects an already-exited ssh child before
    the next RPC.
  - first rework 15: no mode-probe canary/symlink clobber (mode checks unconditional);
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
  - second rework 9: dispatch hard-cap retains pending/unknown/terminal
    tombstones and never evicts (same-fingerprint duplicates return the
    stored record, conflicts fail, new identities fail closed at 4096);
    concurrent claims over two transports send at most one channel RPC and
    reject a changed fingerprint; reconcile commits only a matching proved
    entry identity and exact record snapshot, and rejects revoked grant,
    replaced binding, or a record changed after the await; terminal state
    save faults at pre-rename and post-rename/pre-directory-sync points never
    reopen as completed, and marker cleanup failure fails closed then recovers;
    connect rejects a config change during launch and persists no launched
    epoch.
  - fourth rework 2 (both pre-fix RED, post-fix GREEN): `disconnect` concurrent
    with config removal during channel close returns typed `DISCONNECTED`
    without panicking and closes the captured channel with zero RPCs;
    `disconnect` concurrent with replacement does not return the new host's
    status, leaves the replacement channel empty, and closes the captured
    channel with zero RPCs. The negative argv test now asserts `INVALID_INPUT`
    plus the offending field for each ambiguous path, and test fixtures set
    Unix mode 0700 for shebang ssh stubs and 0600 otherwise (test-only;
    production validation unchanged).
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
- **Connector unit/direct rework (`--lib` 9/9, `tests/dispatch.rs` 5/5):**
  token/runtime validation; dispatch result sanitization; journal atomic-write
  fault injection at write/file-sync/rename/parent-sync points propagates
  errors, cleans only its own temp and preserves previous target on pre-rename
  failure; `serve_io` processes a normal initialize frame then bounds a
  just-above-limit payload with and without newline and terminates; direct
  dispatch is sanitized/idempotent and rejects changed fingerprint without a
  second send; terminal journal-save failure returns `JOURNAL_UNAVAILABLE`,
  keeps one send, duplicate/restart fail closed on corrupt journal; corrupt or
  partial journal and missing-half journal fail closed with zero adapter calls.
  The second rework adds 4 library tests for the terminal commit marker
  (pre/post-rename and cleanup faults reopen as unproven; marker-write fault
  keeps pending; corrupt marker fails closed before duplicate lookup) and 1
  direct-dispatch integration test that leaves a commit marker on a completed
  journal, reopens the connector, and verifies initialize clears the marker
  while a duplicate returns `outcome_unknown` with send count still 1. These
  direct tests construct `ConnectorConfig` in memory; production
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
  as evidence; the final clean pre-rework run on ephemeral ext4 scratch was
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
- Second rework closed crash-consistency and authority races left after the
  first pass. Core dispatch claims serialize under `state`→`config`, verify
  config generation, live grant and captured grant scope, return same-
  fingerprint duplicates unchanged, treat different fingerprints as
  conflicts, and fail closed at the 4096 cap without evicting pending,
  unknown or terminal tombstones; the remote adapter makes at most one channel
  RPC from the atomic claim outcome. Reconciliation validates connector entry
  identity, exact record snapshot, config generation, runtime/connection
  sequence, online state, exact current channel, host/binding identity and
  stored plus live grant scope under `state`→`hosts`→`config` before
  committing a terminal result; mismatches mutate nothing, and a failed save
  leaves `unknown` with no result. Connect captures host, config generation and
  runtime sequence under one lock and revalidates before launch and after
  handshake/install, so a config change during launch cannot install a stale
  channel or persist the launched epoch. Core terminal state writes and
  connector terminal journal writes now use two-phase commit markers: the
  marker lists dispatch ids, terminal state is written and parent-synced, then
  the marker is removed with its own directory sync; on reopen, terminal
  records listed by a pending marker are downgraded to `unknown` /
  `outcome_unknown` with results/errors cleared, and corrupt markers fail
  closed.
- Second-rework clippy fixes: boxed the `DispatchClaim::Duplicate` variant,
  grouped reconcile entry fields, reduced a test helper's argument count and
  removed a needless `HostOs` clone; behavior is unchanged and workspace
  clippy is clean.
- Third rework closed the connection lifecycle race. Connect and automatic
  reconnect now commit the pinned epoch, durable state save and exact
  runtime/channel install in one checked transition under
  `state`→`hosts`→`config`; a stale authority (replace/remove/disconnect) or
  failed save changes neither live epoch nor runtime/channel. Post-connect
  resubscribe, dispatch reconciliation, inventory refresh and monitor spawn
  carry the captured `(generation, connect_seq, channel Arc)` binding across
  every await and never retarget a replacement/removed host; the connect
  result no longer panics via `expect` if the host disappears. The monitor
  starts only for the exact current generation/sequence/online-or-reconnecting
  slot, and stale monitors cannot mark a replacement reconnecting or change its
  retry flags/cursors/attachments. An authorized dispatch update that loses a
  race to a terminal reconciliation now returns `CONFLICT` without mutating or
  saving the terminal record. Commit-marker cleanup now fails closed only when
  removal fails; after a successful unlink the terminal write is already durable
  and a directory-sync failure is best effort, while a crash-resurrected marker
  still downgrades conservatively to `unknown` on reload.
- Third-rework clippy/cleanup: removed the now-unused `channel_call` helper,
  scoped test-only `persist_state`/`reconcile_dispatches` wrappers with
  `#[cfg(test)]`, allowed the single multi-argument private commit helper, and
  avoided a needless `Ok(...?)`; targeted clippy is clean with `-D warnings`.
- Fourth (post-acceptance) fix pass addressed the two defects reported by the
  owner's independent Linux acceptance at `b544f06` without widening scope.
  (1) Test fixture only: `write_test_file` now sets Unix mode 0700 when content
  starts with `#!` (executable ssh stub) and 0600 otherwise, and
  `ssh_argv_rejects_ambiguous_spaces_escapes_and_open_ssh_tokens` now asserts
  `InvalidInput` plus the offending field for each ambiguous path instead of
  accepting any error; production validation is unchanged. On F: drvfs, which
  does not enforce modes and reports `0777`, this makes the negative test fail
  honestly for a mode reason rather than passing accidentally; the Linux owner
  gate is expected to exercise the intended path-validation causes.
  (2) `disconnect` now captures `(channel, generation, connect_seq,
  offline_status)` under the hosts lock, awaits only the captured channel's
  `close()`, and then rechecks under `hosts`→`config` that the exact config
  generation and host still exist and the runtime is still at the same
  generation/sequence, not desired online, and `Offline`. Otherwise it returns
  typed `DISCONNECTED` (removal, replacement, or a new connect during close)
  instead of resolving `status(host_id)` by id or returning a replacement
  host's status; no `expect` remains on that path. The two deterministic
  `CloseGateChannel` tests reproduce removal (pre-fix panic at `status`) and
  replacement (pre-fix returned new status) and pass post-fix.
- Third/fourth pass did not change the second-rework test evidence: pre-fix RED
  for the 14 second-rework tests remains OUTSTANDING, and real power-loss
  durability remains NOT VERIFIED.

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
- **Real crash/power-loss durability:** commit-marker and atomic-write
  protocols are exercised with deterministic fault injection and reopen tests,
  not by a real power loss or filesystem reordering; real host crash/power-loss
  behavior remains **BLOCKED / NOT VERIFIED**.
- **R8a gate:** Issue #18 remains **OPEN**; R8a native runtime A/B/C and OCI
  build/run remain **BLOCKED / NOT VERIFIED** (R8b does not close them). The
  owner's independent Linux gate at prior HEAD `b544f06` also hit
  `certified_tests::mount_rejects_runtime_sockets_canonical_dirs_and_aliases`
  (`UnixListener::bind` `EPERM` in the cloud sandbox); that is an environment
  block, not a product/test defect, and it was **not fixed, waived or worked
  around**. The two-failure full gate at `b544f06` is **428 passed / 2 failed,
  NOT PASS**; the owner repeats the Linux fixture gate separately on the new
  HEAD, and its result is not predicted here.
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
  check was weakened and no build/test fallback outside F: or on C: was used.
- **R9/UI:** not started; client `/v1/events` and UI were not changed.
- **Merge:** no merge is performed; the grouped PR awaits owner review.

## Next step (proposed, not started)

After owner review/merge, await separate explicit approval for any real-host
smoke (dedicated test host/account, pinned fingerprint, read-only inventory +
observe, no user data, cleanup/rollback, logs on F:). R9/UI remains a separate
approved phase; R8a Issue #18 remains open.
