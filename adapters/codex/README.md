# HarnessPort — Codex Engine Adapter

Read-only adapter for native Codex CLI sessions.

## Contract

- `sdk_api: "1"`, engine `codex`, line JSON-RPC over stdio.
- `detect` → `Vec<Capability>` (`session.read`, `session.watch` true when a bounded
  native session root is readable; `session.send` false).
- `listSessions`, `getHistory`, `watchSession` (bounded file snapshot).
- `sendMessage` / `resumeSession` → `UNSUPPORTED`; no native turn, login or setup.

## Configuration

| Variable | Meaning | Default |
|---|---|---|
| `HARNESSPORT_CODEX_SESSIONS` | allowed native sessions root | `~/.codex/sessions` |
| `HARNESSPORT_CODEX_ENVIRONMENT` | trusted environment binding; required for reads | — |
| `HARNESSPORT_CODEX_INSTALLATION` | installation id | `codex` |

## Native format / limits

Codex rollout files `rollout-*.jsonl` / `.jsonl.zst` under `YYYY/MM/DD`.
Empty/corrupt `.jsonl.zst` is skipped before stream setup; fd ownership transfers
to the reader only after successful creation. Discovery is incremental
(`opendirSync`), skips symlinks, caps dirs/entries/files,
file size 64 MiB, expanded zstd 128 MiB and aggregate scan bytes 512 MiB.
Discovery stores metadata only; for `.jsonl.zst` it streams only the first line
instead of expanding the rollout. Full rollout is parsed only for the selected
session. Records are validated before use (JSON, `session_meta`, line/record
limits); malformed files are skipped and counted.
History/watch use one strict projection: user/assistant text blocks, stable
file-index event IDs, model from `turn_context`, parent thread id. Malformed
content is a typed error; tool payloads and developer/system prompts are not
exposed. Responses above the Core 1 MiB IPC frame produce typed `UNSUPPORTED`.
Cursor is opaque (file record index + inode generation + prefix fingerprint);
invalid/negative/fractional/out-of-range values → `CURSOR_GAP`; rewrite or
replacement → `CURSOR_GAP`; append keeps the cursor. Duplicate native session
ids are skipped, not exposed. History/watch responses are capped at 8 MiB.

## Limits

Native Codex CLI version 0.172.0 was inventoried on Windows; native probe was
NOT executed. No attach/resume; no app-server spawn. Windows native E2E and
macOS are NOT VERIFIED.
