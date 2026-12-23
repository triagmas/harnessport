# R8a-runtime — T1/T2 evidence and closure #1

## Baseline, code SHA, decisions

- Baseline master: `bf993c5` (PR #19 squash `6da9341`).
- Follow-up branch: `impl/r8a-runtime` (PR #20, **not merged**). Previous T2
  head `7ee7bed` (initial code `99726b4`) **superseded** by closure #1.
- Closure #1 code SHA (final gates below):
  `0c9815c52962a0a0bd930d8f04137897b5917bcb` (`ec014a2` initial closure,
  `cc04d52` clippy fixes, `0c9815c` digest refactor/clippy final).
- Owner approvals: T1 environment provisioning and T2 (2026-12-23); closure #1
  review cycle (2026-12-23). Real Docker/Podman runs (T3–T5) remain **not
  authorized**; no package installed and no container/runtime mutation run.
- Docker decision: rootful `dockerd` inside the isolated disposable WSL2 distro
  `r8a-runtime` on F:, accepted for future testing (no third-party
  `docker-ce-rootless-extras` installed). `HARNESSPORT_DOCKER_SOCKET` remains a
  local endpoint override.
- Production real execution remains **default-deny**. `allow_real_execution:
  true` is always rejected with `NOT_VERIFIED`; production runtime
  certification is not implemented in this PR.

## T1 environment (created on F:)

- Dedicated WSL2 distro `r8a-runtime`: `F:\WSL\r8a-runtime\ext4.vhdx`
  (~2.2 GiB), Ubuntu 24.04 LTS, systemd PID1, cgroup2, user namespaces working.
- Rootfs: official Ubuntu cloud-image WSL rootfs
  `ubuntu-noble-wsl-amd64-wsl.rootfs.tar.gz`, sha256
  `8251e27ffff381a4af5f41dcb94d867de3e0d9774a9241908ab34555d99315ea` verified.
- apt packages: podman **4.9.3**, docker.io **29.1.3**, docker-compose-v2
  **2.40.3**, crun 1.14.1, runc, fuse-overlayfs 1.13, uidmap 4.13,
  slirp4netns 1.2.1. Docs consistently say Podman 4.9.3 (not ≥5), Docker 29.1.3.
- `docker.io` has no `dockerd-rootless.sh`; apt-started `docker.service`,
  `docker.socket`, `podman.socket`, `podman.service` were stopped and disabled;
  distro stopped; rootfs tarball removed (T1). No daemon is running.

## Closure #1 implementation (final state at `0c9815c`)

### P1-01 — certification boundary

- `load_r8a_config` rejects `allow_real_execution=true` with `NOT_VERIFIED`
  unconditionally (even with all test-mode fields); production default-deny is
  preserved and no production real executor can be constructed.
- Separate limited `runtime_test_mode` object (disposable T3–T5 tests through
  the shipped API, **NOT certification**): requires `environment_id`, `runtime`
  (`docker|podman`), effective local `endpoint`, `daemon_id`,
  `acknowledge_disposable_environment: true`, `acknowledge_not_certified: true`.
  It builds `CertifiedRuntimeExecutor` only in this mode; configs without it
  remain `ApprovalGatedExecutor`. Presence of daemon id/acks is test-fixture
  identity, not proof of capabilities/enforcement/certification.
- Docs and evidence label this mode `TEST MODE / NOT CERTIFICATION`.

### P1-02 — immutable runtime identity

- `OwnedSandbox` stores `execution_mode` (`plan_only` default / `runtime_test`)
  and `daemon_id`; both, plus environment/runtime/endpoint, are part of
  `plan_digest` (canonical length-delimited) and durable ownership.
- Create binds `runtime_test` + `daemon_id` only when config test mode matches
  `environment_id`, runtime and endpoint; otherwise record is `plan_only` with
  no daemon id. Same request key with differing identity returns `409`.
- `real_execution_gate` requires active test mode environment/runtime/endpoint/
  daemon matching stored ownership before claim and again before start after
  create; config changes between create and start are refused. Lifecycle
  stop/remove and create go through the same gate before each mutation.
- Legacy JSON without new fields deserializes as `plan_only` / `daemon_id:
  None` and cannot transition to real execution without a new plan and
  approval (new request key); tests cover legacy JSON, legacy record, and
  fresh plan under test mode.
- Proven pre-dispatch `NOT_VERIFIED` rolls ownership back to previous state
  without mutation (Planned/Running/Created as appropriate).
- Deterministic `ScriptedRunner` recorder tests (same endpoint):
  - create/start happy path A with commands `info, create, info, start`;
  - daemon A→B between create and start: 501, no `start` command, state
    `Created`, commands `info, create, info`;
  - daemon A→B before stop/remove: 501, zero `stop`/`rm` commands, previous
    state preserved, one `info` per refused approve;
  - operator config identity A→B: refused `501` before any runtime call;
  - legacy `plan_only` record refused `501` with zero calls, new plan runs.
- **Residual TOCTOU (documented):** identity check (`info --format {{.ID}}`) and
  the mutation are separate CLI calls on the same endpoint; a daemon swapped
  between them can receive the later call. There is no daemon-side fencing.
  Test mode is limited to the isolated disposable environment for this reason.

### P1-03 — executor validation

- `validate_certified_plan` runs before `verify_daemon` and before dispatch:
  exact executable (`docker` or `podman` as `argv[0]`, no shell/path), mandatory
  `-H <endpoint>` (Docker) / `--url <endpoint>` (Podman) prefix, action ↔
  subcommand mapping (`create`/`start`/`stop`/`rm`), `container_id` consistency
  for start/stop/remove (exactly 5 argv elements), create has no container id.
- Create argv before the image is parsed against the fixed allowlist
  (`--name`, `--label`, `--network none`, `--user`, `--cap-drop ALL`,
  `--security-opt no-new-privileges`, `--pids-limit`, `--cpus`, `--memory`,
  `--tmpfs`, `--pull never`, `--read-only`, `--mount`); any unknown/conflicting
  global selector before the image (`-H`, `--host`, `--context`, `--url`,
  `--connection`, etc.) is rejected; image must be pinned `@sha256:<64 hex>`.
  Workload arguments after the pinned image are not runtime globals and are
  accepted (tested with `-H`, `--context` workload args).
- Negative recorder/unit tests assert `NOT_VERIFIED` and exactly zero new
  runtime calls for wrong executable, wrong flag, wrong subcommand, selector
  before image, duplicate endpoint selector, unpinned image, create with id,
  container id mismatch, extra argument, unsupported Probe action.

### P2 — hermeticity and endpoint/mount hardening

- Removed the `unsafe` env mutation test (`set_var`/`remove_var`); endpoint
  override tested via pure `docker_endpoint_from_value` /
  `podman_endpoint_from_value` helpers without touching process env.
- One strict canonical endpoint validator `validate_local_endpoint` used by
  Docker/Podman wrappers, config loader, provider, binder
  (`validate_docker_endpoint`/`validate_podman_socket`) and executor: absolute
  unix path only (no empty/`.`/`..` components, backslash, control, whitespace;
  ≤256 chars) or canonical Docker `npipe:////./pipe/<safe>`; remote/invalid env
  fails closed (`Unsupported`).
- Profile validation takes runtime sockets explicitly
  (`validate_with_runtime_sockets`); config loader passes standard sockets +
  effective env endpoints, and `R8aConfig` stores them for create/approve
  revalidation. Mounts whose source is a runtime socket, socket/FIFO/device,
  canonical/symlink alias resolving to it, or a directory that contains it
  (including `/run/user/<uid>/…` defaults) are rejected `403` with tests using
  a Unix socket, parent directory, symlink alias and intermediate symlink.
- JSON config examples in `docs/R8A_CONTAINERS.md` are valid JSON and split
  into production default-deny vs limited disposable test mode; Podman version
  aligned to 4.9.3.

## Closure matrix

| Finding | Status | Fix / evidence |
|---|---|---|
| P1-01 certification boundary | **fixed** | production `allow_real_execution=true` always `NOT_VERIFIED`; separate env/runtime/endpoint/daemon-scoped `runtime_test_mode` with 2 acks, labeled NOT certification; daemon tests + docs/evidence |
| P1-02 immutable runtime identity | **fixed** | `execution_mode`/`daemon_id` in ownership+digest; environment/runtime/endpoint/daemon/mode gate before claim/start/stop/remove; legacy load `plan_only`/None rejected until new plan; deterministic A→B recorder tests; rollback on pre-dispatch `NOT_VERIFIED`; residual TOCTOU documented |
| P1-03 executor validation | **fixed** | exact executable, mandatory endpoint prefix, action/subcommand, container id, strict pre-image flag allowlist, no conflicting selectors, pinned image; workload args after image allowed; zero-call negative tests |
| P2 hermeticity | **fixed** | removed unsafe env mutation; strict unified endpoint validation; env/standard runtime sockets + canonical aliases rejected for bind mounts; docs JSON/versions/test-vs-cert split |
| Docs/evidence | **fixed** | valid JSON examples (validated blocks), Podman 4.9.3 alignment, test mode vs production certification, OCR attribution below, new gate runs at exact SHA |

## Gates

Environment: Linux WSL2 (F:-only worktree), rustc 1.100.1
(`20ddd0171`, 2026-11-25), cargo 1.100.1, Node v22.23.5.

Intermediate run at `ec014a2`: `cargo test --workspace` rc 0 (331 passed,
0 failed); `cargo fmt --all -- --check` rc 0; `cargo clippy --workspace
--all-targets -- -D warnings` **rc 101** (4 `cloned_ref_to_slice_refs` in new
socket tests) — fixed in `cc04d52`, then `too_many_arguments` on digest helper
rc 101 — fixed by `PlanIdentity` refactor in `0c9815c`.

Final run on code SHA `0c9815c52962a0a0bd930d8f04137897b5917bcb`:

| Command | Exit code | Result |
|---|---|---|
| `cargo test --workspace` | **0** | **331 passed, 0 failed, 0 ignored** |
| `cargo clippy --workspace --all-targets -- -D warnings` | **0** | clean |
| `cargo fmt --all -- --check` | **0** | clean |
| Node harness tests (`node --test adapters/codex/test/*.test.mjs adapters/opencode/test/*.test.mjs adapters/pi/test/*.test.mjs adapters/dsh/test/*.test.mjs tools/scan-secrets.test.mjs`) | **0** | **84 passed, 0 failed** |
| `node daemon/test/catalog.mjs` | **0** | `CATALOG OK (8/8)` |

- **OCR attribution:** the earlier OCR rc 0 / no-match run belonged to the
  `git archive` of master `bf993c5` (docs/tree state), **not** to the T2 code
  `99726b4` or closure #1 `0c9815c`. A separate code-archive OCR at `0c9815c`
  was not run (closure changes are Rust/JSON/Markdown; evidence tree contains
  the existing review PNG assets). The repository pre-push hook ran OCR on the
  branch archive during the closure evidence push: 3835 objects, 11 PNG
  (OCR 11), no token/pattern matches, rc 0 (hook log). That is branch-tree OCR
  at the evidence commit, not a per-commit code gate and not native runtime
  evidence. The main-checkout archive OCR remains rc 2 because of the
  pre-existing nested worktrees' `target/` >8 MiB (not deleted).
- **Windows gate:** NOT RUN — wrapper requires `powershell.exe` on C:, still
  under the owner's F:-only restriction; status **BLOCKED / NOT VERIFIED**.
- **Real Docker/Podman A/B/C:** NOT RUN — **BLOCKED / NOT VERIFIED**; T3–T5
  need separate owner approval. T2/closure evidence is fixture/unit/integration
  level only, not native PASS. Issue #18 remains OPEN.

## Rollback

- Revert commits `ec014a2`, `cc04d52`, `0c9815c` and this evidence commit on
  `impl/r8a-runtime` (no force-push). No containers/images/volumes created; no
  daemon started; `r8a-runtime` distro remains stopped on F:; nothing deleted
  on F: or C: except temporary test logs under WSL `/tmp` (tmpfs) owned by this
  run.
