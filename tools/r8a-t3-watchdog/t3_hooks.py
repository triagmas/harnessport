#!/usr/bin/env python3
"""F:-only stop/rollback hooks for the R8a T3 supervisor/watchdog (dry-run/mocks).

The hooks are shell-free and path-confined to --f-root.  They never call
WSL/Docker/Podman themselves; environment actions are supplied as bounded argv
arrays in a run-owned JSON config (future T3 approval only; synthetic tests use
mock argv helpers under /mnt/f/_tmp).

Contract:
- ``stop`` performs only ownership-verified freeze/stop API mutations and
  stops locally owned workload processes.  It never deletes containers/images
  or daemons.  Empty stop/owned lists never confirm a stop by themselves:
  stop must either execute a real stop action or explicitly verify the owned
  container state as removed/never_created.
- ``rollback`` runs strictly in order: preserve evidence, verify exact
  ownership/stop confirmation, clean owned container/image while daemon is
  alive, stop test-owned daemon stages in listed order (harnessportd, dockerd,
  containerd), run the built-in fixed symlink/mount-safe cleanup for the exact three
  test-owned paths (O_NOFOLLOW/lstat, mountinfo and fd mount-id refusal), then
  terminate the daemon/distro last.  Path cleanup never executes external argv.  If stop/ownership is uncertain, destructive cleanup
  is skipped (fail closed), later non-destructive stop/terminate steps still
  run, residuals are reported and exit is nonzero.  Destructive rollback
  requires non-empty preserve commands, never accepts
  ``require_stop_confirmation:false`` as a bypass, and before any cleanup argv
  validates each daemon stage's argv and confirms its ownership (validated
  owned processes or a successful ``verify_ownership_command`` result); empty,
  invalid (``commands:[[]]``) or unverified stages block all cleanup.
- Local process ownership requires PID + /proc starttime + run marker in
  cmdline (and optional unit/scope cgroup substring).  Baseline processes
  without the run marker are never signalled.
"""

from __future__ import annotations

import argparse
import datetime as _dt
import fcntl
import json
import os
import posixpath
import re
import stat
import sys
import time
from pathlib import Path
from typing import Any, Optional

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))
import f_only_watchdog as fw  # noqa: E402

MAX_JSON_BYTES = 256 * 1024
STAGE_NAME_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$")
SAFE_KIND_RE = re.compile(r"[^A-Za-z0-9._-]")
FULL_CONTAINER_ID_RE = re.compile(r"^[0-9a-f]{64}$")
FULL_IMAGE_ID_RE = re.compile(r"^sha256:[0-9a-f]{64}$")
DAEMON_ID_RE = re.compile(r"^[A-Za-z0-9:._-]{8,128}$")


class HookError(Exception):
    pass


def utc_now() -> str:
    return _dt.datetime.now(_dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%fZ")


def resolve_under_f(root: Path, raw: str, label: str, *, must_exist: bool = False, want_dir: bool = False) -> Path:
    if not raw or not isinstance(raw, str):
        raise HookError(f"{label} is empty/non-string")
    p = Path(raw)
    if not p.is_absolute():
        raise HookError(f"{label} must be absolute: {raw}")
    try:
        resolved = p.resolve(strict=False) if not must_exist else p.resolve(strict=True)
    except OSError as exc:
        raise HookError(f"{label} cannot be resolved: {raw}: {exc}") from exc
    try:
        common = os.path.commonpath([str(root), str(resolved)])
    except ValueError as exc:
        raise HookError(f"{label} is outside F root: {raw}") from exc
    if common != str(root):
        raise HookError(f"{label} escapes F root: {raw} -> {resolved}")
    if must_exist and not resolved.exists():
        raise HookError(f"{label} does not exist: {resolved}")
    if want_dir and must_exist and not resolved.is_dir():
        raise HookError(f"{label} must be a directory: {resolved}")
    return resolved


def read_json_file(path: Path, label: str) -> Any:
    st = os.lstat(path)
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        raise HookError(f"{label} must be a regular non-symlink file: {path}")
    if int(st.st_size) > MAX_JSON_BYTES:
        raise HookError(f"{label} exceeds {MAX_JSON_BYTES} bytes: {path}")
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except Exception as exc:
        raise HookError(f"{label} parse failed: {type(exc).__name__}: {exc}") from exc


def load_config(config_path: Path, f_root: Path) -> dict[str, Any]:
    cfg_path = resolve_under_f(f_root, str(config_path), "config", must_exist=True)
    cfg = read_json_file(cfg_path, "config")
    if not isinstance(cfg, dict) or cfg.get("schema") != "r8a-t3-hooks/v1":
        raise HookError("config schema must be r8a-t3-hooks/v1")
    if not isinstance(cfg.get("run_id"), str) or not cfg["run_id"]:
        raise HookError("config.run_id must be non-empty string")
    if not isinstance(cfg.get("run_marker"), str) or not cfg["run_marker"]:
        raise HookError("config.run_marker must be non-empty string")
    run_dir = resolve_under_f(f_root, str(cfg.get("run_dir", "")), "run_dir", must_exist=True, want_dir=True)
    cfg["_run_dir"] = run_dir
    return cfg


def validate_cmd_list(value: Any, label: str) -> list[list[str]]:
    if value is None:
        return []
    if not isinstance(value, list):
        raise HookError(f"{label} must be a list of argv arrays")
    out: list[list[str]] = []
    for idx, item in enumerate(value):
        if not isinstance(item, list) or not item or not all(isinstance(x, str) and x != "" for x in item):
            raise HookError(f"{label}[{idx}] must be a non-empty argv array of non-empty strings")
        out.append(item)
    return out


def sanitize_kind(name: str) -> str:
    cleaned = SAFE_KIND_RE.sub("-", name)[:80]
    return cleaned or "action"


def run_action(name: str, argv: list[str], timeout_ms: int, log_dir: Path, cwd: Path) -> dict[str, Any]:
    log_dir.mkdir(parents=True, exist_ok=True)
    kind = sanitize_kind(name)
    result = fw.run_hook(kind, argv, timeout_ms, log_dir, cwd)
    result["name"] = name
    return result


def read_proc_cmdline(pid: int) -> Optional[list[str]]:
    try:
        raw = Path(f"/proc/{pid}/cmdline").read_bytes()
    except OSError:
        return None
    if not raw:
        return None
    parts = raw.split(b"\0")
    if parts and parts[-1] == b"":
        parts = parts[:-1]
    try:
        return [p.decode("utf-8", errors="replace") for p in parts]
    except Exception:
        return None


def read_proc_cgroup(pid: int) -> str:
    try:
        return Path(f"/proc/{pid}/cgroup").read_text(encoding="utf-8")
    except OSError as exc:
        raise HookError(f"cannot read /proc/{pid}/cgroup: {exc}") from exc


def validate_owned_processes(records: Any, run_marker: str, label: str) -> tuple[list[tuple[int, int]], list[str]]:
    errors: list[str] = []
    owned: list[tuple[int, int]] = []
    if records is None:
        return owned, errors
    if not isinstance(records, list):
        return owned, [f"{label}: must be a list"]
    for idx, rec in enumerate(records):
        where = f"{label}[{idx}]"
        if not isinstance(rec, dict):
            errors.append(f"{where}: not an object")
            continue
        try:
            pid = int(rec["pid"])
            starttime = int(rec["starttime"])
        except Exception:
            errors.append(f"{where}: pid/starttime must be integers")
            continue
        if pid <= 1 or pid == os.getpid():
            errors.append(f"{where}: invalid pid {pid}")
            continue
        contains = rec.get("cmdline_contains")
        if not isinstance(contains, list) or not contains or not all(isinstance(x, str) and x for x in contains):
            errors.append(f"{where}: cmdline_contains must be non-empty strings")
            continue
        if run_marker not in contains:
            errors.append(f"{where}: run_marker missing from cmdline_contains")
            continue
        info = fw._proc_stat(pid)
        if info is None:
            errors.append(f"{where}: pid {pid} not alive/no stat")
            continue
        state, _ppid, _pgrp, actual_start = info
        if state == "Z":
            errors.append(f"{where}: pid {pid} is zombie")
            continue
        if actual_start != starttime:
            errors.append(f"{where}: starttime mismatch pid={pid} expected={starttime} actual={actual_start}")
            continue
        cmdline = read_proc_cmdline(pid)
        if cmdline is None:
            errors.append(f"{where}: cannot read cmdline pid={pid}")
            continue
        joined = "\0".join(cmdline)
        missing = [token for token in contains if token not in joined]
        if missing:
            errors.append(f"{where}: cmdline missing tokens {missing!r} pid={pid}")
            continue
        cgroup_need = rec.get("scope") or rec.get("unit")
        if cgroup_need is not None:
            if not isinstance(cgroup_need, str) or not cgroup_need:
                errors.append(f"{where}: scope/unit must be non-empty string")
                continue
            cg = read_proc_cgroup(pid)
            if cgroup_need not in cg:
                errors.append(f"{where}: cgroup does not contain {cgroup_need!r} pid={pid}")
                continue
        owned.append((pid, starttime))
    return owned, errors


TEST_PATH_CLEANUP_EXACT_PATHS = (
    "/var/lib/harnessport/t3",
    "/var/lib/harnessport/t3-workspace",
    "/run/harnessport-t3",
)


def _same_or_under_path(path: str, root: str) -> bool:
    return path == root or path.startswith(root + "/")


def validate_test_path_cleanup_config(spec: Any, f_root: Path) -> dict[str, Any]:
    """Validate the structured fixed test-path cleanup operation.

    No external argv is accepted for path deletion.  The operation removes only
    the exact approved test-owned paths for the current run from ``root``:
    ``/`` in the real guest context, or an existing F: sandbox directory for
    synthetic/mock tests (never another host path).
    """
    if not isinstance(spec, dict):
        raise HookError("rollback.test_path_cleanup must be an object")
    extra = set(spec) - {"root", "paths"}
    if extra:
        raise HookError(f"rollback.test_path_cleanup has unsupported keys: {sorted(extra)}")
    root = spec.get("root")
    if not isinstance(root, str) or not root or not root.startswith("/"):
        raise HookError("rollback.test_path_cleanup.root must be an absolute path")
    if ".." in root.split("/") or any(ch in root for ch in "*?[]{}"):
        raise HookError("rollback.test_path_cleanup.root must be canonical without wildcards/traversal")
    root_norm = posixpath.normpath(root)
    if root_norm != root:
        raise HookError("rollback.test_path_cleanup.root must be canonical")
    root_path = Path(root_norm)
    try:
        root_st = os.lstat(root_path)
    except OSError as exc:
        raise HookError(f"rollback.test_path_cleanup.root not accessible: {exc}") from exc
    if stat.S_ISLNK(root_st.st_mode) or not stat.S_ISDIR(root_st.st_mode):
        raise HookError("rollback.test_path_cleanup.root must be a real non-symlink directory")
    if root_norm != "/":
        f_real = Path(os.path.realpath(f_root))
        root_real = Path(os.path.realpath(root_path))
        try:
            root_real.relative_to(f_real)
        except ValueError as exc:
            raise HookError("non-root rollback.test_path_cleanup.root must be under --f-root (synthetic/mock mode only)") from exc
    paths = spec.get("paths")
    if not isinstance(paths, list) or not paths or not all(isinstance(x, str) and x for x in paths):
        raise HookError("rollback.test_path_cleanup.paths must be a non-empty string list")
    if len(paths) != len(set(paths)):
        raise HookError("rollback.test_path_cleanup.paths must not contain duplicates")
    if set(paths) != set(TEST_PATH_CLEANUP_EXACT_PATHS):
        raise HookError(
            "rollback.test_path_cleanup.paths must equal the exact approved current-run set: "
            + ", ".join(TEST_PATH_CLEANUP_EXACT_PATHS)
        )
    return {"root": root_path, "paths": list(TEST_PATH_CLEANUP_EXACT_PATHS)}


_MOUNTINFO_ESCAPES = {"040": " ", "011": "\t", "012": "\n", "134": "\\"}


def _unescape_mountinfo_field(field: str) -> str:
    out: list[str] = []
    i = 0
    while i < len(field):
        ch = field[i]
        if ch != "\\":
            out.append(ch)
            i += 1
            continue
        key = field[i + 1:i + 4]
        if len(key) != 3 or key not in _MOUNTINFO_ESCAPES:
            raise HookError(f"mountinfo_invalid_escape:{field!r}")
        out.append(_MOUNTINFO_ESCAPES[key])
        i += 4
    decoded = "".join(out)
    if "\x00" in decoded:
        raise HookError("mountinfo_nul_byte")
    return decoded


def read_mountpoints(mountinfo_path: Path = Path("/proc/self/mountinfo")) -> list[str]:
    try:
        text = Path(mountinfo_path).read_text(encoding="utf-8")
    except OSError as exc:
        raise HookError(f"mountinfo_unavailable:{exc}") from exc
    mountpoints: list[str] = []
    for line in text.splitlines():
        if "\x00" in line:
            raise HookError("mountinfo_nul_byte")
        if not line.strip():
            raise HookError("mountinfo_malformed:blank_line")
        parts = line.split()
        # Mandatory fields: mount ID, parent ID, major:minor, root, mount point,
        # mount options, optional fields..., "-", fstype, source, super options.
        if len(parts) < 10:
            raise HookError(f"mountinfo_malformed:too_few_fields:{len(parts)}")
        try:
            mount_id = int(parts[0])
            parent_id = int(parts[1])
            major_s, minor_s = parts[2].split(":")
            major = int(major_s)
            minor = int(minor_s)
        except (ValueError, TypeError) as exc:
            raise HookError("mountinfo_malformed:invalid_ids") from exc
        if mount_id < 0 or parent_id < 0 or major < 0 or minor < 0:
            raise HookError("mountinfo_malformed:negative_id")
        if "-" not in parts[6:]:
            raise HookError("mountinfo_malformed:missing_separator")
        sep_idx = parts.index("-", 6)
        if sep_idx < 6:
            raise HookError("mountinfo_malformed:bad_separator")
        after = parts[sep_idx + 1:]
        if len(after) != 3 or any(not x for x in after):
            raise HookError("mountinfo_malformed:bad_post_separator_fields")
        if any(x == "-" for x in parts[sep_idx + 1:]):
            raise HookError("mountinfo_malformed:extra_separator")
        root_field = _unescape_mountinfo_field(parts[3])
        mountpoint = _unescape_mountinfo_field(parts[4])
        if not root_field.startswith("/") or not mountpoint.startswith("/"):
            raise HookError("mountinfo_malformed:non_absolute_path")
        mountpoints.append(posixpath.normpath(mountpoint))
    if not mountpoints:
        raise HookError("mountinfo_empty")
    return mountpoints


def find_mount_crossings(root: Path, mountpoints: list[str]) -> list[str]:
    root_norm = posixpath.normpath(str(root))
    targets = [posixpath.normpath(posixpath.join(root_norm, rel.lstrip("/"))) for rel in TEST_PATH_CLEANUP_EXACT_PATHS]
    crossings: set[str] = set()
    for mp in mountpoints:
        mp_norm = posixpath.normpath(mp)
        for target in targets:
            if _same_or_under_path(mp_norm, target):
                crossings.add(mp_norm)
                break
    return sorted(crossings)


def _fd_mount_id(fd: int) -> int:
    try:
        text = Path(f"/proc/self/fdinfo/{fd}").read_text(encoding="utf-8")
    except OSError as exc:
        raise HookError(f"fdinfo_unavailable:{exc}") from exc
    match = re.search(r"(?m)^mnt_id:\s*(\d+)\s*$", text)
    if not match:
        raise HookError("mount_id_unavailable")
    return int(match.group(1))


def _open_dir_nofollow(name: str, *, dir_fd: Optional[int] = None) -> int:
    flags = os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW
    if dir_fd is None:
        return os.open(name, flags)
    return os.open(name, flags, dir_fd=dir_fd)


def _open_parent_nofollow(root: Path, parts: list[str], mount_id: int) -> Optional[int]:
    try:
        fd = _open_dir_nofollow(str(root))
    except FileNotFoundError:
        return None
    except OSError as exc:
        raise HookError(f"path_cleanup_root_open_failed:{exc}") from exc
    try:
        if _fd_mount_id(fd) != mount_id:
            raise HookError("mount_crossing_refused:root")
        for comp in parts:
            if not comp or comp == "." or comp == "..":
                raise HookError(f"invalid path component: {comp!r}")
            try:
                nxt = _open_dir_nofollow(comp, dir_fd=fd)
            except FileNotFoundError:
                return None
            except OSError as exc:
                raise HookError(f"path_cleanup_parent_refused:{comp}:{exc}") from exc
            try:
                if _fd_mount_id(nxt) != mount_id:
                    raise HookError(f"mount_crossing_refused:{comp}")
            except Exception:
                os.close(nxt)
                raise
            os.close(fd)
            fd = nxt
        return fd
    except Exception:
        try:
            os.close(fd)
        except OSError:
            pass
        raise


def _remove_entry_nofollow(parent_fd: int, name: str, rel: str, mount_id: int) -> bool:
    try:
        st = os.lstat(name, dir_fd=parent_fd)
    except FileNotFoundError:
        return False
    mode = st.st_mode
    if stat.S_ISLNK(mode):
        raise HookError(f"symlink_refused:{rel}")
    if stat.S_ISDIR(mode):
        try:
            child_fd = _open_dir_nofollow(name, dir_fd=parent_fd)
        except OSError as exc:
            raise HookError(f"directory_open_refused:{rel}:{exc}") from exc
        try:
            if _fd_mount_id(child_fd) != mount_id:
                raise HookError(f"mount_crossing_refused:{rel}")
            names = sorted(os.listdir(child_fd))
            for child in names:
                _remove_entry_nofollow(child_fd, child, f"{rel}/{child}", mount_id)
        finally:
            os.close(child_fd)
        os.rmdir(name, dir_fd=parent_fd)
        return True
    if stat.S_ISREG(mode) or stat.S_ISFIFO(mode) or stat.S_ISSOCK(mode):
        os.unlink(name, dir_fd=parent_fd)
        return True
    raise HookError(f"unsupported_file_type:{rel}")



def cleanup_exact_test_paths(
    root: Path,
    paths: list[str],
    *,
    mountinfo_path: Path = Path("/proc/self/mountinfo"),
) -> dict[str, Any]:
    """Fixed symlink/mount-safe removal of the exact approved test-owned paths.

    Before deleting anything, `/proc/self/mountinfo` is fully validated
    (required fields, numeric IDs, absolute root/mountpoint, options,
    ``-`` separator, exactly three post-separator fields, octal escapes) and
    the whole operation is refused if any mount point is at or beneath any
    target, or if mountinfo is unavailable/malformed/truncated.
    During traversal every opened directory's fdinfo mount id must equal the
    root mount id (defence in depth against a mount crossing/race), every
    component is opened with O_NOFOLLOW, every entry is lstat-checked and any
    symlink anywhere under a target raises symlink_refused without traversing
    or deleting its target.  Only the three exact paths are accepted; no
    external command is executed.
    """
    report: dict[str, Any] = {
        "root": str(root), "paths": [], "removed": [], "absent": [], "errors": [],
        "mount_crossings": [],
    }
    if set(paths) != set(TEST_PATH_CLEANUP_EXACT_PATHS) or len(paths) != len(TEST_PATH_CLEANUP_EXACT_PATHS):
        report["errors"].append("fixed cleanup requires exactly the approved test-owned paths")
        report["success"] = False
        return report
    try:
        mountpoints = read_mountpoints(mountinfo_path)
        crossings = find_mount_crossings(root, mountpoints)
    except Exception as exc:
        report["errors"].append(f"{type(exc).__name__}: {exc}")
        report["success"] = False
        return report
    if crossings:
        report["mount_crossings"] = crossings
        report["errors"].extend(f"mount_refused:{mp}" for mp in crossings)
        report["success"] = False
        return report
    try:
        root_fd = _open_dir_nofollow(str(root))
    except OSError as exc:
        report["errors"].append(f"path_cleanup_root_open_failed:{exc}")
        report["success"] = False
        return report
    try:
        root_mount_id = _fd_mount_id(root_fd)
    except Exception as exc:
        report["errors"].append(f"{type(exc).__name__}: {exc}")
        report["success"] = False
        return report
    finally:
        os.close(root_fd)
    for path in TEST_PATH_CLEANUP_EXACT_PATHS:
        parts = [x for x in path.split("/") if x]
        rec: dict[str, Any] = {"path": path, "success": False, "state": None}
        try:
            parent_fd = _open_parent_nofollow(root, parts[:-1], root_mount_id)
            if parent_fd is None:
                rec["success"] = True
                rec["state"] = "absent"
                report["absent"].append(path)
                report["paths"].append(rec)
                continue
            try:
                removed = _remove_entry_nofollow(parent_fd, parts[-1], path, root_mount_id)
            finally:
                os.close(parent_fd)
            rec["success"] = True
            rec["state"] = "removed" if removed else "absent"
            (report["removed"] if removed else report["absent"]).append(path)
        except Exception as exc:
            rec["state"] = "failed"
            rec["error"] = f"{type(exc).__name__}: {exc}"
            report["errors"].append(f"{path}:{rec['error']}")
        report["paths"].append(rec)
    report["success"] = not report["errors"]
    return report


def validate_container_ownership(cfg: dict[str, Any], f_root: Path, run_dir: Path, phase: str, log_dir: Path) -> dict[str, Any]:
    """Validate pinned daemon ID/endpoint, full container/image IDs and exact
    labels via manifest and read-only verification JSON.

    Observed output must explicitly state container_state one of
    present/removed/never_created.  removed/never_created is a verified state
    (not ambiguity) and allows rollback to proceed without repeating delete.
    """
    result: dict[str, Any] = {"verified": False, "reason": None, "expected": None, "observed": None, "verify_result": None}
    ownership = cfg.get("ownership")
    if not isinstance(ownership, dict):
        result["reason"] = "ownership_section_missing"
        return result
    try:
        manifest_path = resolve_under_f(f_root, str(ownership.get("manifest_path", "")), "ownership.manifest_path", must_exist=True)
        manifest = read_json_file(manifest_path, "ownership manifest")
    except HookError as exc:
        result["reason"] = f"manifest_error: {exc}"
        return result
    try:
        if not isinstance(manifest, dict) or manifest.get("schema") != "r8a-t3-ownership/v2":
            raise HookError("ownership manifest schema must be r8a-t3-ownership/v2")
        if manifest.get("run_id") != cfg["run_id"]:
            raise HookError("ownership manifest run_id mismatch")
        daemon = manifest.get("daemon")
        if not isinstance(daemon, dict):
            raise HookError("ownership manifest daemon missing")
        did = daemon.get("id")
        endpoint = daemon.get("endpoint")
        if not isinstance(did, str) or not DAEMON_ID_RE.match(did):
            raise HookError("ownership manifest daemon.id must be full pinned non-empty id (8..128 chars)")
        if not isinstance(endpoint, str) or not endpoint.startswith("unix:///") or len(endpoint) > 200 or any(ch.isspace() for ch in endpoint):
            raise HookError("ownership manifest daemon.endpoint must be pinned unix:/// absolute endpoint")
        endpoint_path = endpoint[len("unix://"):]
        if endpoint_path == "/var/run/docker.sock" or not endpoint_path.startswith("/"):
            raise HookError("ownership manifest daemon.endpoint must be a run-owned socket, not baseline docker.sock")
        cont = manifest.get("container")
        if not isinstance(cont, dict):
            raise HookError("ownership manifest container missing")
        cid = cont.get("id")
        iid = cont.get("image_id")
        labels = cont.get("labels")
        if not isinstance(cid, str) or not FULL_CONTAINER_ID_RE.match(cid):
            raise HookError("ownership manifest container.id must be full 64-hex container ID")
        if not isinstance(iid, str) or not FULL_IMAGE_ID_RE.match(iid):
            raise HookError("ownership manifest container.image_id must be full sha256:<64-hex> image ID")
        if not isinstance(labels, dict) or not labels or not all(isinstance(k, str) and isinstance(v, str) and v for k, v in labels.items()):
            raise HookError("ownership manifest container labels invalid")
        required_labels = {"harnessport.owner": "core", "harnessport.sandbox": cfg["run_id"]}
        for k, v in required_labels.items():
            if labels.get(k) != v:
                raise HookError(f"ownership_required_label_mismatch:{k}")
        expected = {
            "daemon_id": did,
            "daemon_endpoint": endpoint,
            "container_id": cid,
            "image_id": iid,
            "labels": labels,
            "run_id": cfg["run_id"],
        }
        result["expected"] = expected
    except HookError as exc:
        result["reason"] = f"manifest_invalid: {exc}"
        return result
    verify_cmd = ownership.get("verify_command")
    if not isinstance(verify_cmd, list) or not verify_cmd or not all(isinstance(x, str) and x for x in verify_cmd):
        result["reason"] = "ownership_verify_command_missing"
        return result
    timeout_ms = int(ownership.get("verify_timeout_ms", 5000))
    vr = run_action(f"{phase}-ownership-verify", verify_cmd, timeout_ms, log_dir, run_dir)
    result["verify_result"] = vr
    if not vr.get("success"):
        result["reason"] = f"ownership_verify_failed: exit={vr.get('exit_code')} timed_out={vr.get('timed_out')}"
        return result
    out_path = Path(str(vr.get("stdout_path")))
    try:
        st = os.lstat(out_path)
        if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode) or int(st.st_size) > MAX_JSON_BYTES:
            raise HookError("verify stdout invalid")
        observed_raw = json.loads(out_path.read_text(encoding="utf-8"))
    except Exception as exc:
        result["reason"] = f"ownership_verify_parse_error: {type(exc).__name__}: {exc}"
        return result
    if not isinstance(observed_raw, dict):
        result["reason"] = "ownership_verify_not_object"
        return result
    obs_daemon = observed_raw.get("daemon")
    container_state = observed_raw.get("container_state")
    observed = {
        "run_id": observed_raw.get("run_id"),
        "daemon": obs_daemon if isinstance(obs_daemon, dict) else None,
        "container_state": container_state,
        "container_id": observed_raw.get("container_id"),
        "image_id": observed_raw.get("image_id"),
        "labels": observed_raw.get("labels"),
    }
    result["observed"] = observed
    if observed.get("run_id") != cfg["run_id"]:
        result["reason"] = "ownership_run_id_mismatch"
        return result
    if not isinstance(obs_daemon, dict) or obs_daemon.get("id") != expected["daemon_id"] or obs_daemon.get("endpoint") != expected["daemon_endpoint"]:
        result["reason"] = "ownership_daemon_mismatch"
        return result
    if container_state not in ("present", "removed", "never_created"):
        result["reason"] = "ownership_container_state_invalid"
        return result
    if container_state == "present":
        if observed.get("container_id") != expected["container_id"] or observed.get("image_id") != expected["image_id"] or observed.get("labels") != expected["labels"]:
            result["reason"] = "ownership_mismatch"
            return result
    else:
        obs_cid = observed.get("container_id")
        if obs_cid is not None and obs_cid != expected["container_id"]:
            result["reason"] = "ownership_container_id_mismatch"
            return result
    result["container_state"] = container_state
    result["verified"] = True
    return result


def validate_stop_status(run_dir: Path, run_id: str) -> tuple[bool, Optional[str], Optional[dict[str, Any]]]:
    stop_file = run_dir / "stop-status.json"
    if not stop_file.exists():
        return False, "missing", None
    try:
        data = read_json_file(stop_file, "stop status")
    except HookError as exc:
        return False, f"read_error:{exc}", None
    if not isinstance(data, dict):
        return False, "not_object", None
    if data.get("schema") != "r8a-t3-stop-status/v1":
        return False, "schema_mismatch", data
    if data.get("hook") != "stop":
        return False, "hook_mismatch", data
    if data.get("run_id") != run_id:
        return False, "run_id_mismatch", data
    if data.get("success") is not True or data.get("stop_confirmed") is not True:
        return False, "not_confirmed", data
    if not isinstance(data.get("finished_utc"), str) or not data.get("finished_utc"):
        return False, "not_finished", data
    return True, None, data


def acquire_hook_lock(run_dir: Path) -> Optional[Any]:
    lock_path = run_dir / "hook.lock"
    try:
        fd = open(lock_path, "a+", encoding="utf-8")
    except OSError as exc:
        raise HookError(f"cannot open hook lock {lock_path}: {exc}") from exc
    try:
        fcntl.flock(fd.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
    except OSError:
        fd.close()
        return None
    return fd


def write_status(run_dir: Path, name: str, obj: dict[str, Any]) -> None:
    fw.safe_write_json(run_dir / name, obj)


def hook_stop(cfg: dict[str, Any], f_root: Path) -> int:
    run_dir: Path = cfg["_run_dir"]
    log_dir = run_dir / "hook-logs"
    lock = acquire_hook_lock(run_dir)
    status: dict[str, Any] = {
        "schema": "r8a-t3-stop-status/v1",
        "hook": "stop",
        "run_id": cfg["run_id"],
        "started_utc": utc_now(),
        "finished_utc": None,
        "success": False,
        "stop_confirmed": False,
        "ownership": None,
        "actions": [],
        "owned_processes": [],
        "errors": [],
    }
    if lock is None:
        status["errors"].append("hook_lock_busy")
        write_status(run_dir, "stop-status.json", status)
        return 1
    try:
        stop = cfg.get("stop")
        if not isinstance(stop, dict):
            raise HookError("config.stop missing/not object")
        timeout_ms = int(stop.get("timeout_ms", 10_000))
        api_cmds = validate_cmd_list(stop.get("api_stop_commands"), "stop.api_stop_commands")
        owned, proc_errors = validate_owned_processes(stop.get("owned_processes"), cfg["run_marker"], "stop.owned_processes")
        if proc_errors:
            status["errors"].extend(proc_errors)
        # A stop with no operation is never confirmed merely because lists are
        # empty.  Absent resources must be explicitly verified as removed or
        # never_created by the ownership check; otherwise stop fails closed.
        if api_cmds:
            own = validate_container_ownership(cfg, f_root, run_dir, "stop", log_dir)
            status["ownership"] = own
            if not own["verified"]:
                status["errors"].append(f"ownership_uncertain:{own['reason']}")
                status["stop_confirmed"] = False
            elif own.get("container_state") in ("removed", "never_created"):
                status["verified_no_resource"] = own.get("container_state")
            elif own.get("container_state") != "present":
                status["errors"].append(f"ownership_container_state_not_present:{own.get('container_state')}")
                status["stop_confirmed"] = False
            else:
                for idx, argv in enumerate(api_cmds):
                    res = run_action(f"stop-api-{idx:02d}", argv, timeout_ms, log_dir, run_dir)
                    status["actions"].append(res)
                    if not res.get("success"):
                        status["errors"].append(f"api_stop_failed:{idx}:exit={res.get('exit_code')}")
                        break
        elif not owned and not proc_errors:
            own = validate_container_ownership(cfg, f_root, run_dir, "stop", log_dir)
            status["ownership"] = own
            state = own.get("container_state") if own.get("verified") else None
            if own.get("verified") and state in ("removed", "never_created"):
                status["verified_no_resource"] = state
            else:
                status["errors"].append("stop_no_operation_configured_or_verified_absent_state")
                status["stop_confirmed"] = False
        if owned:
            stopped = fw.stop_owned_pids(owned, max(100, min(timeout_ms, 2000)))
            status["owned_processes"] = stopped
            if not stopped["stopped"]:
                status["errors"].append("owned_processes_remaining")
        status["success"] = not status["errors"]
        status["stop_confirmed"] = bool(status["success"])
        status["finished_utc"] = utc_now()
        write_status(run_dir, "stop-status.json", status)
        return 0 if status["success"] else 1
    except Exception as exc:
        status["errors"].append(f"{type(exc).__name__}: {exc}")
        status["finished_utc"] = utc_now()
        write_status(run_dir, "stop-status.json", status)
        return 1
    finally:
        try:
            fcntl.flock(lock.fileno(), fcntl.LOCK_UN)
            lock.close()
        except Exception:
            pass


def hook_rollback(cfg: dict[str, Any], f_root: Path) -> int:
    run_dir: Path = cfg["_run_dir"]
    log_dir = run_dir / "hook-logs"
    lock = acquire_hook_lock(run_dir)
    status: dict[str, Any] = {
        "schema": "r8a-t3-rollback-status/v1",
        "hook": "rollback",
        "run_id": cfg["run_id"],
        "started_utc": utc_now(),
        "finished_utc": None,
        "success": False,
        "phases": [],
        "cleanup_skipped_reason": None,
        "residuals": [],
        "errors": [],
    }
    if lock is None:
        status["errors"].append("hook_lock_busy")
        status["finished_utc"] = utc_now()
        write_status(run_dir, "rollback-status.json", status)
        return 1
    try:
        rb = cfg.get("rollback")
        if not isinstance(rb, dict):
            raise HookError("config.rollback missing/not object")
        guest_stop_marker = None
        if rb.get("guest_stop_marker") is not None:
            guest_stop_marker = resolve_under_f(f_root, str(rb.get("guest_stop_marker")), "rollback.guest_stop_marker", must_exist=False)
            if guest_stop_marker.exists():
                status["errors"].append("guest_stop_marker_already_exists")
                status["finished_utc"] = utc_now()
                write_status(run_dir, "rollback-status.json", status)
                return 1
        preserve_cmds = validate_cmd_list(rb.get("preserve_evidence_commands"), "rollback.preserve_evidence_commands")
        cleanup_cmds = validate_cmd_list(rb.get("cleanup_commands"), "rollback.cleanup_commands")
        tf_config = rb.get("test_path_cleanup")
        path_cleanup_cfg = validate_test_path_cleanup_config(tf_config, f_root) if tf_config is not None else None
        terminate_cmds = validate_cmd_list(rb.get("terminate_commands"), "rollback.terminate_commands")
        stop_timeout_ms = int(rb.get("stage_timeout_ms", 10_000))
        cleanup_timeout_ms = int(rb.get("cleanup_timeout_ms", 15_000))
        terminate_timeout_ms = int(rb.get("terminate_timeout_ms", 15_000))

        # Phase 1: preserve evidence before any deletion/termination.
        # Destructive configurations must declare at least one real preserve
        # command; an empty list is not evidence preservation.
        destructive_needed = bool(cleanup_cmds or path_cleanup_cfg is not None)
        preserve_required = destructive_needed
        if preserve_required and not preserve_cmds:
            preserve_results = []
            preserve_ok = False
            status["errors"].append("preserve_evidence_commands_missing")
            status["cleanup_skipped_reason"] = "preserve_evidence_not_configured"
            status["residuals"].append("preserve_evidence_not_configured")
        else:
            preserve_results = []
            for idx, argv in enumerate(preserve_cmds):
                res = run_action(f"rollback-preserve-{idx:02d}", argv, stop_timeout_ms, log_dir, run_dir)
                preserve_results.append(res)
                if not res.get("success"):
                    status["errors"].append(f"preserve_evidence_failed:{idx}:exit={res.get('exit_code')}")
            preserve_ok = all(r.get("success") for r in preserve_results)
        status["phases"].append({"name": "preserve_evidence", "actions": preserve_results, "success": preserve_ok})

        # Phase 2: ownership + run-bound stop confirmation before destructive cleanup.
        ownership_required = destructive_needed or bool(cfg.get("ownership"))
        own: dict[str, Any] = {"verified": True, "reason": None, "skipped": True, "container_state": None}
        if ownership_required:
            own = validate_container_ownership(cfg, f_root, run_dir, "rollback", log_dir)
            own["skipped"] = False
        stop_confirmed = False
        stop_reason: Optional[str] = None
        stop_status = None
        if not preserve_ok and status["cleanup_skipped_reason"] is None:
            status["cleanup_skipped_reason"] = "evidence_preservation_failed"
        stop_ok, stop_reason, stop_status = validate_stop_status(run_dir, cfg["run_id"])
        if stop_reason is not None and stop_reason not in ("missing", "not_confirmed"):
            status["errors"].append(f"stop_status_invalid:{stop_reason}")
        stop_confirmed = bool(stop_ok)
        config_stop_bypass = bool(destructive_needed and rb.get("require_stop_confirmation") is False)
        if config_stop_bypass:
            status["errors"].append("config_require_stop_confirmation_false_forbidden")
            status["residuals"].append("config_require_stop_confirmation_false_forbidden")
        require_stop = True if destructive_needed else bool(rb.get("require_stop_confirmation", False))
        if status["cleanup_skipped_reason"] is None:
            if config_stop_bypass:
                status["cleanup_skipped_reason"] = "require_stop_confirmation_false_forbidden"
            elif destructive_needed and not own.get("verified"):
                status["cleanup_skipped_reason"] = f"ownership_uncertain:{own.get('reason')}"
            elif require_stop and not stop_confirmed:
                status["cleanup_skipped_reason"] = "stop_not_confirmed"
        ownership_phase = {
            "name": "ownership_and_stop_confirmation",
            "ownership": own,
            "stop_status_present": stop_status is not None,
            "stop_confirmed": stop_confirmed,
            "stop_reason": stop_reason,
            "require_stop_confirmation": require_stop,
            "config_stop_bypass": config_stop_bypass,
            "success": bool((not require_stop or stop_confirmed) and (not ownership_required or own.get("verified")) and preserve_ok and not config_stop_bypass),
        }
        status["phases"].append(ownership_phase)
        if not ownership_phase["success"]:
            if status["cleanup_skipped_reason"] is None:
                status["cleanup_skipped_reason"] = "cleanup_preconditions_unsatisfied"
            if preserve_ok:
                status["errors"].append("cleanup_preconditions_unsatisfied")
        cleanup_state = own.get("container_state") if own.get("verified") else None
        cleanup_not_needed = bool(cleanup_state in ("removed", "never_created"))

        # Mandatory daemon preconditions: deletion is never allowed on an empty
        # or no-op stop-stages list, nor on a stage without validated commands
        # and confirmed ownership.  Stage argv is validated and the ownership
        # verify command is actually executed before any cleanup argv, so an
        # invalid command (commands:[[]]) or failed ownership check cannot run
        # cleanup first and only fail later in Phase 4.
        stages = rb.get("stop_stages", [])
        if not isinstance(stages, list):
            raise HookError("rollback.stop_stages must be a list")
        daemon_deletion_required = bool(path_cleanup_cfg is not None or (cleanup_cmds and not cleanup_not_needed))
        daemon_stages_ready = True
        daemon_preflight: list[dict[str, Any]] = []
        if daemon_deletion_required:
            if not stages:
                daemon_stages_ready = False
                status["errors"].append("daemon_stages_not_configured")
                status["residuals"].append("daemon_stages_not_configured")
                if status["cleanup_skipped_reason"] is None:
                    status["cleanup_skipped_reason"] = "daemon_stages_not_configured"
            elif status["cleanup_skipped_reason"] is None:
                for sidx, stage in enumerate(stages):
                    if not isinstance(stage, dict):
                        daemon_stages_ready = False
                        status["errors"].append(f"daemon_stage_{sidx}_invalid")
                        status["residuals"].append(f"daemon_stage_{sidx}_invalid")
                        daemon_preflight.append({"index": sidx, "success": False, "errors": ["not_object"]})
                        continue
                    name = stage.get("name")
                    rec: dict[str, Any] = {"index": sidx, "name": name, "success": False, "errors": []}
                    daemon_preflight.append(rec)
                    if not isinstance(name, str) or not STAGE_NAME_RE.match(name):
                        daemon_stages_ready = False
                        rec["errors"].append("invalid_name")
                        status["errors"].append(f"daemon_stage_{sidx}_invalid_name")
                        status["residuals"].append(f"daemon_stage_{sidx}_invalid_name")
                        continue
                    try:
                        stage_timeout = int(stage.get("timeout_ms", stop_timeout_ms))
                        if stage_timeout <= 0:
                            raise ValueError("timeout_ms must be positive")
                    except (TypeError, ValueError) as exc:
                        daemon_stages_ready = False
                        rec["errors"].append(f"invalid_timeout:{exc}")
                        status["errors"].append(f"daemon_stage_{name}_invalid_timeout")
                        status["residuals"].append(f"daemon_stage_{name}_invalid_timeout")
                        continue
                    try:
                        stage_cmds = validate_cmd_list(stage.get("commands"), f"rollback.stop_stages[{name}].commands")
                    except HookError as exc:
                        daemon_stages_ready = False
                        rec["errors"].append(f"commands_invalid:{exc}")
                        status["errors"].append(f"daemon_stage_{name}_commands_invalid")
                        status["residuals"].append(f"daemon_stage_{name}_commands_invalid")
                        continue
                    owned_list, proc_errors = validate_owned_processes(
                        stage.get("owned_processes"), cfg["run_marker"], f"rollback.stop_stages[{name}].owned_processes"
                    )
                    if proc_errors:
                        daemon_stages_ready = False
                        rec["errors"].extend(f"owned_invalid:{e}" for e in proc_errors)
                        status["errors"].append(f"daemon_stage_{name}_owned_processes_invalid")
                        status["residuals"].append(f"daemon_stage_{name}_owned_processes_invalid")
                        continue
                    verify_raw = stage.get("verify_ownership_command")
                    verify_ok = False
                    if verify_raw is not None:
                        if (
                            not isinstance(verify_raw, list)
                            or not verify_raw
                            or not all(isinstance(x, str) and x != "" for x in verify_raw)
                        ):
                            daemon_stages_ready = False
                            rec["errors"].append("verify_command_invalid")
                            status["errors"].append(f"daemon_stage_{name}_verify_invalid")
                            status["residuals"].append(f"daemon_stage_{name}_verify_invalid")
                            continue
                        vr = run_action(f"stage-{name}-ownership-preflight", verify_raw, stage_timeout, log_dir, run_dir)
                        rec["verify"] = vr
                        if not vr.get("success"):
                            daemon_stages_ready = False
                            rec["errors"].append(f"ownership_verify_failed:{vr.get('exit_code')}")
                            status["errors"].append(f"daemon_stage_{name}_ownership_unconfirmed")
                            status["residuals"].append(f"daemon_stage_{name}_ownership_unconfirmed")
                            continue
                        verify_ok = True
                    if not (stage_cmds or owned_list):
                        daemon_stages_ready = False
                        rec["errors"].append("no_operation")
                        status["errors"].append(f"daemon_stage_no_operation:{name}")
                        status["residuals"].append(f"daemon_stage_no_operation:{name}")
                        continue
                    if not (owned_list or verify_ok):
                        daemon_stages_ready = False
                        rec["errors"].append("ownership_unconfirmed")
                        status["errors"].append(f"daemon_stage_ownership_unconfirmed:{name}")
                        status["residuals"].append(f"daemon_stage_ownership_unconfirmed:{name}")
                        continue
                    rec["ownership_verified"] = True
                    rec["success"] = True
                if not daemon_stages_ready and status["cleanup_skipped_reason"] is None:
                    status["cleanup_skipped_reason"] = "daemon_stages_unconfirmed"
        status["daemon_preflight"] = daemon_preflight
        destructive_allowed = bool(status["cleanup_skipped_reason"] is None)

        # Phase 3: exact owned container/image cleanup while daemon is alive.
        cleanup_results = []
        if cleanup_cmds and destructive_allowed and not cleanup_not_needed:
            for idx, argv in enumerate(cleanup_cmds):
                res = run_action(f"rollback-cleanup-{idx:02d}", argv, cleanup_timeout_ms, log_dir, run_dir)
                cleanup_results.append(res)
                if not res.get("success"):
                    status["errors"].append(f"cleanup_failed:{idx}:exit={res.get('exit_code')}")
                    status["residuals"].append("owned_container_or_image_cleanup_failed")
                    break
            cleanup_phase_success = all(r.get("success") for r in cleanup_results)
            status["phases"].append({"name": "owned_container_image_cleanup", "actions": cleanup_results, "success": cleanup_phase_success})
        elif cleanup_cmds and destructive_allowed and cleanup_not_needed:
            status["cleanup_not_needed"] = cleanup_state
            status["phases"].append({"name": "owned_container_image_cleanup", "actions": [], "skipped_reason": f"verified_{cleanup_state}", "success": True})
            cleanup_phase_success = True
        elif cleanup_cmds:
            status["phases"].append({"name": "owned_container_image_cleanup", "actions": [], "skipped_reason": status["cleanup_skipped_reason"], "success": False})
            status["residuals"].append("owned_container_or_image_cleanup_skipped")
            cleanup_phase_success = False
        else:
            status["phases"].append({"name": "owned_container_image_cleanup", "actions": [], "success": True})
            cleanup_phase_success = True

        # Phase 4: ordered test-owned daemon stages (harnessportd -> dockerd -> containerd).
        stop_stages_ok = bool(stages) and daemon_stages_ready
        for sidx, stage in enumerate(stages):
            if not isinstance(stage, dict):
                status["errors"].append(f"stage_{sidx}_invalid")
                status["residuals"].append(f"stage_{sidx}_invalid")
                stop_stages_ok = False
                continue
            name = stage.get("name")
            if not isinstance(name, str) or not STAGE_NAME_RE.match(name):
                status["errors"].append(f"stage_{sidx}_invalid_name")
                status["residuals"].append(f"stage_{sidx}_invalid_name")
                stop_stages_ok = False
                continue
            stage_rec: dict[str, Any] = {"name": name, "success": False, "errors": [], "owned_processes": []}
            try:
                stage_timeout = int(stage.get("timeout_ms", stop_timeout_ms))
                if stage_timeout <= 0:
                    raise ValueError("timeout_ms must be positive")
            except (TypeError, ValueError) as exc:
                stage_rec["errors"].append(f"invalid_timeout:{exc}")
                status["errors"].append(f"{name}:invalid_timeout")
                status["residuals"].append(f"stage_{name}_unsafe_or_failed")
                stop_stages_ok = False
                status["phases"].append({"name": f"stop_stage:{name}", **stage_rec})
                continue
            try:
                stage_cmds = validate_cmd_list(stage.get("commands"), f"stage[{name}].commands")
            except HookError as exc:
                stage_rec["errors"].append(f"commands_invalid:{exc}")
                status["errors"].append(f"{name}:commands_invalid")
                status["residuals"].append(f"stage_{name}_unsafe_or_failed")
                stop_stages_ok = False
                status["phases"].append({"name": f"stop_stage:{name}", **stage_rec})
                continue
            verify_cmd = stage.get("verify_ownership_command")
            owned, proc_errors = validate_owned_processes(stage.get("owned_processes"), cfg["run_marker"], f"stage[{name}].owned_processes")
            if proc_errors:
                stage_rec["errors"].extend(proc_errors)
            verified = False
            if verify_cmd is not None:
                if not isinstance(verify_cmd, list) or not verify_cmd or not all(isinstance(x, str) and x for x in verify_cmd):
                    stage_rec["errors"].append("verify_ownership_command_invalid")
                else:
                    vr = run_action(f"stage-{name}-verify", verify_cmd, stage_timeout, log_dir, run_dir)
                    stage_rec["verify_ownership"] = vr
                    if not vr.get("success"):
                        stage_rec["errors"].append(f"stage_ownership_verify_failed:{vr.get('exit_code')}")
                    else:
                        verified = True
            if owned:
                verified = True
                stopped = fw.stop_owned_pids(owned, max(100, min(stage_timeout, 2000)))
                stage_rec["owned_processes"] = stopped
                if not stopped["stopped"]:
                    stage_rec["errors"].append("owned_processes_remaining")
                    stage_rec["residuals"] = stopped["survivors"]
            if stage_cmds and not (owned or verify_cmd is not None or stage.get("commands_need_no_process_ownership") is True):
                stage_rec["errors"].append("stage_ownership_not_validated")
            if stage_rec["errors"]:
                status["errors"].extend(f"{name}:{e}" for e in stage_rec["errors"])
                status["residuals"].append(f"stage_{name}_unsafe_or_failed")
                stop_stages_ok = False
                # fail closed: do not run this stage's commands when ownership failed.
            else:
                results = []
                for cidx, argv in enumerate(stage_cmds):
                    res = run_action(f"stage-{name}-{cidx:02d}", argv, stage_timeout, log_dir, run_dir)
                    results.append(res)
                    if not res.get("success"):
                        stage_rec["errors"].append(f"command_failed:{cidx}:exit={res.get('exit_code')}")
                        status["errors"].append(f"{name}:command_failed:{cidx}")
                        status["residuals"].append(f"stage_{name}_command_failed")
                        break
                stage_rec["actions"] = results
                stage_rec["success"] = not stage_rec["errors"]
                if not stage_rec["success"]:
                    stop_stages_ok = False
            status["phases"].append({"name": f"stop_stage:{name}", **stage_rec})

        # Phase 4b: fixed symlink-safe deletion operation for the exact
        # approved test-owned paths of this run.  No external argv is executed
        # for path deletion; runs only after preserve/ownership/stop
        # confirmation, successful owned cleanup and confirmed daemon stages.
        path_cleanup_report: Optional[dict[str, Any]] = None
        path_cleanup_skipped_reason: Optional[str] = None
        if path_cleanup_cfg is not None:
            if not destructive_allowed:
                path_cleanup_skipped_reason = status["cleanup_skipped_reason"]
            elif not cleanup_phase_success:
                path_cleanup_skipped_reason = "owned_container_image_cleanup_not_successful"
            elif not stop_stages_ok:
                path_cleanup_skipped_reason = "test_daemon_stages_not_confirmed"
            else:
                try:
                    path_cleanup_report = cleanup_exact_test_paths(path_cleanup_cfg["root"], path_cleanup_cfg["paths"])
                except Exception as exc:
                    path_cleanup_report = {
                        "root": str(path_cleanup_cfg["root"]), "paths": [], "removed": [], "absent": [],
                        "errors": [f"{type(exc).__name__}: {exc}"], "success": False,
                    }
                if path_cleanup_report.get("errors"):
                    status["errors"].append("test_path_cleanup_failed")
                    status["residuals"].append("test_path_cleanup_failed")
            path_success = bool(path_cleanup_report is not None and path_cleanup_report.get("success"))
            status["phases"].append({
                "name": "test_path_cleanup",
                "operation": "fixed_exact_paths",
                "root": str(path_cleanup_cfg["root"]),
                "approved_paths": list(path_cleanup_cfg["paths"]),
                "report": path_cleanup_report,
                "skipped_reason": path_cleanup_skipped_reason,
                "success": bool(path_success),
            })
            if path_cleanup_skipped_reason is not None and destructive_needed:
                status["residuals"].append(f"test_path_cleanup_skipped:{path_cleanup_skipped_reason}")
        else:
            status["phases"].append({"name": "test_path_cleanup", "actions": [], "skipped_reason": "not_configured", "success": True})

        # Phase 5: terminate daemon/distro last (even after earlier uncertainty,
        # but never deleting ambiguous resources).  The optional marker tells
        # the watchdog that guest metrics may legitimately become unavailable
        # only for this final distro-termination step.
        if guest_stop_marker is not None:
            try:
                fw.safe_write_json(guest_stop_marker, {
                    "schema": "r8a-t3-guest-terminal/v1",
                    "run_id": cfg["run_id"],
                    "request_id": f"{cfg['run_id']}:final-distro-termination",
                    "phase": "final_distro_termination",
                    "declared_utc": utc_now(),
                })
            except Exception as exc:
                status["errors"].append(f"guest_stop_marker_write_failed:{type(exc).__name__}:{exc}")
                status["residuals"].append("guest_terminal_marker_missing")
        term_results = []
        for idx, argv in enumerate(terminate_cmds):
            res = run_action(f"rollback-terminate-{idx:02d}", argv, terminate_timeout_ms, log_dir, run_dir)
            term_results.append(res)
            if not res.get("success"):
                status["errors"].append(f"terminate_failed:{idx}:exit={res.get('exit_code')}")
                status["residuals"].append(f"terminate_failed_{idx}")
        verify_term = rb.get("verify_terminated_commands")
        term_verify_results = []
        if verify_term is not None:
            for idx, argv in enumerate(validate_cmd_list(verify_term, "rollback.verify_terminated_commands")):
                res = run_action(f"rollback-terminate-verify-{idx:02d}", argv, terminate_timeout_ms, log_dir, run_dir)
                term_verify_results.append(res)
                if not res.get("success"):
                    status["errors"].append(f"terminate_verify_failed:{idx}:exit={res.get('exit_code')}")
                    status["residuals"].append(f"terminate_verify_failed_{idx}")
        status["phases"].append({
            "name": "terminate_daemon_and_distro_last",
            "actions": term_results,
            "verify_actions": term_verify_results,
            "success": all(r.get("success") for r in term_results) and all(r.get("success") for r in term_verify_results),
        })
        status["success"] = not status["errors"] and not status["residuals"]
        status["finished_utc"] = utc_now()
        write_status(run_dir, "rollback-status.json", status)
        return 0 if status["success"] else 1
    except Exception as exc:
        status["errors"].append(f"{type(exc).__name__}: {exc}")
        status["finished_utc"] = utc_now()
        write_status(run_dir, "rollback-status.json", status)
        return 1
    finally:
        try:
            fcntl.flock(lock.fileno(), fcntl.LOCK_UN)
            lock.close()
        except Exception:
            pass


def build_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    p = argparse.ArgumentParser(description="R8a T3 F:-only stop/rollback hooks (mock/dry-run capable)")
    p.add_argument("hook", choices=["stop", "rollback"])
    p.add_argument("--f-root", default="/mnt/f")
    p.add_argument("--config", required=True)
    return p.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    try:
        args = build_args(argv)
        root = Path(args.f_root).resolve(strict=True)
        if not root.is_dir():
            raise HookError("f_root is not a directory")
        cfg = load_config(Path(args.config), root)
        if args.hook == "stop":
            return hook_stop(cfg, root)
        return hook_rollback(cfg, root)
    except Exception as exc:
        print(json.dumps({"hook": "error", "error": f"{type(exc).__name__}: {exc}"}, ensure_ascii=False))
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
