# HarnessPort — OpenCode Engine Adapter

Independent adapter package for OpenCode. Current environment has no OpenCode
installation; this package is fail-closed until a supported native read-only
API/format is verified.

## Contract

- `sdk_api: "1"`, engine `opencode`, line JSON-RPC over stdio.
- `detect` → `Vec<Capability>`; all capabilities false with a typed reason.
- `listSessions` → `NOT_INSTALLED` when no CLI/data root exists; otherwise
  `UNSUPPORTED` (native read-only API/format not confirmed).
- `getHistory`, `watchSession`, `sendMessage`, `resumeSession` → typed
  `UNSUPPORTED`; no native store read, server spawn or prompt.

## Configuration

| Variable | Meaning | Default |
|---|---|---|
| `HARNESSPORT_OPENCODE_ENVIRONMENT` | trusted environment binding | — |
| `HARNESSPORT_OPENCODE_INSTALLATION` | installation id | `opencode` |
| `HARNESSPORT_OPENCODE_DATA` | expected native data root (existence check only) | `~/.local/share/opencode` |

## Status

BLOCKED for native PASS: OpenCode not installed in WSL or Windows PATH.
No native config, auth, database or history is read. Attach/fallback remains
unimplemented until a documented versioned read-only API is available.
