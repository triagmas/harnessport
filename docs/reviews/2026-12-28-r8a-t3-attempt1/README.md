# Preserved evidence — R8a T3 Docker attempt 1 (2026-12-24)

Source directory on F: (retained): `/mnt/f/_tmp/r8a-t3-docker-2026-12-24-01/`.
Copied here verbatim on 2026-12-28 as T3a preparation evidence. The 8,593,376-byte
`harnessportd` binary is NOT duplicated in git; it remains preserved at the source
directory and in the existing detached build worktree
`.dsh-worktrees/worktree/impl/r8a-t3-build-2e04a62/target/release/harnessportd`
(SHA-256 `40c53b8faaa3e882ecf5918bc3ff96a0ef7e903e317bbbc2f482ad792fc30cff`).

## Outcome

- T3 result: **FAIL / BLOCKED at mandatory pre-dockerd isolation preflight**.
- `docker.service` / `docker.socket`, `dockerd`, image pull, `harnessportd`,
  any HTTP/API call, sandbox create/start/verify/stop/remove: **NOT RUN**.
- Rollback: no test resources existed; targeted `wsl --terminate r8a-runtime`
  returned 0; `r8a-runtime` returned to Stopped; VHDX size unchanged
  `2,327,838,720` bytes before/after; F: free after rollback `41,976,524,800`
  bytes. Issue #18 remained OPEN.

## First failed preflight checks (from result-summary and preflight logs)

- 9p drvfs automount active: `/mnt/c /mnt/d /mnt/e /mnt/f /mnt/g /mnt/h /mnt/i`
  and `/mnt/wslg` present.
- WSL interop active: `/proc/sys/fs/binfmt_misc/WSLInterop` present; `/run/WSL`
  had interop sockets.
- `/etc/wsl.conf` contained only `[boot] systemd=true` (no automount/fstab/
  interop disable).
- Baseline containerd was active/enabled and `/var/lib/docker` pre-existed
  (Dec 23, engine-id/buildkit dirs; containers empty). This baseline was not
  handled by the original preflight, which expected a clean runtime baseline.

## Disk-budget audit gap (accepted correction)

The release build was run as a single command without a concurrent external
watchdog. `df -B1 /mnt/f` was sampled only before build
(`42,116,546,560` free) and after build/termination (`41,876,582,240` after build;
`41,976,524,800` after rollback). Final retained artifacts were measured:
build worktree `238,025,662` + LOG_DIR `8,632,730` = `246,658,392` bytes.
This proves final size only, **not** a continuously held 4 GiB free floor or
peak artifact bound. No periodic free-space/VHDX sampling or automatic
kill-on-budget-breach occurred. T3 rerun precondition: external F:-only
watchdog for every bounded stage, with fail-closed stop + rollback evidence.

## Files (sha256 in `SHA256SUMS`)

| File | Role |
|---|---|
| `baseline.txt` | start UTC, main HEAD/status/worktrees/stash, F: free, uname, toolchains |
| `binary-sha.txt` | built binary SHA-256 |
| `build-meta.txt` | build rc=0, worktree/binary size, F: after-build df |
| `build-release.log` | offline locked release build log (47.64 s) |
| `worktree-add.log` | detached build worktree creation |
| `preflight-failure-evidence.log` | host/inside first failure summary excerpts |
| `preflight-inside.log` | full read-only inside-distro preflight snapshot |
| `result-summary.txt` | T3 outcome, first failed checks, disk-budget audit correction |
| `rollback.log` | rollback timestamps/rc; includes a UTF-16 fragment from wsl.exe output (raw bytes preserved) |
| `wsl-list-before.txt`, `wsl-list-after.txt` | distro state before/after (r8a-runtime Stopped) |
| `wsl-list-before.raw`, `wsl-list-after.raw` | raw wide/CRLF output preserved verbatim |

No tokens, API auth headers, credentials or raw container inspect env appear in
these logs. No pre-existing data was deleted; source directory remains intact.
