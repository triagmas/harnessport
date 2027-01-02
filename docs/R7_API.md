# HarnessPort R7 Backend API (v1, R7/1)

Loopback-only, bearer-authenticated API for an independent frontend. It serves no
UI and forwards no native credentials or private history by default. Base URL
`http://127.0.0.1:<port>`; `/v1/health` is public, every other route requires
`Authorization: Bearer <api-token>`.

## Operator configuration (default deny)

The shipped `harnessportd` accepts `--r7-config <operator.json>`. The file is
read only at startup, must be a real file, and is never client-writable:

```json
{
  "bindings": [{
    "manifest": "/opt/harnessport/r7-adapter.json",
    "environment_id": "env-local",
    "installation_id": "opencode-1",
    "engine_id": "opencode"
  }],
  "environments": [{
    "id": "env-local", "host_os": "linux", "kind": "host",
    "locator": "/", "state": "online"
  }],
  "grants": [{
    "id": "g-read", "permission": "session.read",
    "expires_at_unix_ms": 1760000000000,
    "scope": {"environment_id": "env-local"}
  }],
  "mcp_server": "/opt/harnessport/harnessport-mcp-echo",
  "fixture_approvals": false
}
```

- Empty/missing config means deny all R7 operations; no implicit grant and no
  client-supplied grant, manifest or executable.
- Deserialization is strict (`deny_unknown_fields` at every level; wrong types
  are rejected): unknown keys, scope typos, foreign environment/installation
  bindings and non-allowlisted permissions fail closed before any adapter
  spawn. Validation happens before `CoreState::new` creates the state directory,
  token, registry or child processes; the daemon also binds its loopback
  listener first, so an invalid config or busy port exits without side effects.
  Grants must use a permission from the operator allowlist
  (`session.read`, `history.read`, `session.send`, `session.watch`,
  `session.attach`, `task.read`, `task.cancel`, `tool.observe`,
  `tool.provide`, `tool.approve`) and an exact scope covering a configured
  binding; expired grants are rejected at load.
- Optional per-engine binding environment is restricted to a documented
  allowlist (`dsh`, `pi`, `opencode`, `codex` keys only); arbitrary process
  environment and fixture/test values are never inherited or passed. All
  DSH/R7 fixture hooks (`HARNESSPORT_DSH_FIXTURE_*`, `HARNESSPORT_DSH_FOLLOW_FIXTURE`)
  are test-only, absent from the production allowlist, and rejected by a
  dedicated config test when supplied to production.
- An existing `binding.manifest` is parsed strictly at load: unknown fields,
  wrong JSON, non-`engine-adapter` kind, unknown permissions/`sdkApi`, or an
  `engine` that does not exactly match `binding.engine_id` fail closed before
  `CoreState` creation or spawn. The same strict manifest is re-read and
  validated again immediately before the adapter process is spawned. A missing
  `binding.manifest` (`NotFound`) remains deferred: the binding is kept and
  discovery reports the installation `unavailable` without launching a process.
  A directory, symlink, unreadable path or malformed manifest still fails
  closed at load.
- Every grant is validated against an operator binding and must not be expired.
- Discovery is per binding (`detect` + `listSessions`); capabilities and sessions
  are not copied across engines or environments. Task/history/attach require the
  exact discovered `SessionRef`; no Online host/session is fabricated from a
  caller ref. Local engine candidate discovery accepts a leaf symlink only when
  its target is a regular executable file; broken/non-executable/target-dir
  links are rejected and symlinked permitted roots or ancestor components are
  never scanned. This is fixture discovery only, not engine installation.
- `mcp_server` is trusted local configuration for the isolated fixture; clients
  cannot choose a path. `fixture_approvals` enables fixture-only seed records.
- `POST /v1/engines/refresh` is an explicit bounded (120 s timeout, single-flight
  with startup discovery) re-run of per-binding discovery. It never connects an
  offline remote host and never starts an adapter for an offline host: only
  already-online configured bindings are re-discovered, with the same grant,
  generation and expiry rechecks as startup. Discovery of a late online host
  therefore requires an explicit `POST /v1/remote-hosts/{host_id}/connect`
  first. `GET /v1/engines` stays read-only and keeps filtering remote engines
  out of the local list; refreshed remote engines are returned in the response
  as `remote_engines` and per host via `/v1/remote-hosts/{host_id}/engines`.
  Structure: `{refreshed:true, items:[local], remote_engines:[…],
  auto_connect:false, source:"adapter-detect-listSessions"}`. A missing/expired
  `session.read` (or changed binding/generation) fails before adapter spawn or
  MCP side effects with typed `PERMISSION_REQUIRED` (403).

## Routes

| Route | Behaviour |
|---|---|
| `GET /v1/r7` | version/capability matrix |
| `GET /v1/environments`, `/v1/runtimes` | accepted R2 inventory |
| `GET /v1/engines` | per-binding adapter capabilities + discovered sessions; remote engines filtered out |
| `POST /v1/engines/refresh` | explicit bounded single-flight discovery; no auto-connect, rechecks grant/generation/expiry |
| `GET /v1/projects` | project ids grouped by environment/installation |
| `GET /v1/sessions` | registry session metadata (accepted R1/R5) |
| `GET /v1/models` | explicit `UNSUPPORTED`; no fabricated list |
| `GET /v1/events` | legacy owner-level replay + R7 task events gated by `task.read` |
| `POST /v1/sessions/history` | bounded normalized history (explicit `history.read` grant; separate adapter capability `history.read`; broad `session.read` does not imply history) |
| `POST /v1/sessions/attach` | R6 observer attach; returns `attachment_id` |
| `POST /v1/sessions/{id}/poll` | bounded attach events by HTTP handle (`session.watch`) |
| `POST /v1/sessions/{id}/detach` | releases only that HTTP handle and its process |
| `GET/POST /v1/tasks` | durable Task create/list (`task.read` on reads) |
| `GET /v1/tasks/{id}` | durable task (`task.read` scoped to its session) |
| `POST /v1/tasks/{id}/cancel` | typed `UNSUPPORTED`; requires `task.cancel` |
| `GET /v1/tools` | ToolCatalog (`echo` only) |
| `GET/POST /v1/approvals`, `/v1/questions` | fixture-only records; list requires `tool.observe` |
| `POST .../resolve` | approval allow/deny or question answer; requires `tool.approve` |
| `GET/POST /v1/mcp/provisions` | opt-in isolated MCP process; requires `tool.provide` |
| `GET /v1/mcp/provisions/{id}` | active provision snapshot, scoped |
| `POST /v1/mcp/provisions/{id}/call` | real stdio JSON-RPC `tools/call` |
| `POST /v1/mcp/provisions/{id}/unprovide` | serialized cleanup/revocation |

## Task lifecycle

One Task is one user's request/run in one native Session. Internal assistant
steps are not Tasks. `POST /v1/tasks`:

```json
{
  "session_ref": {
    "installation": {"environment_id":"env-local","engine_id":"opencode","installation_id":"opencode-1"},
    "native_session_id":"ses_1",
    "project_id":"proj_1"
  },
  "request_id": "req-1",
  "text": "one user request"
}
```

- Durable request key is `environment|installation|engine|request_id`, matching
  the R1 send ledger; the stored full `SessionRef` and SHA-256 payload fingerprint
  disambiguate sessions. Same identity+fingerprint returns the existing Task only
  with `task.read`; changed payload/session returns typed `CONFLICT` without a
  foreign result or a second send.
- Creation is an atomic Registry transaction; no dispatch occurs before the
  durable claim. State/result transitions are atomic and propagate DB failures.
- `accepted` is not `completed` and is not proof of delivery. An accepted-only
  adapter ack leaves the Task `unknown` (HTTP 202): the daemon/connector does not
  claim a terminal outcome and does not redispatch. `accepted:false`, a missing
  or non-matching returned `session_ref`, or a corrupt correlation also leaves
  the Task `unknown` (HTTP 502). Only an explicit terminal fixture status becomes
  `completed`/`failed`/`canceled`; timeouts/disconnects become `unknown`/
  `disconnected`. Adapters/transports reject explicit contradictory upstream
  `sessionId`/`requestId` fields (including the documented DSH web/SDK prompt
  response shapes); an omitted identity is only an RPC-envelope-correlated ack,
  not explicit session proof, and never becomes a completion claim.
- Task IDs are SHA-256-based (32 hex chars); authorization uses exact task-scoped
  grants and the DB-unique request key, not the display ID.
- On daemon startup, incomplete Tasks owned by a dead/reused PID are recovered to
  `disconnected`; a PID equal to the starting daemon is treated as reused. Live
  other Core owners are left untouched. The shipped daemon restart test verifies
  this end-to-end.
- Native cancel is not fabricated: the route returns typed `UNSUPPORTED` and
  changes nothing.
- Task dispatch is owned by a bounded worker independent of the HTTP client:
  10 s for `initialize`/start, 10 s for `detect`, 15 s for send and 2 s for
  shutdown. A client disconnect cancels only the caller and never leaves the
  Task `accepted`/`working`: the worker finishes it. Proven pre-dispatch
  failures (initialize/detect/policy/transport/capability refusal) finish as
  `failed` with zero sends; anything after dispatch may have started is
  `unknown`/`disconnected`. A repeated `requestId` reuses the durable record and
  never resends. Policy/grant/binding is rechecked after `detect` and before
  dispatch. A final dispatch fence runs inside the owned send task after the
  durable `dispatched` mark, RAM ledger claim and process lock, immediately
  before IPC: a revoked/expired grant or changed binding/generation releases
  the RAM key, persists zero IPC, and finishes the Task `failed` (`403`).
  Anything already marked dispatched stays at-most-once: a duplicate returns
  the same failed/unknown Task and never resends.
- Discovery transport metadata is untrusted adapter input: only a single
  non-empty explicit `web` transport is accepted for R7 send. Unknown names
  (including `sdk`), empty/non-array values, duplicates and contradictory
  session metadata fail closed before dispatch. Transport metadata is never
  exposed in `/v1/engines`; adapters that publish none keep the documented
  standard contract. DSH Core E2E fixtures cover one dispatch, denied/revoked
  send grant = zero sends, accepted-only = `unknown`, lost reply = `unknown`,
  and duplicate = no resend after restart.
- Discovery is scoped to each exact binding/grant: a denied binding does not
  spawn and becomes `unavailable`, while other installations continue; if all
  bindings are denied, discovery fails closed. The discovery snapshot
  (generation + captured inventory) is checked before commit/publish.

## History contract

`POST /v1/sessions/history` requires a covering operator grant `history.read` and
a separately discovered adapter capability `history.read`; listing sessions
with `session.read` does not imply history, and the typed denial names the
missing `history.read` permission. Unsupported or unconfirmed
`history.read` returns typed `UNSUPPORTED` (HTTP 501), and a history result that
fails validation maps to `NOT_VERIFIED` (HTTP 501) without returning any
messages.

- Version: canonical `harnessport.history.v1` (schema
  `sdk/schema/v1/history.json`). The response must contain the exact schema,
  a non-empty `source`, a valid `session_ref` equal to the requested full
  reference, and a `messages` array. Unknown/legacy top-level transcript fields
  are not accepted as the canonical contract.
- Every message, including messages beyond the projection cap, is validated
  before any output: unique non-empty `id`, `role` in `user|assistant`,
  non-empty `blocks`, and for text blocks a non-empty string `text`; optional
  `parent_id` (`string|null`) and `ordinal` (non-negative integer or `null`)
  are validated when present. `timestamp` is not validated by Core and is not
  part of the canonical schema/projection. Malformed, duplicate, foreign, or
  over-limit documents fail closed.
- Projection is text-only and bounded: at most 64 messages, 4096 bytes per
  message and 64 KiB total. Tool-only messages and oversized messages are
  skipped; the result reports `message_count` and `truncated` instead of
  silently exceeding the cap.
- The public result contains `{schema, session_ref, source, messages:
  [{message_id, role, text}], message_count, truncated, persisted:false,
  native:"NOT_VERIFIED"}`. History is neither persisted nor logged by Core.
- Adapter fixtures cover canonical, legacy, foreign/malformed, unsupported and
  size/count boundary cases. DSH `history.read` is truthful for discovery:
  standalone SDK-only adapters may report `own_process_memory_only`, but with a
  web transport configured the discovered sessions are web sessions and DSH
  reports engine `history.read` unsupported (no `history.read` limits) rather
  than claiming SDK memory covers them; default history for such a session is
  typed `UNSUPPORTED`, never an empty success or a complete native transcript.
  Explicit standalone SDK history remains; Core does not retain adapter
  processes across R7 requests and never stores history, and tool/status
  metadata is never substituted for transcript messages.

## Attachments

Each attach spawns its own retained R6 observer process. Core owns a unique
`http-att-*` HTTP handle and stores the native adapter ID separately; native
`att-1` from two processes cannot collide or replace another entry. A slot is
reserved before spawn (max 8), and is released on attach failure, detach, terminal
`closed:true`, idle expiry or policy-generation change. Poll validates map
identity before/after IPC; detach removes then waits for an in-flight poll; no queued
poll can write after detach. Expiry/policy cleanup runs without polling.

## MCP lifecycle

Lease is `min(ttl_ms, grant expiry)` with a monotonic deadline. Provisioning
reserves one of 16 slots before spawn and validates grant/binding/policy after
the `initialize`/`tools/list` handshake. GET/list use the same validity predicate
as call (deadline, generation, grant, binding), so a revoked/restored old handle
is not reported as active while the reaper is pending. Revoke/restore does not revive an old
handle; `unprovide` removes the entry first, then serializes cleanup and kills the
child. Calls are single-flight per provision, the whole IPC operation has one 5 s
timeout, frames are capped at 64 KiB, JSON-RPC envelope/correlation and the
bounded echo schema/result are validated, and broken sessions are removed. The
public mutable config handle is gone; only controlled policy replacement changes
grants, bumping a generation checked by in-flight admission/poll/call.

## Policy snapshot

One `PolicySnapshot` reads the covering binding, the covering grant with its
expiry and the policy generation under a single config lock; it is the only
authorization input for discovery, task send, session history, attachment setup
and MCP provision setup. It is rechecked after every await/IPC (expiry compared
at check time, exact binding, generation). For discovery the snapshot is taken
per configured binding and identifies it by environment + installation + engine
+ manifest under the same lock; the environment-wide `session.read` grant is an
authorization scope, never an installation identity. Discovery rejects a
replaced binding before it launches the adapter, revalidates the snapshot after
adapter start and before `detect`, and compares the captured inventory
generation under the commit's config lock (including an empty inventory) before
any write or publication. Discovery stages sessions and
commits them under the same config lock together with `discovered`, so a
revoked or expired discovery leaves no new Registry sessions and publishes
nothing.

## Permissions and identity

- Operator grant is narrowed to its actual expiry; no fresh/longer grant is
  manufactured. It is checked before spawn/detect, again before dispatch, once
  more inside the owned send task immediately before IPC, and after IPC; an
  in-flight outcome is not reported as success if authorization expired.
- Reads (`task.read`, `task.cancel`, `tool.observe`, `session.read`,
  `session.watch`, `tool.provide`) are scope-checked and expiry-checked, including
  list/get/resolve/provision/unprovide and replay.
- Unfiltered legacy metadata keeps explicit owner-level compatibility. R7 Task
  events are hidden unless `task.read` covers their SessionRef; filtering by
  `task_id` is not authorization.
- History requires adapter-returned full `SessionRef` identity matching the
  request; no identity or a foreign/malformed canonical document means
  `NOT_VERIFIED` and no data is returned. All messages are validated before the
  bounded 64-message/64-KiB projection; see History contract.
- Adapter/MCP errors are sanitized by code; arbitrary adapter messages and
  sensitive payloads are not reflected. History is never persisted or logged.
- Approvals require `tool.observe` to list and `tool.approve` to resolve; the
  decision must be one of the record's options, a question requires
  bounded `answer` stored (not discarded), and `task_id` must belong to the exact
  SessionRef. Options/count/bytes are bounded; duplicate deterministic IDs return
  `CONFLICT`. `native_applied` is always false.

## MCP / tools

`harnessport-mcp-echo` is a separate HarnessPort-owned process speaking stdio
JSON-RPC 2.0: `initialize`, `tools/list`, `tools/call`, correlation IDs, bounded
text, `additionalProperties:false`, no shell/filesystem/network. Provisioning
requires `tool.provide`, binds environment/installation/session/optional task,
uses the original grant expiry, and limits active provisions to 16. Every call
rechecks scope/expiry; a revoked/expired handle is removed and restoring the grant
does not revive it. `unprovide` waits for an in-flight call through the session
lock and then terminates the process. This is an actual isolated fixture, not a
native MCP install in any agent profile; native MCP remains **NOT VERIFIED**.

## Schema

Schema **v8**. `r7_tasks` and `r7_task_meta` (fingerprint, owner PID/start marker,
timestamps) are verified before the version stamp. The unique request key is
checked through the actual nonpartial unique index whose columns are exactly
`request_key`, not a SQL substring. Older schemas migrate compatibly and COMMIT
failures roll back.

## State exclusivity and durable replay

- `CoreState::new` takes an exclusive OS lock (`flock` on Unix,
  `LockFileEx` on Windows) on `<state>/core.lock` before reading/creating
  `api-token` or opening/mutating `registry.sqlite`; the guard lives in the
  Core state for the process lifetime. Unix `Drop` explicitly releases the
  lock with `LOCK_UN` (Windows uses `UnlockFileEx`): closing the descriptor
  alone is not enough if a concurrently forked child briefly holds an inherited
  copy of the open file description, so the explicit unlock is what keeps the
  lock release deterministic. A second Core for the same state dir is rejected
  with typed `CONFLICT` before mutation or any SSH/adapter spawn; an
  unsupported platform fails closed (`UNSUPPORTED`). This is not a PID marker.
- The shipped daemon validates watch arguments and all operator configs, and
  reserves its loopback listener, before state, config, token, registry or
  child-process setup; a busy port or invalid config exits without side
  effects.
- Event sequence is durable before the event becomes visible in memory:
  `append_durable` persists the sequence through the Registry cursor first
  and consumes the sequence only after persistence succeeds. On restart the
  event log resumes from the persisted watermark/watermark+1, so old cursors
  are never silently satisfied by a newly numbered empty window. For the
  unfiltered `/v1/events` stream, a cursor below the watermark/evicted window
  or above the current latest sequence returns typed `CURSOR_GAP` (HTTP 409);
  a scoped stream returns the retained window with an explicit `gap:true`
  marker and advances `cursor` to the durable watermark. Dedupe by `event_id`
  and the bounded window remain. This is fixture-tested; real host power-loss
  durability is **NOT VERIFIED**.

## Errors and scope

Existing codes remain: `NOT_AUTHENTICATED`, `PERMISSION_REQUIRED`, `UNSUPPORTED`,
`NOT_INSTALLED`, `INCOMPATIBLE_VERSION`, `SESSION_NOT_FOUND`, `BUSY`,
`DISCONNECTED`, `ENGINE_ERROR`, `CURSOR_GAP`; R7 adds `INVALID_INPUT`, `NOT_FOUND`,
`CONFLICT`, `TIMEOUT`, `NOT_VERIFIED`.

## Out of scope / NOT VERIFIED

R8a/R8b/R9 are separate phases with their own evidence; native controller/Bridge,
native cancel/approval writes, native model discovery, native MCP installation,
and native live send/attach against real agents remain out of scope here. The
real adapter path is fixture-certified; no native agent/config/profile was
changed, no paid request was made, and remote access was not enabled.

R9 (new frontend) is a separate opt-in UI on top of this API, merged in limited
scope as PR #30 (browser/visual acceptance NOT VERIFIED); R9 adds no `/v1`
route, grant or domain state and does not change the contracts above. This
document certifies neither R8 runtime/remote execution nor R9 UI acceptance.
