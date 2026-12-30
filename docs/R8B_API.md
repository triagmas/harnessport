# R8b — remote hosts API

Status: **implementation branch for Issue #23; one grouped PR, not merged
yet**. Base `f89234ae4f71acab9af00f1daa000ec77da833a6`. This document describes
the additive API implemented in this branch; it is fixture/hermetic evidence
only. Real SSH, real remote hosts, real remote Docker/Podman and remote engine
adapters are **BLOCKED / NOT VERIFIED** until separate owner approval. R8b does
not close the R8a runtime gate (Issue #18 OPEN) and does not start R9.

## Security invariants

- **Default deny:** without `--r8b-config` no remote host exists, every
  `/v1/remote-hosts...` route returns `403`/`404` according to its checks, and
  no SSH process is spawned. Local R7/R8a/legacy routes keep their behavior.
- **Bearer required:** every route requires the Core bearer token; missing or
  wrong token is `401 NOT_AUTHENTICATED`.
- **Scoped grants:** `remote.host.read`, `remote.connect`,
  `remote.inventory.read`, `remote.events.read`, `session.read`,
  `session.send`, `session.watch`, `session.attach`, `task.read`,
  `task.cancel` are checked against the remote environment/installation/
  session/task scope. `container.inspect`/`container.attach` require a
  separate container grant bound to host, environment, runtime, daemon id,
  full container id and optional Task id.
- **Check before and after awaits:** grants and config generation are checked
  before any remote RPC and again after each awaited call, before parsing or
  exposing peer data, returning a response or persisting cursor/seen/attachment
  state. Channel calls capture config generation, `connect_seq` and the exact
  channel; a replaced/closed channel or changed generation fails closed and
  never returns stale data. A connect attempt captures host/config
  generation/runtime sequence under one lock and revalidates before launch and
  after handshake/install. Container detail/attach require the exact daemon
  and full container id to still be present in the latest inventory. A config
  replacement also invalidates already-open remote adapter transports.
- **Detach identity:** observe detach is local-only with zero remote RPCs.
  DELETE without `daemon_id` fails with `409 CONFLICT` when multiple active
  observations match the same host/runtime/container id; no record is mutated.
  Supplying `daemon_id` selects exactly that observation.
- **Pinned peer:** host key fingerprint, known_hosts entry, SSH handshake
  environment/connector id/host OS and connector protocol version are verified
  before inventory or any other remote call. Identity, version and epoch
  failures never trigger automatic retries.
- **Observe-only containers:** remote inventory/detail is sanitized and
  read-only. Attach/detach only create/remove Core-local observation records;
  detach works offline and performs zero remote RPCs. No remote
  create/start/stop/remove/exec route exists in R8b.
- **At-most-once dispatch:** remote `sendMessage` uses a deterministic
  `dispatch_id`, durable Core metadata in `r8b-state.json`, and the connector
  journal claim before the adapter call. Core claims under `state`→`config`
  locks after verifying config generation, live grant and captured grant
  scope; same-fingerprint duplicates never overwrite, and the 4096 hard cap
  fails closed without evicting pending, unknown or terminal tombstones. A
  failed claim persists nothing and makes zero adapter calls. Duplicate Task
  POST / same request id / reconnect / Core restart never resend; ambiguous
  outcomes, terminal save failures and grant/config invalidation at save time
  are returned as `outcome_unknown`/`unknown` or an error, never as success.
  Connector terminal writes use a `journal.commit` marker recovered on reopen
  before duplicate lookup; the connector returns `JOURNAL_UNAVAILABLE` and
  shuts the adapter if its terminal journal save fails, and corrupt/partial
  journals fail closed.
- **Scoped events:** Core verifies the connector journal epoch, filters foreign
  environment/epoch/stream events, overwrites `host_id` from Core config,
  deduplicates by `event_id`, and persists cursor/epoch across restarts. A
  changed epoch or evicted cursor is `409 CURSOR_GAP`; gaps are never silently
  skipped.
- **Legacy compatibility:** new DTOs/schemas are additive. Legacy
  `/v1/environments`, `/v1/events`, `EventEnvelope`/`EventPayload` and local
  `/v1/engines` behavior are unchanged; remote engines are listed only via
  `/v1/remote-hosts/{host_id}/engines` and are filtered out of local
  `/v1/engines`.

## Configuration

`harnessportd --r8b-config <absolute.json>` loads an operator-only strict file
(`deny_unknown_fields`; Unix mode check for not group/world writable is
unconditional and fails closed on F: drvfs). Local SSH program/identity/
known_hosts/config/ssh_config files and the remote connector config get the
same fail-closed POSIX mode treatment; no mode probe file is created. Missing
config keeps R8b disabled. Full field semantics are in
[R8B_REMOTE.md](R8B_REMOTE.md).

## Routes

All routes are additive and bearer-authenticated. `host_id` is the operator
id from `--r8b-config`.

| Method | Path | Grants | Purpose / notable checks |
|---|---|---|---|
| GET | `/v1/r8b` | any `remote.host.read` | Protocol `r8b/1`, API `r8b/1`, capability flags. Always reports container mutation/probe/MCP/multi-user/listener as `false`. |
| GET | `/v1/remote-hosts` | `remote.host.read` per host | Sanitized host statuses only (`host_id`, `environment_id`, state, timestamps, attempt, sanitized error); unreadable hosts are omitted. |
| GET | `/v1/remote-hosts/{host_id}` | `remote.host.read` | One status plus capability flags; `404` unknown host. |
| POST | `/v1/remote-hosts/{host_id}/connect` | `remote.connect` | Explicit connect: pinned SSH launch + handshake; returns `{host: status}`. Identity/version failures are non-retryable. |
| POST | `/v1/remote-hosts/{host_id}/disconnect` | `remote.connect` | Immediate offline transition, closes channel, no retry. |
| GET | `/v1/remote-hosts/{host_id}/runtimes` | `remote.inventory.read` | Cached sanitized runtime inventory + container count, `origin: external`, `control: observe`. Refreshes when no cache. |
| POST | `/v1/remote-hosts/{host_id}/runtimes/refresh` | `remote.inventory.read` | Bounded read-only `runtime.inventory` refresh; validates returned identity against host/environment/runtime/daemon id, rechecks grant/generation/channel after await, and marks stale observe attachments `interrupted`. |
| GET | `/v1/remote-hosts/{host_id}/runtimes/{docker\|podman}/containers` | `remote.inventory.read` | Sanitized containers filtered by runtime; `origin: external`, `control: observe`. |
| GET | `/v1/remote-hosts/{host_id}/runtimes/{docker\|podman}/containers/{container_id}` | `container.inspect` container grant (optional `?task_id=`) | Exact `runtime.inspect`, rechecks full daemon/container identity and grant after await and requires the candidate in the latest inventory; returns candidate + daemon id, `lifecycle_untouched: true`, grant id. |
| POST | `/v1/remote-hosts/{host_id}/runtimes/{docker\|podman}/containers/{container_id}/attach` | `container.attach` container grant (optional `?task_id=`) | Inspects exact container read-only, requires the candidate in the latest inventory, rechecks grant/generation under state lock, then stores a local observation record; `lifecycle_untouched: true`. |
| DELETE | `/v1/remote-hosts/{host_id}/runtimes/{docker\|podman}/containers/{container_id}/attach` | `container.attach` grant for the stored full identity | Removes only the local observation record; works offline, zero remote RPCs, `remote_mutation: false`. Optional `?daemon_id=` disambiguates multiple active observations; ambiguity without it is `409 CONFLICT` and mutates nothing. |
| GET | `/v1/remote-hosts/{host_id}/engines` | `session.read` | Requires online host; returns R7 discovery-shaped engines for the remote environment only; grant/generation rechecked before response. Local `/v1/engines` filters these out. |
| GET | `/v1/remote-hosts/{host_id}/events?stream=host&cursor=…&epoch=…&limit=…` | `remote.host.read` + `remote.events.read` | Finite scoped replay; default stream `host`, limit clamped 1..64; returns `events`, `next_cursor`, `journal_epoch`. Persists Core cursor and dedupe. |

### Existing R7 routes over remote bindings

Configured `adapter_bindings` add synthetic remote R7 bindings (`r8b://host/
adapter`). R7 discovery (`/v1/engines`, `/v1/projects`, `/v1/sessions/...`),
remote session reads and R7 Task creation reuse the existing scoped-grant and
Task lifecycle contracts. Remote Task `sendMessage` is at-most-once as above.
R7 MCP provisioning is explicitly `501 REMOTE_UNSUPPORTED` for remote
bindings. Native remote cancel is **NOT IMPLEMENTED / NOT VERIFIED** (the
existing R7 cancel route already rejects unsupported native cancel).

## Error mapping

Machine codes use existing `ErrorCode` plus additive
`IDENTITY_MISMATCH`, `REMOTE_UNAVAILABLE`, `JOURNAL_UNAVAILABLE`,
`REMOTE_UNSUPPORTED`.

| HTTP | Typical codes / meaning |
|---:|---|
| 400 | `INVALID_INPUT`: malformed config/host/stream/container id, invalid `kind`, or unknown request fields. |
| 401 | `NOT_AUTHENTICATED`: missing/wrong bearer token. |
| 403 | `PERMISSION_REQUIRED`, `APPROVAL_REQUIRED` or `IDENTITY_MISMATCH`: missing/expired/cross-scope grant, rejected `ssh_config`, unsafe mode/path, foreign handshake identity. Zero remote mutation/RPC on pre-check failures. |
| 404 | `NOT_FOUND`: unknown host or local attachment record. |
| 409 | `CONFLICT`, `CURSOR_GAP`, `BUSY`: duplicate dispatch fingerprint conflict, epoch/cursor gap, or journal/state conflict. |
| 501 | `UNSUPPORTED`, `REMOTE_UNSUPPORTED`, `NOT_VERIFIED`: unsupported adapter/MCP method, malformed/foreign inventory/detail, unverified container identity, absent journal. |
| 502 | `INCOMPATIBLE_VERSION`, `JOURNAL_UNAVAILABLE`, `ENGINE_ERROR`: protocol mismatch, corrupt/missing durable journal, failed connector call. |
| 503 | `REMOTE_UNAVAILABLE`, `DISCONNECTED`: host offline/reconnecting or transport lost. No automatic resend. |
| 504 | `TIMEOUT`: bounded remote call timed out. |

Exact payloads are structured `PortError` (`code`, `message`); messages are
sanitized and never include stderr, key material or prompt/history.

## State and restart behavior

- Durable Core metadata lives in `<state>/r8b-state.json` and plain saves use
  a unique `create_new` temp file, requested mode `0600`, file `fsync`, atomic
  rename and parent-directory `fsync` (all errors propagated; previous target
  preserved on pre-rename failure). Terminal transitions add a two-phase
  `r8b-state.commit` marker listing affected dispatch ids; it is written and
  synced first, then state is written and parent-synced, then the marker is
  removed and the directory synced again. Failure to remove the marker leaves
  the terminal commit unproven and fails closed; once the unlink succeeds the
  terminal state is already durable (its directory fsync completed), so a
  post-unlink directory-open/sync error does not turn that durable outcome
  into an error. If the unlink itself does not survive a crash, the resurrected
  marker conservatively downgrades the record to `unknown` on load. On load, a
  pending marker downgrades its listed terminal records to `unknown` with
  result/error cleared before clearing the marker; a missing/corrupt marker or
  marker-removal failure fails Core startup closed (`JOURNAL_UNAVAILABLE`).
  State holds pinned journal epochs,
  observation attachments, stream cursors, bounded seen-event dedupe list (512
  ids) and bounded dispatch metadata. Corrupt state fails Core startup closed.
- On state load, undetached observation records are marked `interrupted`
  (never adopted as live) and the state is re-saved.
- Dispatch metadata survives Core restart: a `completed` record whose commit
  was confirmed replays its stored result, `failed` replays its error,
  `dispatching`/`unknown` (including marker-downgraded terminal entries)
  returns
  `{accepted:false, deduplicated:true, duplicate:true, status:"outcome_unknown"}`,
  a changed payload fingerprint returns `409 CONFLICT`, and a new `request_id`
  is a separate dispatch. Terminal save failure or grant/config invalidation
  at commit leaves `unknown` with no result and returns an error, never
  `completed`. Reconciliation on connect/reconnect only reads
  `adapter.dispatch_status`; it commits a terminal result only when connector
  entry identity and the current record, config generation, connection/channel,
  host/binding and stored plus live grant scope all still match, and it never
  resends.

## Known limits (not implemented / not verified)

- No public listener, ingress, reverse tunnel, auto-discovery, SSH-agent/TOFU
  or native-credential import.
- No remote container mutation, remote owned sandbox, probe `exec`,
  Task-in-container or remote MCP provisioning.
- Real OpenSSH transport, real remote connector execution, real remote
  Docker/Podman inventory, real remote adapters/Task E2E and network reconnect
  are **NOT VERIFIED / BLOCKED**; all R8b tests use pinned fake peers or fake
  executables. Windows/macOS gates were **NOT RUN / BLOCKED** in this
  Linux/WSL2 environment.
- `ssh_config` files with directives are rejected; only comment/blank files
  are tolerated and the file is never passed to `ssh` (explicit argv only).
- ACL/drvfs POSIX-mode enforcement on F: is **NOT VERIFIED**. Rework was
  verified F:-only without a C: fallback or mode-check waivers: F: reports
  `0777` for every file/dir and does not enforce executable/private bits, so
  mode-dependent suites and the positive SSH/config/connector-binary fixtures
  are **BLOCKED** on F: (exact suite counts in the evidence doc). Connector
  direct unit/dispatch tests bypass file-mode fixtures by constructing the
  config structure in memory, while production `ConnectorConfig::load` still
  rejects unsafe/unenforced modes.
- R8b does not certify R8a runtime execution or close Issue #18; R9/UI was not
  started.
