# R7 Backend API — review №3 closure evidence

## Scope

- PR #17 / Issue #16, branch `impl/r7-backend-api`; review `pullrequestreview-6259661668`
  over delta `1252495..51a6cf7`.
- Closed only P1-01 authorization windows, P1-02 full terminal correlation and
  the P2 schema verification gap. Accepted HTTP/MCP foundations, durable Task
  transitions, scanner and restart test were not redesigned.
- No native install/start/config/profile/secret change; no paid request; no merge;
  R8/R9 not started.

## P1-01 — authorization at delivery / policy snapshots

- SSE replay is no longer a prebuilt, singly-authorized frame list. The stream is
  an unfold over the queued events; every protected Approval/Question/Task frame
  rechecks the current grant and the captured policy generation at emission.
  If authorization/policy changes during slow consumption, the stream emits a
  terminal `gap` frame with `denied:true` and `cursor` equal to the last actually
  delivered event; it does not send the normal cursor frame and does not advance
  the cursor past undelivered protected data. Legacy non-R7 events retain the
  owner-level compatibility path.
- Approval/question records now carry their exact `task_id` into the resolved
  event, and seed/list/resolve use the task-scoped `tool.observe`/`tool.approve`
  scope when a task is present. A regression creates a Task, seeds a task-scoped
  approval, resolves it, verifies the event carries the task id and passes with
  task-scoped observe, then verifies replay/list are denied after observe is
  removed.
- HTTP poll rechecks current grant, exact binding and policy generation after
  awaiting the adapter lock and before IPC; after terminal shutdown it rechecks
  again and withholds the buffered events if authorization expired during
  cleanup. The existing 250 ms reaper remains best-effort, not synchronous
  teardown.
- MCP GET/list use the same validity predicate as call: monotonic deadline,
  current policy generation, grant `tool.provide`, and current binding. A stale
  handle after revoke→restore is no longer reported active in metadata before
  the reaper runs.
- Discovery captures one policy generation; checks it before/after detect,
  before/after listSessions, after adapter shutdown and before publishing
  `discovered`. Send and history capture the exact `WatchBinding` (including
  manifest) plus grant and generation; exact binding/generation/grant are
  rechecked after IPC before any result is exposed. Stale discovery/send/history
  results fail closed.

## P1-02 — full terminal correlation

- A typed fixture terminal response must contain matching `requestId`, explicit
  `accepted:true` and the complete matching `SessionRef` (environment,
  installation, engine, native session, project). Missing `session_ref`,
  foreign session, missing/non-boolean accepted or mismatch all produce `UNKNOWN`
  with no result; no Task is marked completed.
- The fixture now returns a full session identity. Negative fixture modes
  `foreign` and `missing` are covered by a loopback integration test asserting
  502 + `unknown` + null result. A unit regression covers requestId mismatch,
  missing/foreign session, accepted false/missing.
- Accepted-only remains `UNKNOWN`; durable claim/fingerprint semantics unchanged.

## P2 — schema verification

- `verify_schema` now checks the actual SQLite unique index: `PRAGMA index_list`
  must contain a nonpartial unique index whose `PRAGMA index_info` columns are
  exactly `["request_key"]`. A UNIQUE on another column no longer passes.
- Required shape for `r7_tasks` and `r7_task_meta` includes
  `created_at`/`updated_at` (and the existing R7 fields). Negative tests build a
  malformed v8 DB with UNIQUE(fingerprint) and with missing timestamp fields and
  assert rejection; verification remains before version stamping.

## Verification

Code SHA **`PENDING`** (Windows gate `F:\_tmp\r7review3win-final.log`).

- Linux `cargo test --workspace`: **278 passed, 0 failed**.
- Windows `cargo test --workspace`: **PENDING**.
- Linux clippy `-D warnings`, fmt check: 0.
- Linux Node adapters + scanner: **84/84**; catalog **8/8**; OCR clean.
- Windows Node: expected 81/0 + 2 skip (recorded after final gate).
- Shipped daemon E2E now asserts the attach poll contains actual `events` and
  `session_ref`, not only HTTP 200. The kill→restart interruption still uses a
  timed 3 s fixture delay rather than an explicit after-dispatch handshake; this
  is a test-timing limitation, not a product claim.
- Core↔echo remains a protocol-shaped fixture (initialize/list/call, no
  `initialized` notification); it is not full MCP lifecycle certification and
  not agent-mediated provisioning.

## Limits

- Native live/write/model/cancel/approval/MCP remain **NOT VERIFIED**;
  controller **UNSUPPORTED**, Bridge **NOT_INSTALLED**.
- Fixture approvals/questions remain in-memory fixture-only; native approval
  replies are not written.
- No new R1–R6 work, no native agent/profile changes, no merge, no R8/R9.
