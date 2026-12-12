# R7 Backend API — review №4 closure evidence

## Scope

- PR #17 / Issue #16, branch `impl/r7-backend-api`; review
  `pullrequestreview-6312758947` over delta `51a6cf7..a964640`.
- Only the remaining P1-01 authorization boundary was changed: one coherent
  policy snapshot, its use in discovery/send/history/attach/provision setup,
  and an atomic discovery commit. P1-02 terminal correlation and P2 schema are
  accepted and untouched. No new architecture, no R1–R6 work, no native changes.

## P1-01 — coherent policy snapshot and atomic discovery commit

- `PolicySnapshot { generation, binding, grant }` is built once under the single
  R7 config lock: the covering binding, the covering grant for the requested
  permission with its expiry, and the policy generation come from one state, so
  binding/grant/generation can no longer be combined from different states.
- `snapshot_valid` rechecks under the same config lock at call time: expiry is
  compared to `now` (so a grant that expires without a generation change is
  rejected), generation must be unchanged, the exact binding (manifest included)
  must still be configured, and the grant must still allow the scope.
- Used for setup and post-await checks in:
  - discovery (per binding, environment-scoped `session.read`),
  - `POST /v1/tasks` (`session.send`) before spawn, after detect, after send,
  - `POST /v1/sessions/history` (`session.read`) before spawn, after detect,
    after IPC before any result is exposed,
  - `POST /v1/sessions/attach` (`session.watch`) before spawn, after detect,
    after attach,
  - `POST /v1/mcp/provisions` (`tool.provide`, task-scoped) before spawn and
    after the `initialize`/`tools/list` handshake.
  Previously accepted post-IPC poll/MCP-handle checks are unchanged.
- Discovery no longer writes while authorizing. Sessions and environments are
  staged; then a single commit takes the Registry lock, the R7 state lock and
  the config lock, revalidates every staged snapshot at that instant (generation,
  binding, grant and expiry) and only then writes environments/sessions and
  publishes `discovered`. A denied discovery therefore leaves no new sessions
  in the Registry and no published sessions, including the multi-binding case.
  Lock order registry → r7 → config matches the existing order used by
  fixture approvals.

## Regressions

- `r7_discovery_expiry_during_list_persists_nothing`: environment-scoped
  `session.read` expiring in 400 ms with a 1200 ms fixture `listSessions`
  delay → discovery fails with `PERMISSION_REQUIRED`; `Registry::list_sessions`
  is empty and `GET /v1/engines` returns no sessions.
- `r7_discovery_revoke_during_list_persists_nothing`: grants revoked 250 ms
  into a delayed discovery → failure; no Registry session and no published
  session afterwards.
- `r7_history_snapshot_blocks_delayed_result_after_revoke`: a 1200 ms delayed
  `getHistory` with grants revoked mid-flight → 403 from the post-IPC snapshot
  check, no message content leaked.
- Fixture gained `R7_FIXTURE_LIST_DELAY_MS` / `R7_FIXTURE_HISTORY_DELAY_MS`
  (fixture-only; native integration unchanged).

## Verification

Code SHA **`d999ba4`** (Windows gate `F:\_tmp\r7review4win-final3.log`).

- Linux `cargo test --workspace`: **281 passed, 0 failed**.
- Windows `cargo test --workspace`: **225 passed, 0 failed**.
- Linux clippy `-D warnings`, fmt check: 0.
- Linux Node adapters + scanner: **84/84**; catalog **8/8**; OCR clean.
- Windows Node adapters: **81 passed, 0 failed, 2 skipped**.

## Limits (unchanged)

- Native live/write/model/cancel/approval/MCP remain **NOT VERIFIED**; controller
  **UNSUPPORTED**, Bridge **NOT_INSTALLED**; fixture approvals/questions in-memory.
- Core↔echo is a bounded protocol fixture, not agent provisioning or complete MCP
  certification.
- No native install/start/config, no paid request, no cleanup/delete, no merge,
  no R8/R9.
