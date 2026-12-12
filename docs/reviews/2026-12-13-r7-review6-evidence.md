# R7 Backend API — review №6 closure evidence

## Scope

- PR #17 / Issue #16, branch `impl/r7-backend-api`; follow-up to review
  `pullrequestreview-6313075936`. Two checks in discovery only; all accepted
  components untouched.

## Changes

- After `start_adapter_from_manifest_path(...).await` and **before `detect`**,
  the exact binding/grant/generation snapshot is revalidated. A policy change
  during adapter start now aborts before `detect`, not after it.
- The final generation check moved **inside** the commit's config lock:
  `discovery_commit_valid` requires `config.generation == captured inventory
  generation` and every staged snapshot to be valid at commit time. The
  previous unlocked `policy_generation(self)` pre-check was removed, closing
  the check-then-write window. This also covers an **empty inventory**: with no
  bindings, a changed generation still rejects publication instead of writing
  and publishing an empty result built on a stale capture.
- Commit still holds registry → r7 → config locks, and expiry is evaluated at
  commit time.

## Regressions

- `commit_generation_check_applies_to_empty_inventory` (unit): unchanged
  generation accepts an empty commit; a later `set_r7_bindings` (generation
  bump) rejects it even with nothing staged.
- Existing review-5 regressions still cover replaced-binding denial, two
  installations in one environment, expiry/revoke during delayed discovery and
  delayed history revoke.

## Verification

Code SHA **`44ac66e`** (Windows gate `F:\_tmp\r7review6win-final.log`).

Commands were rerun with the exit status of the tool itself recorded (no pipe
into `grep`/`head`):

- `cargo test --workspace` on HEAD `bb056d2` (tree identical to code SHA
  `44ac66e`; later commits touch docs only) → **rc 0**, 286 passed, 0 failed,
  log `/tmp/r7test-head-bb056d2.log`. An earlier explicit run on the same source
  (`/tmp/r7review6a.log`) also returned rc 0 and 286/0.
- `cargo clippy --workspace --all-targets -- -D warnings` → **rc 0** (stderr
  `Finished dev profile`), captured in `/tmp/r7clippy6.log`, on the tree of
  `44ac66e` / HEAD `5462478`.
- `cargo fmt --all -- --check` → **rc 0** (`/tmp/r7fmt6.log`).
- Node adapters + scanner `node --test …`: **84/84**.
- `node daemon/test/catalog.mjs`: **8/8**.
- `node tools/scan-secrets.mjs --ocr`: no token matches, no key patterns.

Earlier reports of clippy/fmt came from a pipeline whose exit status belonged to
`grep`, so they were not authoritative; the rerun above replaces them.
- Windows `cargo test --workspace`: **230 passed, 0 failed**.
- Windows Node adapters: **81 passed, 0 failed, 2 skipped**.

## Limits (unchanged)

- Native live/write/model/cancel/approval/MCP **NOT VERIFIED**; controller
  **UNSUPPORTED**, Bridge **NOT_INSTALLED**; fixture approvals/questions in memory.
- Core↔echo is a bounded protocol fixture, not agent provisioning or full MCP
  certification.
- Registry writes are not a SQLite transaction; no rollback claim on arbitrary
  DB write failure.
- No native install/start/config/secret change, no paid request, no
  cleanup/delete, no merge, no R1–R6 work, no R8/R9.
