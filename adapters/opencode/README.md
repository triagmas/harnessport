# HarnessPort — OpenCode Engine Adapter

Read-only adapter for the documented OpenCode HTTP API. It connects only to an
operator-configured, existing loopback endpoint. It never starts OpenCode, never
reads its SQLite/config/auth stores and never sends prompts.

## Contract

- `sdk_api: "1"`, engine `opencode`, line JSON-RPC over stdio.
- `detect` → `Vec<Capability>`; `session.read` true only when the configured
  endpoint answers `GET /api/project`. `session.watch` and `session.send` false.
- `listSessions`: `GET /api/project` + paginated `GET /api/session` (contract
  `{data:[Session.Info], cursor:{next}}`).
- `getHistory`: `GET /api/session/{id}` + paginated
  `GET /api/session/{id}/message` (user text, assistant text/tool metadata).
- `watchSession`, `sendMessage`, `resumeSession` → typed `UNSUPPORTED`.
- No auto-start, no redirects, no remote endpoints, no writes, no server shutdown.

## Configuration

| Variable | Meaning |
|---|---|
| `HARNESSPORT_OPENCODE_ENVIRONMENT` | trusted environment binding; required |
| `HARNESSPORT_OPENCODE_INSTALLATION` | installation id; default `opencode` |
| `HARNESSPORT_OPENCODE_ENDPOINT` | existing loopback URL, e.g. `http://127.0.0.1:4096` |
| `HARNESSPORT_OPENCODE_AUTH` | optional bearer token; never logged |
| `HARNESSPORT_OPENCODE_CLI_PATHS` | optional explicit executable candidates (delimiter-separated) |

Limits: shared 8 s operation deadline (each request min(remaining, 5 s)),
incremental body cap 8 MiB, aggregate budget 32 MiB, 10 session pages,
20 message pages, 5000 messages.
Incomplete/repeated pagination is a typed `UNSUPPORTED`, never a silent
continuation. Response schema is pinned (`opencode-http-2026-12`) and validated;
mismatch fails closed. API contract: <https://opencode.ai/docs/api> (OpenAPI
`/docs/openapi.json`). Native OpenCode live server was NOT available; mock HTTP
contract tests are the evidence, not a native E2E PASS.

## Discovery

Executable detection requires a regular executable file (mode `0111` on Unix;
`.exe`/`.cmd` file on Windows). Directories and non-executables are not counted.
If an executable/data root exists but no endpoint is configured, operations
return typed `UNSUPPORTED`; absence returns `NOT_INSTALLED`.


## Live attach (R6, observe only)

Additive methods `attachSession`, `nextAttachEvents`, `detachAttachment` use the
documented SSE stream `GET /api/event`. Only `mode=observe` is supported;
`control` is typed `UNSUPPORTED` because native fencing is not proven. Each
attachment is session-scoped, deduplicated by source event ID, reconnects with
`Last-Event-ID`, and returns `gap=true` on disconnect/overflow. Tool and approval
events are observation only. No server start/stop, no native writes.

Core-owned attach binding: exact SessionRef/mode/lease; every poll rechecks
capability and current grant. Adapter aborts SSE at grant/TTL deadline, clears
the queue, validates full event identity, and supports LF/CRLF, fragmented and
oversized-frame resync with bounded byte/count queues. Delivery cursor is the
last delivered event; transport cursor is the last received event.
