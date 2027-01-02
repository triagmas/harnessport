# R8b capability matrix — 2026-12-30

Status: **PR #24 merged 2026-12-31** (squash
`35a3529a647f51a14255094de6139376f9818c33`, tree
`63d38a1fdc9efd158328b67e2859511a06daf0af`; accepted head
`aeb0f7f3a88d6705b83ba7662bf98dda402342bf`). Base was
`f89234ae4f71acab9af00f1daa000ec77da833a6`. This matrix separates hermetic
fixture evidence from native/remote claims. **Fixture PASS is not production
certification** and does not close the R8a runtime gate (Issue #18 OPEN).
R9/UI was not part of R8b; it merged separately as PR #30 in limited scope
(browser/visual acceptance **NOT VERIFIED**). The current unmerged
`impl/core-hardening` branch (Issue #31) adds fixture-tested hardening only;
no new real SSH/runtime or Windows/macOS evidence.

Legend:

- **Fixture PASS** — hermetic test with pinned fake peer/fake SSH/fake
  executable passed in this branch; not a real SSH/network/runtime test.
- **Source PASS** — schema/source-level contract check (for example generated
  schema snapshot) passed; not native execution.
- **BLOCKED / NOT VERIFIED** — requires separate exact owner approval and/or
  real host/network/runtime; no claim of success.
- **NOT IMPLEMENTED** — no execution path exists in R8b.
- **NOT RUN** — platform not available in this environment.

Global gate status (second rework, **F:-only**, no C: fallback):
`cargo fmt --check` 0; `cargo clippy --workspace --all-targets -- -D warnings`
0; `cargo test --workspace --no-fail-fast` on F: **270 passed, 151 failed, 0
ignored** (54 suites). All 151 failures are environment blocks caused by F:
drvfs reporting `0777` for state dirs/files and not enforcing executable/
private bits (plus unix-socket `EOPNOTSUPP`); exact failing targets/counts are
in the evidence doc and full log. Mode-dependent positive claims remain
**BLOCKED** on F:. Focused second-rework suites that do not require
mode-enforced state/config fixtures are green: Core `remote::tests` **24
passed, 6 failed (F: mode blocks)**, connector library **9/9**, direct
connector dispatch **5/5**. Node tests **83/84** (the single failure is the
PATH resolver non-executable-bit test, blocked on F: drvfs); catalog **8/8**;
tracked-tree OCR scanned **183 of 284 enumerated files** (180 UTF-8 text + 3
PNG OCR) with **0 token/key-pattern matches in scanned content only**; 101
files were skipped (100 other, including `.rs`/`.toml`, + 1 NUL `rollback.log`)
and are not covered by that gate (details in evidence). Environment: Ubuntu 26.04.1
LTS on Linux 6.18.58.1-microsoft-standard-WSL2 x86_64; rustc/cargo 1.100.1;
Node v22.23.5. Real SSH/network/Docker/Podman/remote engine operations were not
performed. The earlier 385-pass ext4-scratch run predates the reworks and is
not reused as current gate evidence.

Post-merge note (2026-12-31): the independent Linux acceptance on exact head
`aeb0f7f` recorded **431 passed, 1 blocked by the pre-existing R8a Unix-socket
EPERM**, Node **84/84**, second rework **14 tests GREEN-only**, and
build/fmt/clippy passed. The F:-only counts below describe the historical
branch pass, not the post-merge gate. Real SSH/network/remote runtime,
Windows/macOS and actual power-loss durability remain **NOT VERIFIED/BLOCKED**;
Issue #18 remains OPEN. R9 does not change any R8b capability claim.

## Capability status

| Capability | Fixture / source status | Evidence (branch tests) | Native / real status |
|---|---|---|---|
| Strict `--r8b-config` validation before SSH spawn | **Fixture PASS with F: caveat**: fail-closed unconditional Unix mode checks; constructor/config-mode fixtures are blocked on F: drvfs | `remote::tests::*` (mode-negative tests pass); `ssh_argv_rejects_ambiguous_spaces_escapes_and_open_ssh_tokens`; `tests/remote.rs::no_config_or_rejected_ssh_config_spawns_nothing` (F: BLOCKED); `r8b_daemon.rs::shipped_daemon_rejects_unsafe_r8b_config_before_spawning_ssh` (F: BLOCKED) | Real SSH spawn with a real host **BLOCKED / NOT VERIFIED** |
| Default-deny without R8b config | Fixture PASS | `no_config_or_rejected_ssh_config_spawns_nothing`; `shipped_daemon_without_r8b_config_denies_remote_routes` (F: BLOCKED) | — |
| Pinned SSH argv / cleared env / no ssh_config directives | **Fixture PASS with F: caveat**: exact argv construction + ambiguous-token rejection unit tests pass; positive local-file mode fixtures blocked on F: | `remote::tests::ssh_argv_rejects_ambiguous_spaces_escapes_and_open_ssh_tokens`; `ssh_argv_has_exactly_one_effective_identity_and_known_hosts_path` (F: BLOCKED); `ssh_argv_is_fully_explicit_and_ignores_arbitrary_config` (F: BLOCKED); daemon argv capture (F: BLOCKED) | Real OpenSSH handshake/auth/host-key verification **BLOCKED / NOT VERIFIED** |
| Pinned known_hosts/fingerprint validation (single non-wildcard entry) | **Fixture PASS with F: caveat**: parsing/pin-negative tests pass; mode-gated positive fixtures blocked on F: | `remote::tests::known_hosts_rejects_hashed_wildcard_and_multiple_lines`; `pin_mismatch_and_unsafe_paths_fail_closed` (F: BLOCKED at mode check) | Real host key mismatch against real sshd **BLOCKED / NOT VERIFIED** |
| Handshake identity fail-closed (env/connector id/host OS/protocol/epoch) | Fixture PASS with F: caveat (state-dir/0700 fixtures blocked on drvfs) | `tests/remote.rs::handshake_mismatches_fail_closed_before_inventory` (F: BLOCKED); `pinned_epoch_mismatch_fails_closed_after_reconnect` (F: BLOCKED) | Real peer mismatch **BLOCKED / NOT VERIFIED** |
| Bearer auth + scoped grants before remote RPC; post-await expiry/revocation/generation/channel-binding recheck | Fixture PASS (in-memory manager tests); integration grants blocked on F: | `remote::tests::poll_events_expiry_during_await_returns_no_events_and_does_not_advance`; `poll_events_revocation_during_await_...`; `poll_events_reconnect_...`; `refresh_inventory_fails_closed_on_config_change_...`; `stale_adapter_transport_fails_closed_after_config_change_before_send`; `dispatch_config_change_during_await_is_unknown_returns_no_result`; integration `grants_and_bearer_are_enforced_before_remote_rpc` (F: BLOCKED) | Real deployment authz **BLOCKED / NOT VERIFIED** |
| Host lifecycle (connect/disconnect/offline) | **Fixture PASS on mode-enforcing FS; F: BLOCKED** | `tests/remote.rs::trusted_peer_inventory_container_attach_detach_is_observe_only`; `reconnect_is_bounded_and_ends_offline` | Real SSH/network lifecycle **BLOCKED / NOT VERIFIED** |
| Bounded reconnect/backoff and non-retry identity failures | Fixture PASS (in-memory/unit) with integration blocked on F: | `tests/remote.rs::reconnect_is_bounded_and_ends_offline` (F: BLOCKED); `reconnect_stops_on_identity_mismatch` (F: BLOCKED); `remote::tests::ssh_channel_detects_exited_child_before_next_rpc` (F: BLOCKED by mode) | Real network loss/reconnect **BLOCKED / NOT VERIFIED** |
| SSH child exit detected between RPCs | Fixture PASS unit logic; positive fixture blocked on F: | `remote::tests::ssh_channel_detects_exited_child_before_next_rpc` (F: BLOCKED at ssh_program mode) | Real process/network failure **BLOCKED / NOT VERIFIED** |
| Read-only remote runtime inventory (Docker/Podman) | **Fixture PASS unit/in-memory; F: BLOCKED for binary/state-dir integration** | `remote::tests::refresh_inventory_invalidates_observe_attachments_on_daemon_change`; `attach_rejects_candidate_absent_from_latest_inventory`; connector lib 9/9; direct dispatch 5/5; binary `connector.rs` 0/4 on F: mode | Real remote Docker/Podman calls **BLOCKED / NOT VERIFIED** |
| Sanitized exact remote container detail + full identity validation | Fixture PASS (in-memory unit + F:-blocked integration) | `remote::tests::attach_rejects_candidate_absent_from_latest_inventory`; `container_grants_and_exact_identity_fail_closed_without_mutation` (F: BLOCKED); `trusted_peer_inventory_container_attach_detach_is_observe_only` (F: BLOCKED) | Real remote inspect **BLOCKED / NOT VERIFIED** |
| Observe-only attach/detach; detach offline with zero RPCs; no lifecycle mutation; daemon_id ambiguity fail-closed | Fixture PASS (in-memory detach ambiguity; integration F: BLOCKED) | `remote::tests::detach_without_daemon_id_fails_closed_when_multiple_daemons_match`; `attach_rejects_candidate_absent_from_latest_inventory`; `trusted_peer_inventory_container_attach_detach_is_observe_only` (F: BLOCKED) | Real remote container lifecycle untouched **BLOCKED / NOT VERIFIED** |
| Remote container create/start/stop/remove/exec | **NOT IMPLEMENTED** | Capability flags fixed `false`; no route/handler | **NOT IMPLEMENTED** |
| Remote owned sandbox / Task-in-container | **NOT IMPLEMENTED** | R8a sandbox code is local-only; R8b scope excludes it | **BLOCKED / NOT VERIFIED** (R8a Issue #18 OPEN) |
| Adapter relay (`adapter.open`/`adapter.rpc`) and remote discovery | **Fixture PASS unit/direct; binary E2E blocked on F:** | `remote::tests::stale_adapter_transport_fails_closed_after_config_change_before_send`; direct `tests/dispatch.rs` 5/5; `remote_task_dispatch_is_at_most_once_and_survives_core_restart` (F: BLOCKED); `connector.rs::*` (F: BLOCKED) | Real remote Engine Adapter E2E **BLOCKED / NOT VERIFIED** |
| Remote R7 Task send with durable at-most-once dispatch | **Fixture PASS unit/direct; integration/binary blocked on F:** | `dispatch_config_change_during_await_is_unknown_and_returns_no_result`; `dispatch.rs::dispatch_is_sanitized_idempotent_and_rejects_changed_fingerprint`; `dispatch.rs::terminal_save_failure_returns_error_keeps_unknown_and_never_redispatches`; `remote_task_dispatch_...` (F: BLOCKED); `connector.rs::dispatch_is_at_most_once...` (F: BLOCKED) | Real remote Task E2E **BLOCKED / NOT VERIFIED** |
| Atomic dispatch claim cap, reconciliation authority and connect snapshot | **Fixture PASS unit/in-memory** | `remote::tests::dispatch_claim_cap_preserves_pending_unknown_and_terminal_tombstones`; `concurrent_dispatch_claims_send_at_most_one_channel_rpc`; `reconcile_commits_only_matching_proved_result_and_rejects_bad_entry_identity`; `reconcile_revoked_grant_does_not_commit_terminal_result`; `reconcile_replaced_binding_does_not_commit_terminal_result`; `reconcile_does_not_overwrite_record_changed_after_await`; `connect_snapshot_rejects_config_change_during_launch` | Real host race/power loss **BLOCKED / NOT VERIFIED** |
| Durable connector journal claim/cross-process lock/no blind resend; terminal save failure and commit-marker recovery | **Fixture PASS unit/direct; cross-process binary blocked on F:** | `journal::tests::atomic_write_propagates_faults_cleans_own_temp_and_keeps_previous_on_pre_rename_failure`; `terminal_commit_pre_and_post_rename_faults_reopen_as_unproven`; `terminal_commit_cleanup_fault_fails_closed_and_reopen_downgrades`; `terminal_commit_marker_write_fault_keeps_pending_without_false_completed`; `corrupt_commit_marker_fails_closed_before_duplicate_lookup`; `dispatch.rs::corrupt_or_partial_journal_fails_closed_before_any_adapter_call`; `dispatch.rs::initialize_fails_closed_when_journal_is_missing_one_half`; `dispatch.rs::terminal_save_failure_...`; `dispatch.rs::pending_terminal_commit_marker_on_reopen_downgrades_without_resend`; `connector.rs` (F: BLOCKED) | Real remote host power loss/disk corruption **BLOCKED / NOT VERIFIED** |
| Bounded wire framing (`MAX_FRAME_BYTES` = 1 MiB) on Core and connector | Fixture PASS (normal frame + just-above-limit with/without newline) | `remote::tests::ssh_inner_read_line_bounds_oversized_frame_without_newline_and_keeps_normal_frame`; `lib.rs::tests::serve_io_processes_normal_frame_then_bounds_just_above_limit_frame`; `serve_io_bounds_oversized_payload_without_newline_and_terminates` | Real SSH/stdio transport **BLOCKED / NOT VERIFIED** |
| Durable Core state atomic save (unique temp, fsync file+dir, permission errors) and commit-marker recovery | Fixture PASS unit | `remote::tests::state_save_failure_cleans_only_its_own_temp_file`; `state_save_ignores_fixed_tmp_symlink_and_never_clobbers_canary`; `unix_mode_probe_never_clobbers_preexisting_canary_or_symlink`; `terminal_state_save_faults_never_survive_reload_as_completed`; `state_load_marker_cleanup_failure_fails_closed_then_recovers` | Real host crash/power loss **BLOCKED / NOT VERIFIED** |
| Scoped event replay, epoch/cursor/gap, dedupe, persisted cursor | **Fixture PASS unit; integration blocked on F:** | `remote::tests::poll_events_revocation_during_await_...`; `poll_events_reconnect_...`; `events_are_scoped_deduped_and_epoch_checked` (F: BLOCKED) | Real remote event stream/network replay **BLOCKED / NOT VERIFIED** |
| Event re-subscribe on connect/reconnect | **Fixture PASS in-memory/unit; integration blocked on F:** | `poll_events_reconnect_during_await_does_not_advance_cursor`; `events_are_scoped_deduped_and_epoch_checked` (F: BLOCKED) | Real connector restart/stream resume **BLOCKED / NOT VERIFIED** |
| Remote MCP provisioning/tools | **NOT IMPLEMENTED** (`501 REMOTE_UNSUPPORTED` for remote bindings) | R7 MCP route guard | **NOT IMPLEMENTED** |
| Remote Task cancel / native cancel | **NOT IMPLEMENTED / NOT VERIFIED** | Existing R7 cancel returns `UNSUPPORTED` | **NOT IMPLEMENTED / NOT VERIFIED** |
| Public listener/ingress/reverse tunnel | **NOT IMPLEMENTED** (out of scope; capability flag `false`) | — | **NOT IMPLEMENTED** |
| Auto discovery of hosts/SSH configs/keys/network | **NOT IMPLEMENTED** (out of scope) | — | **NOT IMPLEMENTED** |
| Multi-user/roles/tenancy | **NOT IMPLEMENTED** (out of scope; capability flag `false`) | — | **NOT IMPLEMENTED** |
| Legacy local `/v1/engines`, `/v1/environments`, `/v1/events` unchanged | Fixture PASS regression **on ext4; F:-only suite blocked on mode-checked state dirs** | Existing non-R8b unit suites mostly pass; suite totals in evidence | — |

## Platform / OS matrix

| Area | Linux/WSL2 F: drvfs (rework verification) | Windows native | macOS native |
|---|---|---|---|
| Rust workspace tests | **270 passed, 151 failed, 0 ignored (54 suites)**; all failures environment-blocked by F: drvfs mode/socket limits; mode-dependent positive gates BLOCKED | **NOT RUN / BLOCKED** | **NOT RUN / BLOCKED** |
| Focused rework unit/direct suites | Core `remote::tests` 24 passed / 6 F:-blocked; connector lib 9/9; direct dispatch 5/5 | **NOT RUN / BLOCKED** | **NOT RUN / BLOCKED** |
| Node tests/catalog | **83/84** (1 exec-bit test BLOCKED on F:); catalog **8/8** | **NOT RUN / BLOCKED** | **NOT RUN / BLOCKED** |
| SSH transport + real remote host | **BLOCKED / NOT VERIFIED** | **BLOCKED / NOT VERIFIED** | **BLOCKED / NOT VERIFIED** |
| Remote Docker/Podman inventory | **BLOCKED / NOT VERIFIED** (fake peer only) | **BLOCKED / NOT VERIFIED** | **BLOCKED / NOT VERIFIED** |
| Remote Engine Adapter/Task | **BLOCKED / NOT VERIFIED** (fake peer only) | **BLOCKED / NOT VERIFIED** | **BLOCKED / NOT VERIFIED** |
| POSIX mode/ACL enforcement | Fail-closed checks implemented; F: drvfs not enforcing modes, so mode-dependent positive tests **BLOCKED**; mode-enforcing FS run **NOT VERIFIED** | **NOT VERIFIED** | **NOT VERIFIED** |

## Shipped-daemon fixture mapping

`crates/harnessportd/tests/r8b_daemon.rs` runs the actual `harnessportd`
binary (3 tests):

1. `shipped_daemon_rejects_unsafe_r8b_config_before_spawning_ssh` — active
   `ssh_config` → `PERMISSION_REQUIRED`; wrong pinned fingerprint →
   `IDENTITY_MISMATCH`; marker script never executed.
2. `shipped_daemon_without_r8b_config_denies_remote_routes` — no config:
   `hosts: []`, connect `404`/meta `403`, no SSH.
3. `shipped_daemon_auto_connect_uses_pinned_ssh_argv_and_serves_inventory` —
   fake `ssh` executable captures argv and speaks connector line protocol over
   stdio; daemon auto-connects, host becomes online, inventory served; exactly
   one launch; argv contains all hardening flags, target/connector/config, and
   no key canary.

On F: drvfs the rework workspace run records `r8b_daemon` as **0 passed, 3
failed** because the shipped daemon rejects 0777 config/state directories (the
same fail-closed mode checks); these three positive fixtures remain **BLOCKED**
until run on a mode-enforcing filesystem. No real SSH daemon, remote network,
remote Docker/Podman, Windows/macOS agent or remote Engine Adapter was touched.
Real-host smoke remains **BLOCKED / NOT VERIFIED** until separate exact owner
approval and a dedicated test host/account with rollback and logs on F:.
