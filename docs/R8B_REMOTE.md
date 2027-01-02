# R8b — remote hosts and pinned SSH transport

Status: **PR #24 merged in master 2026-12-31 (squash
`35a3529a647f51a14255094de6139376f9818c33`, tree
`63d38a1fdc9efd158328b67e2859511a06daf0af`; accepted head
`aeb0f7f3a88d6705b83ba7662bf98dda402342bf`) as limited fixture/source
acceptance**; base was `f89234ae4f71acab9af00f1daa000ec77da833a6`. This is a
hermetic fixture/source implementation: no real SSH/network connection, remote
host, remote Docker/Podman call or remote engine adapter was executed. Those
capabilities remain **BLOCKED / NOT VERIFIED** pending separate owner approval.
R8a native runtime gate (Issue #18) stays OPEN. R9 merged separately as PR #30
in limited scope (browser/visual acceptance NOT VERIFIED). The current unmerged
`impl/core-hardening` branch (Issue #31) adds fixture-tested hardening only; no
new real SSH/runtime evidence.

Two rework passes (2026-12-30) harden local-path/file modes, durable writes,
dispatch terminal outcomes, post-await authorization and channel-binding
checks, detach ambiguity, bounded stdio framing, atomic dispatch claims,
reconciliation authority, connect config snapshots and post-rename commit
recovery. Rework verification was run **F:-only**; POSIX-mode-dependent
positive tests are **BLOCKED** on F: drvfs (details and exact suite counts in
`docs/reviews/2026-12-30-r8b-evidence.md`).

## Architecture

```
Core (Rust, loopback API)
  └─ pinned OpenSSH child (explicit argv, cleared env, fixed remote command)
       └─ harnessport-remote-connector --config <remote.json> --stdio
            ├─ strict connector config allowlist
            ├─ read-only local runtime provider (docker/podman)
            ├─ allowlisted local Engine Adapter processes
            └─ durable remote journal (0600/0700)
```

- Core only makes **outbound** connections to explicitly configured hosts.
  There is no listener, ingress, port forwarding, reverse tunnel, relay server
  or automatic network discovery.
- The connector is transient per SSH session, has no shell/exec passthrough
  and no engine-specific logic. All adapter/runtime operations come from its
  operator-owned config; Core cannot supply executable paths, argv, endpoints
  or manifests.
- Each remote host is bound to one environment id, one pinned connector id and
  one host OS. Multiple hosts may not reuse an environment id.

## Core configuration (`--r8b-config`)

`harnessportd --r8b-config <absolute.json>` loads a strict JSON file
(`deny_unknown_fields`), validates every host/grants/binding **before** any SSH
spawn and exits nonzero on any error. Without the flag every remote operation
is denied and no SSH is started. The file must be a regular non-symlink file
and must not be group/world writable. The mode check is unconditional on Unix
and fails closed when the filesystem reports unsafe bits (for example F:
drvfs across its whole mount); no probe file is created and no mode check is
waived.

Minimal shape:

```json
{
  "version": "r8b/1",
  "hosts": [
    {
      "id": "prod",
      "environment_id": "remote-prod",
      "host_os": "linux",
      "ssh_program": "/usr/bin/ssh",
      "ssh_config": "/etc/harnessport/ssh_config.comments-only",
      "known_hosts": "/etc/harnessport/known_hosts.prod",
      "host_key_fingerprint": "SHA256:<base64-no-padding>",
      "hostname": "host.example",
      "port": 2222,
      "user": "deploy",
      "identity_file": "/etc/harnessport/id_ed25519.prod",
      "remote_connector": "/opt/harnessport/bin/harnessport-remote-connector",
      "remote_config": "/etc/harnessport/r8b-remote.json",
      "expected_connector_id": "connector-prod-1",
      "auto_connect": false,
      "reconnect": {
        "enabled": true,
        "max_attempts": 5,
        "base_ms": 1000,
        "max_ms": 30000
      },
      "connect_timeout_ms": 10000
    }
  ],
  "adapter_bindings": [
    {
      "host_id": "prod",
      "adapter_id": "pi",
      "installation_id": "install-prod",
      "engine_id": "pi"
    }
  ],
  "grants": [
    {
      "id": "g-host-read",
      "permission": "remote.host.read",
      "expires_at_unix_ms": 2000000000000,
      "scope": {
        "environment_id": "remote-prod",
        "installation_id": null,
        "engine_id": null,
        "session_ref": null,
        "task_id": null
      }
    }
  ],
  "container_grants": [
    {
      "id": "cg-inspect",
      "permission": "container.inspect",
      "expires_at_unix_ms": 2000000000000,
      "host_id": "prod",
      "environment_id": "remote-prod",
      "runtime": "docker",
      "daemon_id": "daemon-id-from-runtime-inventory",
      "container_id": "full-container-id",
      "task_id": null
    }
  ]
}
```

Validation rules (fail-closed):

- `version` must be `r8b/1`; unknown fields rejected at every level.
- `ssh_program`, `identity_file`, `known_hosts`, optional `ssh_config` and the
  `--r8b-config` file must be absolute regular non-symlink files with
  conservative local-path syntax (no whitespace/control, quotes, backslash,
  `~`, shell metacharacters or OpenSSH `%` tokens). `ssh_program` must be
  owner-executable and not group/world writable; `identity_file` mode must be
  exactly private (`mode & 0o077 == 0`); config/known_hosts/ssh_config must not
  be group/world writable. These POSIX mode checks are unconditional on Unix,
  propagate permission errors and fail closed when mode enforcement cannot be
  confirmed; they are never skipped by a mode probe.
- `ssh_config` may contain only comments/blank lines; any directive is
  rejected with `403 PERMISSION_REQUIRED`. The file is **never passed to ssh**.
- `known_hosts` must contain exactly one active entry matching
  `hostname`/`[hostname]:port`; hashed, wildcard, comma-list, `@` markers and
  multiple lines are rejected. Its key type must be allowed and its SHA-256
  fingerprint must equal `host_key_fingerprint` exactly
  (`SHA256:<base64-no-padding>`).
- `hostname`, `user`, remote paths, ids and tokens use strict charsets; no
  shell metacharacters, whitespace or option-like values.
- `id` and `environment_id` are unique; `adapter_bindings` must reference a
  configured host and are unique per `(host_id, adapter_id)`.
- Grant permissions are limited to the R8b allowlist; grants must reference a
  configured remote environment. Container grants are container-only, match
  host/environment, and bind runtime, daemon id, full container id and an
  optional Task id.
- `connect_timeout_ms` is 1..120000; reconnect requires `base_ms > 0`,
  `max_ms >= base_ms`, `max_ms <= 300000`, `max_attempts <= 20` and
  `max_attempts > 0` when enabled.

## Pinned SSH transport

Exact argv (no shell, no shell interpolation):

```
<ssh_program> -F <null-device> -T -i <identity_file> -l <user> -p <port>
  -o BatchMode=yes -o StrictHostKeyChecking=yes -o CheckHostIP=no
  -o UpdateHostKeys=no -o UserKnownHostsFile=<known_hosts>
  -o GlobalKnownHostsFile=<null-device> -o IdentitiesOnly=yes
  -o IdentityAgent=none -o PubkeyAuthentication=yes
  -o PasswordAuthentication=no -o KbdInteractiveAuthentication=no
  -o HostbasedAuthentication=no -o GSSAPIAuthentication=no
  -o ForwardAgent=no -o ForwardX11=no -o ClearAllForwardings=yes
  -o ProxyJump=none -o ProxyCommand=none -o PermitLocalCommand=no
  -o RequestTTY=no -o CanonicalizeHostname=no -o ControlMaster=no
  -o ControlPath=none -o ControlPersist=no -o Tunnel=no
  -o ServerAliveInterval=15 -o ServerAliveCountMax=3 -o LogLevel=ERROR
  -o ConnectTimeout=<seconds> <hostname>
  <remote_connector> --config <remote_config> --stdio
```

`/dev/null` (or `NUL` on Windows) is used as the config and global known-hosts
file. The child process clears its environment and passes only `PATH`, `HOME`,
`LANG`, `LC_ALL`, `TMPDIR`, `SYSTEMROOT`, `WINDIR` if present. `stderr` is
closed (`Stdio::null()`); connector protocol diagnostics never cross to API
clients. Any secrets/canaries are absent from argv, API, events, state and
errors.

Core monitors the SSH child on a 100 ms loop and checks whether the child has
exited even between RPCs, so a transport loss transitions the host to
`reconnecting` and drives bounded retry. RPC calls have the connector-defined
bounded timeouts; a lost/timed-out call is never automatically re-sent.

## Connector configuration and invocation

The operator builds/installs `harnessport-remote-connector` separately on the
remote host (Core never installs it) and invokes:

```
harnessport-remote-connector --config /etc/harnessport/r8b-remote.json --stdio
```

Remote config is strict (`deny_unknown_fields`, absolute regular non-symlink
file, not group/world writable using an unconditional Unix mode check that
fails closed on drvfs):

```json
{
  "version": "r8b/1",
  "environment_id": "remote-prod",
  "connector_id": "connector-prod-1",
  "host_os": "linux",
  "state_dir": "/var/lib/harnessport-remote",
  "adapters": [
    {
      "id": "pi",
      "engine_id": "pi",
      "manifest": "/opt/harnessport/adapters/pi/manifest.json"
    }
  ],
  "runtimes": {
    "docker": { "executable": "/usr/bin/docker", "docker_endpoint": null },
    "podman": { "executable": "/usr/bin/podman", "podman_socket": null }
  },
  "limits": {
    "call_timeout_ms": 10000,
    "event_journal_capacity": 64,
    "max_dispatch_entries": 4096
  }
}
```

- `state_dir` must be absolute without `.`/`..`. On Unix the connector walks
  from `/` with anchored `openat`/`mkdirat` (`O_DIRECTORY|O_NOFOLLOW`), creates
  missing components with mode `0700`, and rejects symlink ancestors,
  non-directories and the root itself. An existing final directory must be
  owned by the connector user and have no group/world bits; the connector never
  `chmod`s an existing directory and fails closed instead. State files, the
  commit marker and journal leaves are opened without following a symlink and
  must be regular files. Journal writes use a unique `create_new` temp file
  (never a fixed `.tmp`), request `0600`, `fsync` the file, atomically rename
  and `fsync` the parent directory; the lock is opened `O_NOFOLLOW` as a
  regular `0600` file. File/dir open, permission, write, rename and sync errors
  are propagated and only the temp file created by that call is cleaned up on
  pre-rename failure; the previous target is preserved.
- **State-path lifetime/ancestor assumption (residual P2):** the anchored
  `openat`/`mkdirat` walk is a validation preflight only. Every directory fd,
  including the final `state_dir` fd, is closed when preflight returns;
  `Journal` stores a `PathBuf`, and `inspect`, lock acquisition, lock actions,
  commit-marker handling and atomic writes reopen paths string-wise. No dirfd
  or anchored-lifetime capability is held across calls. Security therefore
  assumes the operator places `state_dir` under trusted, owner-controlled
  ancestry (for example a private per-user state root); shared temp roots rely
  on their sticky/per-user structure. If an untrusted party can replace an
  ancestor directory between this preflight and a later reopen, path resolution
  can redirect locks or reads/writes. This residual TOCTOU is not closed by the
  current leaf/mode checks; a full anchored-handle rewrite or a stricter
  ancestor policy (which would reject standard shared temp roots) is out of
  scope for this pass.
- The connector config file itself must be a regular non-symlink file that is
  not group/world-writable. Adapter manifests are operator-pinned absolute
  regular non-symlink files; manifest must be an `EngineAdapter`, its `engine`
  must equal the allowlist `engine_id`, and it is spawned with
  argv/env_clear/cwd manifest directory like local adapter-host. Core can only
  name an allowlisted adapter id.
- Runtime executables, if given, must be absolute regular non-symlink files;
  otherwise `docker`/`podman` from PATH is used. The connector runs only
  read-only inventory/inspect paths from `CliRuntimeProvider`.
- Limits: `call_timeout_ms` 1..120000; `event_journal_capacity` 1..4096;
  `max_dispatch_entries` 1..1000000.

## Connector protocol (`r8b/1`)

Line-delimited JSON-RPC 2.0 over stdin/stdout, bounded frame size
(`MAX_FRAME_BYTES` = 1 MiB). Both Core (`SshInner::read_line`) and the
connector (`serve_stdio`) stream through `fill_buf`/`consume` and reject a
frame as soon as it would exceed `MAX_FRAME_BYTES`, without accumulating the
oversized body; an oversized frame (with or without a newline) or an
unterminated partial frame returns an error and terminates/invalidates that
channel. `initialize` is mandatory exactly once before any other method.
Unknown methods and malformed params are rejected; scope and identity are
validated at the boundary.

| Method | Behavior |
|---|---|
| `initialize` | Negotiates protocol version, expected journal epoch and identity; returns handshake (protocol, environment, connector id, host OS, capability list, durable journal epoch). Re-initialize → `CONFLICT`. |
| `environment.info` | Read-only host metadata/capabilities. |
| `runtime.inventory` | Read-only sanitized `RuntimeInventory` for Docker/Podman through `CliRuntimeProvider`; records only a bounded digest/count event in the journal. Raw inspect/env/mount never returned. |
| `container.inspect` | Sanitized detail for exact `runtime` + `container_id` from the latest inventory; daemon id derived from the runtime endpoint; no endpoint commands supplied by Core. |
| `adapter.open` | Opens an allowlisted adapter (ref-counted share); returns `engine_id` for Core binding verification. |
| `adapter.rpc` | Relays only the allowlisted deterministic R7 adapter methods (`detect`, `getCapabilities`, `listSessions`, `getHistory`, `attachSession`, `pollAttachment`, `detachAttachment`, `watchSession`, `sendCount`) with scope checks and bounded params; unknown methods rejected. |
| `adapter.dispatch` | Validates `dispatch_id`/`fingerprint` (64 hex), scope, sessionRef environment/engine and requestId; **atomically claims** the durable journal entry before one adapter `sendMessage`, then stores sanitized result/error. A failed claim makes zero adapter calls. Duplicate `dispatch_id`: same fingerprint returns stored status/result without adapter call; different fingerprint → `CONFLICT`. An ambiguous in-flight entry returns `outcome_unknown`/duplicate without blind resend. Terminal writes use a two-phase `journal.commit` marker; a pending marker on reopen downgrades unconfirmed terminal entries to `unknown` before duplicate lookup. If the terminal journal save fails, the connector returns `JOURNAL_UNAVAILABLE`, shuts the adapter and never reports success; a corrupt/partial journal fails closed before any adapter call. |
| `adapter.dispatch_status` | Read-only lookup by `dispatch_id`; absence of a record does not prove non-execution. |
| `adapter.close` | Decrements handle reference; only closes/kills the adapter child when refcount reaches zero. |
| `events.subscribe` | Validates stream name and returns the stream's current connector cursor and journal epoch (no mutation of Core cursor). |
| `events.poll` | Returns events strictly after `cursor` within the requested bounded `limit` (1..64) for the stream; epoch mismatch or evicted/ahead/absent history → `CURSOR_GAP`. Events carry journal epoch, environment id, stream, cursor, event id and sanitized data. |
| `events.unsubscribe` | Validates stream name and acknowledges; bounded journal remains. |

The journal stores only dispatch identity, fingerprint, state, sanitized
result/error, timestamps and bounded event data — never prompt text, message
contents, history or credentials. `journal.json` has a version/epoch,
bounded dispatch entries and bounded event streams. A journal that was
initialized but is missing one of its files or corrupt fails closed with
`JOURNAL_UNAVAILABLE`; a fresh journal is initialized once with an epoch.
Check+claim is serialized with an exclusive OS file lock so two connector
processes cannot both claim the same `dispatch_id`. Terminal writes use a
two-phase `journal.commit` marker listing the affected dispatch ids: the marker
is written and synced first, then journal data is written/renamed and its
parent synced, then the marker is removed and the directory synced again. On
reopen/initialize, any pending marker downgrades its listed terminal entries to
`unknown` with response/error cleared before normal serving; corrupt markers or
marker-removal failure fail closed. Once the unlink succeeds the terminal
journal write is already durable, so a post-unlink directory-sync failure is
best effort and does not fail the outcome; if the unlink does not survive a
crash, the resurrected marker conservatively downgrades the entry to `unknown`
on reopen. A duplicate after recovery returns
`outcome_unknown` and still performs no second adapter send. On connector
restart the journal survives; an absent record still never authorizes
automatic resend. Here "durable" describes these implemented rename/fsync and
fault-injection semantics, **not** verified hardware power-loss durability:
real power-loss/media failure remains `NOT_VERIFIED`. On Windows only the
limited `symlink_metadata`/regular-directory checks apply; POSIX `0700`/`openat`
guarantees do not transfer, and native Windows ACL, reparse-point/junction and
ancestor protections are **NOT VERIFIED / not provided**.

## Host lifecycle and reconnect

`RemoteHostState`: `configured` → `connecting` → `authenticating` → `online`;
loss transitions to `reconnecting`; explicit disconnect or exhausted/disabled
retry goes `offline`. Non-retryable failures map to `identity_mismatch`,
`auth_failed`, `incompatible` or `failed`.

- Only hosts with `auto_connect: true` connect at daemon start. No discovery of
  unconfigured hosts and no retry loop for them.
- On active session loss (`is_closed` or terminal transport error) the host
  enters `reconnecting`, in-flight observe attachments are marked
  `interrupted`, and the monitor retries with bounded exponential delay:
  attempt `n` waits `min(base_ms * 2^(n-1), max_ms)` and connects; total
  launches are initial + at most `max_attempts`. When attempts are exhausted
  the state becomes `offline` with sanitized `last_error`.
- Retryable codes are `REMOTE_UNAVAILABLE`, `DISCONNECTED` and `TIMEOUT`;
  identity/version/auth/journal errors are not retried.
- Reconnect revalidates the handshake and pinned epoch; a changed epoch fails
  closed (`JOURNAL_UNAVAILABLE`/`CURSOR_GAP`) and never continues silently.
  Persisted event streams are re-subscribed best-effort, but Core keeps its
  confirmed cursor and resumes `events.poll` from it (the subscribe response
  is not used to overwrite the cursor). Unresolved dispatch records are
  reconciled read-only via `adapter.dispatch_status`; they are never resent.
- `disconnect` sets `offline` immediately under the hosts lock, captures the
  exact `(channel, generation, connect_seq, offline status)`, closes only that
  captured channel and performs no retry. After the close await it rechecks
  under `hosts`→`config` that the same config generation and host still exist
  and the runtime is still at the captured generation/sequence, not desired
  online, and `offline`; if the host was removed, replaced or reconnected during
  close it returns typed `DISCONNECTED` and never resolves or returns the new
  host's status. A later `connect` is explicit. Remote hosts that are offline
  are skipped by R7 discovery; R7 Task/attach paths require online state.
- Every connect/reconnect lifecycle step carries the captured exact
  `(generation, connect_seq, channel Arc)` binding. Connect commits the pinned
  epoch, durable save and runtime/channel install atomically under
  `state`→`hosts`→`config`; a stale authority or failed save changes neither
  epoch nor live runtime/channel. Post-connect resubscribe, dispatch
  reconciliation, inventory refresh and monitor spawn stay pinned to that
  binding after every await, never retarget a replacement/removed host, and the
  connect result is only returned while the same binding is still online. The
  monitor starts only for the exact current generation/sequence and only its
  own binding can mark the host `reconnecting` or update retry flags.

## Durable Core state and event replay

Core stores `r8b-state.json` inside its state directory. Plain saves
(including a new dispatch claim) use a unique `create_new` temp file (never a
fixed `.tmp` path), request mode `0600`, `fsync` the file, rename atomically
and `fsync` the parent directory on Unix; open/write/permission/rename/sync
errors are propagated, and only the temp file created by that save is removed
on pre-rename failure. Terminal state transitions add a two-phase marker
`r8b-state.commit`: the marker lists affected dispatch ids and is written and
fsynced first, then state is written, renamed and parent-synced, then the
marker is removed and the directory synced again. On load, terminal records
listed by a pending marker are downgraded to `unknown` with result/error
cleared before the marker is cleared; a missing/corrupt marker or
marker-removal failure fails Core startup closed. After a successful unlink
the terminal state is already durable, so a post-unlink directory-sync error
is not treated as an indeterminate outcome; a crash that resurrects the
marker conservatively downgrades the record to `unknown`. A failed plain save
rolls back the in-memory mutation in the affected operation. The file contains version,
per-host journal epoch, observe attachments, per-stream cursor/epoch, bounded
seen-event ids (512) and bounded dispatch records (4096). Corrupt state or
wrong version fails Core startup closed. On load, undetached observation
attachments are marked `interrupted` and persisted.

Dispatch claims are serialized under `state`→`config` with config generation,
live grant and captured grant scope verification. Existing same-fingerprint
records are returned unchanged (never overwritten), a different fingerprint is
a conflict, and the 4096 hard cap fails closed for new ids without evicting
pending, unknown or terminal tombstones. A failed claim save rolls back and
makes zero adapter calls; if the claim was in fact persisted after rename, it
is retained in memory so a retry cannot resend. A terminal save or
grant/config-generation recheck failure leaves the record `unknown` with no
result and returns an error, never `completed`. Reconciliation on
connect/reconnect only reads `adapter.dispatch_status`; it commits a terminal
result only when the connector entry's dispatch id/fingerprint, the stored
record snapshot, config generation, runtime/connection sequence, online state,
exact current channel, host/binding identity and stored plus live grant scope
all still match, under `state`→`hosts`→`config`. Ambiguous in-flight entries
are never resent: Core never retries a dispatch after an ambiguous failure. A
stale authorized terminal update that loses a race against reconciliation
returns `CONFLICT` without mutating or saving an already terminal record; only
non-terminal records can be downgraded to `unknown` on authorization failure.
A connect attempt captures host/config generation/runtime sequence together
and commits the pinned epoch, durable save and runtime/channel install
atomically under `state`→`hosts`→`config`, so a config change, removal or
disconnect during launch cannot install a stale channel or persist the
launched epoch; automatic reconnect uses the same checked transition.

Post-await authorization: every channel call is bound to a captured config
generation, `connect_seq` and exact channel `Arc`; before using or exposing a
result the operation rechecks generation, grant expiry/revocation and the exact
still-current channel before parsing peer data, returning a response or
persisting cursor/seen/attachment state. A transport error marks the host
`reconnecting` only while that same binding/session is still current. Observe
attach/detail require the inspected candidate to be present by exact identity
in the latest inventory. Refreshing inventory marks observe attachments
`interrupted` (durably, with rollback on save failure) when their daemon or
container is no longer present. Detach is local-only and ambiguous matches
(without `daemon_id`) fail closed without mutating any record.

`GET /v1/remote-hosts/{host_id}/events` is finite scoped replay only (no live
follow in R8b):

- Streams are `host`, `runtime` or `adapter:<id>` (validated charset/length).
- Core supplies persisted cursor/epoch when omitted, validates them against
  the host's pinned connector epoch and rejects mismatches with `409
  CURSOR_GAP` before any remote call.
- Returned events are filtered to matching epoch, environment and stream;
  `host_id` is overwritten with Core's operator host id; previously delivered
  `event_id`s are skipped and newly delivered ids recorded (bounded 512).
- The new cursor/epoch and existing `event_cursors` registry entry
  (`r8b:<host_id>:<stream>`) are persisted only after a successful poll.
- Connector journal eviction/epoch change produces a typed `CURSOR_GAP`; the
  client must resync (refresh inventory/discovery), never continue with a
  hole. Events from unauthorized/strange scopes are not written to Core state.

## Rollback

Default-off: without `--r8b-config` no SSH is spawned and R8b routes are
denied. Reverting the grouped PR leaves registry/request_ledger/R7/R8a tables
untouched. `r8b-state.json` and remote journals are retained for audit unless
the owner explicitly removes them; no remote owned resources were created by
R8b. An already-dispatched task is not recalled by rollback (at-most-once: no
resend), and its journal remains.

## Not verified / limits

- Real OpenSSH transport, real remote host/account, real connector deployment
  and network loss/reconnect are **NOT VERIFIED / BLOCKED**. Real power-loss
  durability of commit markers is also **NOT VERIFIED**; only deterministic
  fault-injection and reopen tests ran.
- Real remote Docker/Podman inventory/inspect and remote engine adapters/Task
  E2E are **NOT VERIFIED / BLOCKED**; hermetic fake peers and fake executables
  are not production certification.
- Remote container mutation, remote owned sandbox, probe `exec`,
  Task-in-container, remote MCP provisioning, multi-user auth, public
  listener/relay and automatic discovery are **OUT OF SCOPE / NOT IMPLEMENTED**.
- Windows/macOS runs were **NOT RUN / BLOCKED** in this Linux/WSL2 environment.
  Rework verification was F:-only. F: drvfs reports `0777` for every file/dir
  and does not enforce executable/private mode bits, so tests that create
  0700 state dirs, 0600 config/identity files, executable-bit fixtures or
  daemon sockets fail closed on F:; those positive gates remain **BLOCKED /
  NOT VERIFIED** on a mode-enforcing filesystem. No checks were weakened and
  no C: build/test fallback was used.
