# HarnessPort R7 Backend API (v1, R7/1)

Loopback-only, bearer-authenticated API for a future independent frontend. It
does not serve a UI and does not expose native credentials or conversation text.
Base URL: `http://127.0.0.1:<port>`; all routes except `/v1/health` need
`Authorization: Bearer <api-token>`.

## Versioning and capability gate

`GET /v1/r7` reports `apiVersion: "r7/1"`, `nativeLive: "NOT_VERIFIED"`,
`controller: "UNSUPPORTED"` and `bridge: "NOT_INSTALLED"`. Unsupported native
capabilities return typed `UNSUPPORTED`/`NOT_VERIFIED`; they are never replaced by
fabricated success.

| Route | Purpose | Support |
|---|---|---|
| `GET /v1/r7` | R7 version/limits/capability matrix | fixture |
| `GET /v1/environments`, `/v1/runtimes` | existing R2 inventory | accepted |
| `GET /v1/engines` | installations known from sessions + adapter capabilities | fixture/observed |
| `GET /v1/projects` | project ids discovered from native sessions | observed |
| `GET /v1/sessions` | existing session metadata | accepted |
| `GET /v1/models` | model discovery | **UNSUPPORTED** (`supported:false`, explicit reason) |
| `POST /v1/sessions/history` | scoped native history metadata; text NOT_FORWARDED | fixture/observed |
| `GET /v1/events` | scoped SSE replay (`environment_id`, `installation_id`, `session_id`, `task_id`, `cursor`) | in-memory window, typed gap |
| `GET/POST /v1/tasks` | durable one-user-request Task lifecycle | fixture adapter path |
| `GET /v1/tasks/{id}` | durable state/result/error | fixture |
| `POST /v1/tasks/{id}/cancel` | native cancel | **UNSUPPORTED** until an adapter proves it |
| `GET /v1/tools` | ToolCatalog (echo fixture) | fixture, native tools NOT_VERIFIED |
| `GET/POST /v1/approvals` | pending approval fixture + record decision | native reply NOT_VERIFIED |
| `POST /v1/approvals/{id}/resolve` | record allow/deny, `native_applied:false` | fixture |
| `GET /v1/questions` | pending question fixture | fixture |
| `POST /v1/questions/{id}/resolve` | record answer, `native_applied:false` | fixture |
| `GET/POST /v1/mcp/provisions` | opt-in scoped echo-tool provisioning | fixture MCP JSON-RPC path |
| `GET /v1/mcp/provisions/{id}` | provision/tools snapshot | fixture |
| `POST /v1/mcp/provisions/{id}/call` | `tools/call` through JSON-RPC wire shape | fixture |
| `POST /v1/mcp/provisions/{id}/unprovide` | revoke/cleanup | fixture |

## Task semantics

One Task is **one user's request/run** in one native `SessionRef`, not one LLM
reply. A Task can contain many internal steps; native sessions observed without a
user request do not create Tasks.

`POST /v1/tasks` body:

```json
{
  "session_ref": {
    "installation": {
      "environment_id": "env-r7",
      "engine_id": "r7-fixture",
      "installation_id": "r7-install"
    },
    "native_session_id": "ses_r7",
    "project_id": "proj-r7"
  },
  "request_id": "req-1",
  "text": "one user request",
  "model": null
}
```

- `request_id` is idempotent in `environment + installation + engine` scope.
  Repeating it returns the existing Task and never sends a second native prompt.
- The binding, full SessionRef and `session.send` scoped grant are checked before
  spawn; foreign/mismatched sessions get typed `PERMISSION_REQUIRED`.
- A Task with an unsupported adapter is stored `failed`, not `completed`.
- Interrupted `accepted`/`working`/`waiting` Tasks become `disconnected` after
  registry recovery; unknown outcomes are never reported as success.
- Task events (`EventPayload::Task`) include full session identity and `task_id`;
  `GET /v1/events?task_id=...` exposes only that scope.

## Tools, approvals and MCP

The only catalogued tool is the isolated fixture `echo` (`mcp-jsonrpc-2`).
Provisioning and every call require `tool.provide` scoped to the session; the
grant is rechecked on each call and expiry returns a typed permission denial.
`unprovide` removes the provision immediately. The wire request is serialized and
parsed as `tools/call`; this is a HarnessPort-owned fixture, **not** native MCP
provisioning in an agent profile.

Approval/question fixtures require `tool.observe`, persist only in Core memory,
and record decisions with `native_applied:false`. Native approval replies are
NOT VERIFIED; no native config or profile is modified.

## Error codes

Existing codes remain: `NOT_AUTHENTICATED`, `PERMISSION_REQUIRED`, `UNSUPPORTED`,
`NOT_INSTALLED`, `INCOMPATIBLE_VERSION`, `SESSION_NOT_FOUND`, `BUSY`,
`DISCONNECTED`, `ENGINE_ERROR`, `CURSOR_GAP`.
R7 adds `INVALID_INPUT`, `NOT_FOUND`, `CONFLICT`, `TIMEOUT`, `NOT_VERIFIED`.
Messages are sanitized; no prompts, tokens or native history are echoed.

## Explicitly out of scope

R8a container/sandbox operations, R8b remote access, R9 UI, native controller/
Bridge, native cancel/approval writes, real model discovery, and native MCP
installation. Windows native runtime and macOS remain NOT VERIFIED. The existing
legacy DSH alias exception is unchanged.
