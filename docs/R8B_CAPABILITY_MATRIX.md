# R8b capability matrix — 2026-12-30

Status: **implementation branch for Issue #23; one grouped PR, not merged
yet**. Base `f89234ae4f71acab9af00f1daa000ec77da833a6`. This matrix separates
hermetic fixture evidence from native/remote claims. **Fixture PASS is not
production certification** and does not close the R8a runtime gate (Issue #18
OPEN). R9/UI was not started.

Legend:

- **Fixture PASS** — hermetic test with pinned fake peer/fake SSH/fake
  executable passed in this branch; not a real SSH/network/runtime test.
- **Source PASS** — schema/source-level contract check (for example generated
  schema snapshot) passed; not native execution.
- **BLOCKED / NOT VERIFIED** — requires separate exact owner approval and/or
  real host/network/runtime; no claim of success.
- **NOT IMPLEMENTED** — no execution path exists in R8b.
- **NOT RUN** — platform not available in this environment.

Global gate status: `cargo fmt --check` 0; `cargo clippy --workspace
--all-targets -- -D warnings` 0; `cargo test --workspace` **385 passed, 0
failed, 0 ignored** (53 suites); Node tests **84/84**; catalog **8/8**;
tracked-tree OCR scanned **183 of 283 enumerated files** (180 UTF-8 text + 3
PNG OCR) with **0 token/key-pattern matches in scanned content only**; 100
files were skipped (99 other, including `.rs`/`.toml`, + 1 NUL `rollback.log`)
and are not covered by that gate (details in evidence). Environment: Ubuntu 26.04.1
LTS on Linux 6.18.58.1-microsoft-standard-WSL2 x86_64; rustc/cargo 1.100.1;
Node v22.23.5. Real SSH/network/Docker/Podman/remote engine operations were not
performed.

## Capability status

| Capability | Fixture / source status | Evidence (branch tests) | Native / real status |
|---|---|---|---|
| Strict `--r8b-config` validation before SSH spawn | Fixture PASS | `remote::tests::*`; `tests/remote.rs::no_config_or_rejected_ssh_config_spawns_nothing`; `r8b_daemon.rs::shipped_daemon_rejects_unsafe_r8b_config_before_spawning_ssh` | Real SSH spawn with a real host **BLOCKED / NOT VERIFIED** |
| Default-deny without R8b config | Fixture PASS | `no_config_or_rejected_ssh_config_spawns_nothing`; `shipped_daemon_without_r8b_config_denies_remote_routes` | — |
| Pinned SSH argv / cleared env / no ssh_config directives | Fixture PASS (exact argv unit + fake ssh argv capture in daemon) | `remote::tests::ssh_argv_is_fully_explicit_and_ignores_arbitrary_config`; `shipped_daemon_auto_connect_uses_pinned_ssh_argv_and_serves_inventory` | Real OpenSSH handshake/auth/host-key verification **BLOCKED / NOT VERIFIED** |
| Pinned known_hosts/fingerprint validation (single non-wildcard entry) | Fixture PASS | `remote::tests::known_hosts_rejects_hashed_wildcard_and_multiple_lines`; `pin_mismatch_and_unsafe_paths_fail_closed` | Real host key mismatch against real sshd **BLOCKED / NOT VERIFIED** |
| Handshake identity fail-closed (env/connector id/host OS/protocol/epoch) | Fixture PASS | `tests/remote.rs::handshake_mismatches_fail_closed_before_inventory`; `pinned_epoch_mismatch_fails_closed_after_reconnect` | Real peer mismatch **BLOCKED / NOT VERIFIED** |
| Bearer auth + scoped grants before remote RPC; expiry/revocation recheck | Fixture PASS | `grants_and_bearer_are_enforced_before_remote_rpc`; `container_grants_and_exact_identity_fail_closed_without_mutation` | Real deployment authz **BLOCKED / NOT VERIFIED** |
| Host lifecycle (connect/disconnect/offline) | Fixture PASS | `trusted_peer_inventory_container_attach_detach_is_observe_only`; `reconnect_is_bounded_and_ends_offline` | Real SSH/network lifecycle **BLOCKED / NOT VERIFIED** |
| Bounded reconnect/backoff and non-retry identity failures | Fixture PASS (fake launcher; 2 attempts/10ms-20ms test config) | `reconnect_is_bounded_and_ends_offline`; `reconnect_stops_on_identity_mismatch` | Real network loss/reconnect **BLOCKED / NOT VERIFIED** |
| SSH child exit detected between RPCs | Fixture PASS (fake ssh exits immediately) | `remote::tests::ssh_channel_detects_exited_child_before_next_rpc` | Real process/network failure **BLOCKED / NOT VERIFIED** |
| Read-only remote runtime inventory (Docker/Podman) | Fixture PASS | `trusted_peer_inventory_container_attach_detach_is_observe_only`; fake peer returns sanitized inventory; connector unit tests `connector` (4) | Real remote Docker/Podman calls **BLOCKED / NOT VERIFIED** |
| Sanitized exact remote container detail + full identity validation | Fixture PASS | `trusted_peer_inventory_container_attach_detach_is_observe_only`; `container_grants_and_exact_identity_fail_closed_without_mutation` | Real remote inspect **BLOCKED / NOT VERIFIED** |
| Observe-only attach/detach; detach offline with zero RPCs; no lifecycle mutation | Fixture PASS (fake peer call log; no remote mutation calls) | `trusted_peer_inventory_container_attach_detach_is_observe_only` | Real remote container lifecycle untouched **BLOCKED / NOT VERIFIED** |
| Remote container create/start/stop/remove/exec | **NOT IMPLEMENTED** | Capability flags fixed `false`; no route/handler | **NOT IMPLEMENTED** |
| Remote owned sandbox / Task-in-container | **NOT IMPLEMENTED** | R8a sandbox code is local-only; R8b scope excludes it | **BLOCKED / NOT VERIFIED** (R8a Issue #18 OPEN) |
| Adapter relay (`adapter.open`/`adapter.rpc`) and remote discovery | Fixture PASS (fake peer adapter) | `remote_task_dispatch_is_at_most_once_and_survives_core_restart`; `connector.rs::*` | Real remote Engine Adapter E2E **BLOCKED / NOT VERIFIED** |
| Remote R7 Task send with durable at-most-once dispatch | Fixture PASS (fake peer counts dispatches; Core restart, duplicate POST, ambiguous outcome) | `remote_task_dispatch_is_at_most_once_and_survives_core_restart`; `connector.rs::dispatch_is_at_most_once_across_two_processes_and_conflicts_are_rejected` | Real remote Task E2E **BLOCKED / NOT VERIFIED** |
| Durable connector journal claim/cross-process lock/no blind resend | Fixture PASS (two connector processes; corrupt/missing journal fail-closed) | `connector.rs::dispatch_is_at_most_once_across_two_processes_and_conflicts_are_rejected`; `corrupt_or_missing_expected_journal_fails_closed` | Real remote host power loss/disk corruption **BLOCKED / NOT VERIFIED** |
| Scoped event replay, epoch/cursor/gap, dedupe, persisted cursor | Fixture PASS (fake peer; state copy + Core restart) | `events_are_scoped_deduped_and_epoch_checked` | Real remote event stream/network replay **BLOCKED / NOT VERIFIED** |
| Event re-subscribe on connect/reconnect | Fixture PASS (persisted-stream helper exercised by event restart test; cursor preserved) | `events_are_scoped_deduped_and_epoch_checked` (connect after Core restart with persisted stream) | Real connector restart/stream resume **BLOCKED / NOT VERIFIED** |
| Remote MCP provisioning/tools | **NOT IMPLEMENTED** (`501 REMOTE_UNSUPPORTED` for remote bindings) | R7 MCP route guard | **NOT IMPLEMENTED** |
| Remote Task cancel / native cancel | **NOT IMPLEMENTED / NOT VERIFIED** | Existing R7 cancel returns `UNSUPPORTED` | **NOT IMPLEMENTED / NOT VERIFIED** |
| Public listener/ingress/reverse tunnel | **NOT IMPLEMENTED** (out of scope; capability flag `false`) | — | **NOT IMPLEMENTED** |
| Auto discovery of hosts/SSH configs/keys/network | **NOT IMPLEMENTED** (out of scope) | — | **NOT IMPLEMENTED** |
| Multi-user/roles/tenancy | **NOT IMPLEMENTED** (out of scope; capability flag `false`) | — | **NOT IMPLEMENTED** |
| Legacy local `/v1/engines`, `/v1/environments`, `/v1/events` unchanged | Fixture PASS regression | Full workspace 385 tests; local engines filter remote bindings | — |

## Platform / OS matrix

| Area | Linux/WSL2 (this environment) | Windows native | macOS native |
|---|---|---|---|
| Rust workspace tests | PASS (385/0/0; hermetic, `/tmp` ephemeral state) | **NOT RUN / BLOCKED** | **NOT RUN / BLOCKED** |
| Node tests/catalog | PASS 84/84, catalog 8/8 | **NOT RUN / BLOCKED** | **NOT RUN / BLOCKED** |
| SSH transport + real remote host | **BLOCKED / NOT VERIFIED** | **BLOCKED / NOT VERIFIED** | **BLOCKED / NOT VERIFIED** |
| Remote Docker/Podman inventory | **BLOCKED / NOT VERIFIED** (fake peer only) | **BLOCKED / NOT VERIFIED** | **BLOCKED / NOT VERIFIED** |
| Remote Engine Adapter/Task | **BLOCKED / NOT VERIFIED** (fake peer only) | **BLOCKED / NOT VERIFIED** | **BLOCKED / NOT VERIFIED** |
| POSIX mode/ACL enforcement | Unit/integration run on ext4 `/tmp`; F: drvfs ACL enforcement **NOT VERIFIED** | **NOT VERIFIED** | **NOT VERIFIED** |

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

No real SSH daemon, remote network, remote Docker/Podman, Windows/macOS agent
or remote Engine Adapter was touched. Real-host smoke remains **BLOCKED /
NOT VERIFIED** until separate exact owner approval and a dedicated test
host/account with rollback and logs on F:.
