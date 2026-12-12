# R7 Backend API — review №5 closure evidence

## Scope

- PR #17 / Issue #16, branch `impl/r7-backend-api`; review
  `pullrequestreview-6313075936` over `a964640..ff3096f`.
- Only the discovery binding selector and its regressions changed. Accepted
  snapshot/send/history/attach/provision paths, P1-02, P2 and all earlier
  components are untouched.

## P1 — exact discovery binding

- New `binding_snapshot(state, binding, permission)` selects, under a single R7
  config lock, the binding that exactly matches environment + installation +
  engine + manifest (`same_binding`) and only then reads the covering
  environment-scoped `session.read` grant and the policy generation. An
  environment-wide grant is an authorization scope; it never identifies or
  substitutes the installation. The first binding of an environment is no
  longer used.
- `discover_r7` captures the binding/environment inventory together with the
  policy generation. Before each adapter launch it rechecks the current
  generation against that inventory and revalidates the exact binding/grant
  snapshot; a replaced or removed binding is rejected before spawn. After the
  adapter starts, the snapshot is rechecked before `detect`, then existing
  post-detect/post-list/post-shutdown checks run unchanged.
- `snapshot.binding` is now the binding used for adapter spawn, the returned
  session identity check, staging and the published `DiscoveredEngine`, so
  two installations in one environment can no longer be mislabelled as the
  first one.
- The final generation check before publishing also covers an empty inventory.

## Regressions

- `r7_discovery_two_installations_in_one_environment_are_distinct`: two
  bindings (inst-a/`ses-a`, inst-b/`ses-b`) in `env-r7`, env-scoped
  `session.read`; discovery publishes two distinct engine entries with matching
  installation ids and session ids, and the Registry stores both sessions. This
  fails on the previous selector because both entries would carry `inst-a`.
- `r7_discovery_replaced_binding_is_rejected_without_publication`: the binding
  list is replaced 250 ms into a delayed discovery; discovery fails with
  `PERMISSION_REQUIRED`, the Registry has no sessions and `/v1/engines` is empty.
- Unit tests on the selector: `exact_snapshot_rejects_replaced_binding_before_spawn`
  (stale binding yields no snapshot and fails validity) and
  `environment_grant_does_not_substitute_installation_identity` (snapshot for
  the second installation keeps that installation, not the first).
- Fixture gained `R7_FIXTURE_INSTALLATION` / `R7_FIXTURE_SESSION` so each
  installation returns its own identity (fixture-only; native integration
  unchanged).

## Verification

Code SHA **`a910f43`** (Windows gate `F:\_tmp\r7review5win-final2.log`).

- Linux `cargo test --workspace`: **285 passed, 0 failed**.
- Linux clippy `-D warnings`, fmt check: 0.
- Linux Node adapters + scanner: **84/84**; catalog **8/8**; OCR clean.
- Windows `cargo test --workspace`: **229 passed, 0 failed**.
- Windows Node adapters: **81 passed, 0 failed, 2 skipped**.

## Limits (unchanged)

- Native live/write/model/cancel/approval/MCP remain **NOT VERIFIED**;
  controller **UNSUPPORTED**, Bridge **NOT_INSTALLED**; fixture approvals and
  questions stay in memory.
- Core↔echo remains a bounded protocol fixture, not agent provisioning or full
  MCP certification.
- Registry writes are not a SQLite transaction; no rollback claim on arbitrary
  DB write failure.
- No native install/start/config/secret change, no paid request, no
  cleanup/delete, no merge, no R1–R6 work, no R8/R9.
