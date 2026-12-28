#!/usr/bin/env python3
"""F:-only external watchdog/guard for bounded R8a T3 host/distro actions.

Closure #1 changes (PR #21 review 8139982957):
- evidence and heartbeat I/O are asynchronous/bounded; cleanup never depends on
  evidence success and never holds the shared controller lock while writing;
- the controller samples through child stop, stop hook and rollback hook, keeps
  a single immutable baseline, and monitors both logical and allocated VHDX
  growth plus an approved in-distro metrics snapshot (guest free/run bytes);
- cancellation before Popen prevents child start; escaped/reparented stage work
  is detected (Linux child subreaper), stopped and never reported as success;
- hook exceptions/timeouts are contained; hook processes are bounded and
  stopped, with stop->rollback always attempted independently of evidence.

This tool never invokes WSL/Docker/Podman/registry and only writes under
--f-root.  Sampling is a bounded guard, not a kernel storage quota.
"""

from __future__ import annotations

import argparse
import ctypes
import dataclasses
import datetime as _dt
import hashlib
import json
import os
import queue
import signal
import stat
import subprocess
import sys
import threading
import time
from pathlib import Path
from typing import Any, Optional

SCHEMA = "r8a-t3-watchdog/v2"
MAX_SAMPLE_INTERVAL_MS = 1000
MAX_GUEST_METRICS_BYTES = 64 * 1024

EXIT_OK = 0
EXIT_CONFIG = 2
EXIT_THRESHOLD = 10
EXIT_MONITOR = 11
EXIT_CANCELLED = 12
EXIT_CHILD = 13
EXIT_STOP_FAILED = 14
EXIT_ROLLBACK_FAILED = 15
EXIT_SUPERVISOR = 16

STATUS_BY_CODE = {
    EXIT_OK: "success",
    EXIT_THRESHOLD: "threshold",
    EXIT_MONITOR: "monitor_failure",
    EXIT_CANCELLED: "cancelled",
    EXIT_CHILD: "child_failed",
    EXIT_STOP_FAILED: "stop_failed",
    EXIT_ROLLBACK_FAILED: "rollback_failed",
    EXIT_SUPERVISOR: "supervisor_failure",
}


class ConfigError(Exception):
    pass


class MonitorError(Exception):
    pass


def utc_now() -> str:
    return _dt.datetime.now(_dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%S.%fZ")


def json_line(obj: Any) -> str:
    return json.dumps(obj, ensure_ascii=False, sort_keys=True, separators=(",", ":"))


def write_json_atomic(path: Path, obj: Any) -> None:
    tmp = path.with_name(path.name + ".tmp")
    data = json.dumps(obj, ensure_ascii=False, indent=1, sort_keys=True) + "\n"
    with open(tmp, "w", encoding="utf-8") as fh:
        fh.write(data)
        fh.flush()
        os.fsync(fh.fileno())
    os.replace(tmp, path)


def safe_write_json(path: Path, obj: Any, timeout: float = 1.0) -> bool:
    """Bounded best-effort atomic JSON write.

    A blocked F: writer runs on a daemon thread and cannot hold controller or
    cleanup paths beyond timeout; failure is reported as False, never raised.
    """
    done = threading.Event()
    outcome = {"ok": False}

    def _writer() -> None:
        try:
            write_json_atomic(path, obj)
            outcome["ok"] = True
        except Exception:
            outcome["ok"] = False
        finally:
            done.set()

    th = threading.Thread(target=_writer, name="f-safe-json", daemon=True)
    th.start()
    done.wait(timeout=max(0.0, timeout))
    if not done.is_set():
        return False
    return bool(outcome["ok"])


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as fh:
        for chunk in iter(lambda: fh.read(1024 * 1024), b""):
            h.update(chunk)
    return h.hexdigest()


def parse_command_json(raw: Optional[str], label: str, required: bool) -> Optional[list[str]]:
    if raw is None or raw == "":
        if required:
            raise ConfigError(f"{label} is required")
        return None
    try:
        value = json.loads(raw)
    except Exception as exc:
        raise ConfigError(f"{label} must be a JSON array of strings: {exc}") from exc
    if not isinstance(value, list) or not value:
        raise ConfigError(f"{label} must be a non-empty JSON array of strings")
    if not all(isinstance(item, str) and item != "" for item in value):
        raise ConfigError(f"{label} must contain only non-empty strings")
    return value


@dataclasses.dataclass(frozen=True)
class Limits:
    interval_ms: int = 500
    max_sample_gap_ms: int = 1500
    host_free_hard_floor_bytes: int = 4 * 1024 ** 3
    host_free_reserve_bytes: int = 512 * 1024 ** 2
    artifact_hard_max_bytes: int = 4 * 1024 ** 3
    artifact_reserve_bytes: int = 256 * 1024 ** 2
    vhdx_growth_hard_max_bytes: int = 512 * 1024 ** 2
    vhdx_reserve_bytes: int = 64 * 1024 ** 2
    vhdx_absolute_hard_max_bytes: Optional[int] = None
    guest_free_hard_floor_bytes: int = 1024 ** 3
    guest_free_reserve_bytes: int = 256 * 1024 ** 2
    guest_growth_hard_max_bytes: int = 512 * 1024 ** 2
    guest_growth_reserve_bytes: int = 64 * 1024 ** 2
    guest_metrics_max_age_ms: int = 3000
    guest_ready_grace_ms: int = 120_000
    guest_restart_timeout_ms: int = 60_000
    guest_restart_max_count: int = 1
    guest_stop_timeout_ms: int = 60_000
    stop_timeout_ms: int = 10_000
    rollback_timeout_ms: int = 30_000
    child_grace_ms: int = 2_000


def validate_limits(args: argparse.Namespace) -> Limits:
    limits = Limits(
        interval_ms=args.interval_ms,
        max_sample_gap_ms=args.max_sample_gap_ms,
        host_free_hard_floor_bytes=args.host_free_hard_floor_bytes,
        host_free_reserve_bytes=args.host_free_reserve_bytes,
        artifact_hard_max_bytes=args.artifact_hard_max_bytes,
        artifact_reserve_bytes=args.artifact_reserve_bytes,
        vhdx_growth_hard_max_bytes=args.vhdx_growth_hard_max_bytes,
        vhdx_reserve_bytes=args.vhdx_reserve_bytes,
        vhdx_absolute_hard_max_bytes=args.vhdx_absolute_hard_max_bytes,
        guest_free_hard_floor_bytes=args.guest_free_hard_floor_bytes,
        guest_free_reserve_bytes=args.guest_free_reserve_bytes,
        guest_growth_hard_max_bytes=args.guest_growth_hard_max_bytes,
        guest_growth_reserve_bytes=args.guest_growth_reserve_bytes,
        guest_metrics_max_age_ms=args.guest_metrics_max_age_ms,
        guest_ready_grace_ms=args.guest_ready_grace_ms,
        guest_restart_timeout_ms=args.guest_restart_timeout_ms,
        guest_restart_max_count=args.guest_restart_max_count,
        guest_stop_timeout_ms=args.guest_stop_timeout_ms,
        stop_timeout_ms=args.stop_timeout_ms,
        rollback_timeout_ms=args.rollback_timeout_ms,
        child_grace_ms=args.child_grace_ms,
    )
    if not (1 <= limits.interval_ms <= MAX_SAMPLE_INTERVAL_MS):
        raise ConfigError(f"--interval-ms must be in 1..{MAX_SAMPLE_INTERVAL_MS}")
    if limits.max_sample_gap_ms <= limits.interval_ms:
        raise ConfigError("--max-sample-gap-ms must be greater than --interval-ms")
    if limits.host_free_hard_floor_bytes < 0 or limits.host_free_reserve_bytes < 0:
        raise ConfigError("host free floor/reserve must be non-negative")
    if limits.artifact_hard_max_bytes <= 0 or limits.artifact_reserve_bytes < 0:
        raise ConfigError("artifact max/reserve must be positive/non-negative")
    if limits.artifact_reserve_bytes >= limits.artifact_hard_max_bytes:
        raise ConfigError("artifact reserve must be smaller than artifact hard max")
    if limits.vhdx_growth_hard_max_bytes <= 0 or limits.vhdx_reserve_bytes < 0:
        raise ConfigError("vhdx growth max/reserve must be positive/non-negative")
    if limits.vhdx_reserve_bytes >= limits.vhdx_growth_hard_max_bytes:
        raise ConfigError("vhdx reserve must be smaller than vhdx growth hard max")
    if limits.vhdx_absolute_hard_max_bytes is not None:
        if limits.vhdx_absolute_hard_max_bytes <= 0:
            raise ConfigError("--vhdx-absolute-hard-max-bytes must be positive")
        if limits.vhdx_reserve_bytes >= limits.vhdx_absolute_hard_max_bytes:
            raise ConfigError("vhdx reserve must be smaller than absolute hard max")
    if limits.guest_free_hard_floor_bytes < 0 or limits.guest_free_reserve_bytes < 0:
        raise ConfigError("guest free floor/reserve must be non-negative")
    if limits.guest_growth_hard_max_bytes <= 0 or limits.guest_growth_reserve_bytes < 0:
        raise ConfigError("guest growth max/reserve must be positive/non-negative")
    if limits.guest_growth_reserve_bytes >= limits.guest_growth_hard_max_bytes:
        raise ConfigError("guest growth reserve must be smaller than guest growth hard max")
    if limits.guest_metrics_max_age_ms <= 0 or limits.guest_ready_grace_ms < 0:
        raise ConfigError("guest metrics max age must be positive and ready grace non-negative")
    if limits.guest_restart_timeout_ms <= 0:
        raise ConfigError("--guest-restart-timeout-ms must be positive")
    if not (1 <= limits.guest_restart_max_count <= 8):
        raise ConfigError("--guest-restart-max-count must be in 1..8")
    if limits.guest_stop_timeout_ms <= 0:
        raise ConfigError("--guest-stop-timeout-ms must be positive")
    if limits.stop_timeout_ms <= 0 or limits.rollback_timeout_ms <= 0 or limits.child_grace_ms < 0:
        raise ConfigError("timeouts must be positive and child grace non-negative")
    return limits


class PathPolicy:
    def __init__(self, f_root: str):
        root = Path(f_root)
        try:
            resolved = root.resolve(strict=True)
        except OSError as exc:
            raise ConfigError(f"F root is not accessible: {f_root}: {exc}") from exc
        if not resolved.is_dir():
            raise ConfigError(f"F root is not a directory: {resolved}")
        self.root = resolved

    def resolve(self, raw: str, label: str, *, must_exist: bool = False, regular_file: bool = False) -> Path:
        if not raw:
            raise ConfigError(f"{label} is empty")
        p = Path(raw)
        if not p.is_absolute():
            p = Path.cwd() / p
        try:
            resolved = p.resolve(strict=False)
        except OSError as exc:
            raise ConfigError(f"{label} cannot be resolved: {raw}: {exc}") from exc
        try:
            common = os.path.commonpath([str(self.root), str(resolved)])
        except ValueError as exc:
            raise ConfigError(f"{label} is not under F root {self.root}: {raw}") from exc
        if common != str(self.root):
            raise ConfigError(f"{label} escapes F root {self.root}: {raw} -> {resolved}")
        if must_exist and not resolved.exists():
            raise ConfigError(f"{label} does not exist: {resolved}")
        if regular_file:
            if not resolved.is_file() or resolved.is_symlink():
                raise ConfigError(f"{label} must be a regular non-symlink file: {resolved}")
        return resolved

    def still_under_root(self, path: Path, label: str) -> None:
        try:
            resolved = os.path.realpath(str(path))
        except OSError as exc:
            raise MonitorError(f"{label}: realpath failed: {exc}") from exc
        try:
            common = os.path.commonpath([str(self.root), str(resolved)])
        except ValueError as exc:
            raise MonitorError(f"{label} escapes F root: {path}") from exc
        if common != str(self.root):
            raise MonitorError(f"{label} escapes F root: {path} -> {resolved}")


def measure_free_bytes(policy: PathPolicy) -> int:
    try:
        st = os.statvfs(str(policy.root))
    except OSError as exc:
        raise MonitorError(f"statvfs failed on {policy.root}: {exc}") from exc
    return int(st.f_bavail) * int(st.f_frsize)


def _add_file_bytes(st: os.stat_result, seen: set[tuple[int, int]]) -> int:
    if stat.S_ISLNK(st.st_mode):
        return int(st.st_size)
    if stat.S_ISREG(st.st_mode):
        key = (int(st.st_dev), int(st.st_ino))
        if key in seen:
            return 0
        seen.add(key)
        return int(st.st_size)
    return 0


def measure_path_tree(path: Path, policy: PathPolicy, seen: set[tuple[int, int]]) -> int:
    policy.still_under_root(path, "artifact path")
    try:
        st = os.lstat(path)
    except OSError as exc:
        raise MonitorError(f"artifact stat failed {path}: {exc}") from exc
    if stat.S_ISLNK(st.st_mode):
        return int(st.st_size)
    if stat.S_ISREG(st.st_mode):
        return _add_file_bytes(st, seen)
    if not stat.S_ISDIR(st.st_mode):
        return int(st.st_size)
    total = 0
    stack = [path]
    while stack:
        current = stack.pop()
        policy.still_under_root(current, "artifact directory")
        try:
            with os.scandir(current) as entries:
                for entry in entries:
                    try:
                        est = entry.stat(follow_symlinks=False)
                    except OSError as exc:
                        raise MonitorError(f"artifact entry stat failed {entry.path}: {exc}") from exc
                    if stat.S_ISLNK(est.st_mode):
                        total += int(est.st_size)
                    elif stat.S_ISDIR(est.st_mode):
                        stack.append(Path(entry.path))
                    elif stat.S_ISREG(est.st_mode):
                        total += _add_file_bytes(est, seen)
                    else:
                        total += int(est.st_size)
        except OSError as exc:
            raise MonitorError(f"artifact scandir failed {current}: {exc}") from exc
    return total


def measure_vhdx_info(path: Path, policy: PathPolicy) -> tuple[int, int]:
    """Return (logical_size_bytes, allocated_storage_bytes) for a VHDX file."""
    policy.still_under_root(path, "VHDX")
    try:
        lst = os.lstat(path)
    except OSError as exc:
        raise MonitorError(f"VHDX stat failed {path}: {exc}") from exc
    if stat.S_ISLNK(lst.st_mode):
        raise MonitorError(f"VHDX is a symlink: {path}")
    if not stat.S_ISREG(lst.st_mode):
        raise MonitorError(f"VHDX is not a regular file: {path}")
    allocated = int(getattr(lst, "st_blocks", 0)) * 512
    return int(lst.st_size), max(0, allocated)


def measure_vhdx(path: Path, policy: PathPolicy) -> int:
    return measure_vhdx_info(path, policy)[0]


def read_guest_metrics(path: Path, policy: PathPolicy, limits: Limits) -> dict[str, Any]:
    policy.still_under_root(path, "guest metrics")
    # F: is commonly a drvfs mount; an atomic replace by the guest-probe
    # writer can transiently hide the destination for a few microseconds.
    # Retry only a missing path a bounded number of times; a truly missing or
    # stale snapshot still fails closed.
    st = None
    data = None
    last_missing: Optional[Exception] = None
    for attempt in range(3):
        try:
            st = os.lstat(path)
            if stat.S_ISLNK(st.st_mode):
                raise MonitorError(f"guest metrics is a symlink: {path}")
            if not stat.S_ISREG(st.st_mode):
                raise MonitorError(f"guest metrics is not a regular file: {path}")
            if int(st.st_size) > MAX_GUEST_METRICS_BYTES:
                raise MonitorError(f"guest metrics exceeds {MAX_GUEST_METRICS_BYTES} bytes: {path}")
            raw = path.read_bytes()
            if len(raw) > MAX_GUEST_METRICS_BYTES:
                raise ValueError("guest metrics too large")
            data = json.loads(raw.decode("utf-8"))
            last_missing = None
            break
        except FileNotFoundError as exc:
            last_missing = exc
            st = None
            data = None
            if attempt < 2:
                time.sleep(0.02)
                continue
        except MonitorError:
            raise
        except OSError as exc:
            if isinstance(exc, FileNotFoundError):
                last_missing = exc
                if attempt < 2:
                    time.sleep(0.02)
                    continue
            raise MonitorError(f"guest metrics read/parse failed: {type(exc).__name__}: {exc}") from exc
        except Exception as exc:
            raise MonitorError(f"guest metrics read/parse failed: {type(exc).__name__}: {exc}") from exc
    if st is None or data is None:
        raise MonitorError(f"guest metrics read/parse failed: {type(last_missing).__name__}: {last_missing}")
    age_ms = max(0.0, (time.time() - float(st.st_mtime)) * 1000.0)
    if age_ms > float(limits.guest_metrics_max_age_ms):
        raise MonitorError(f"guest metrics stale: age_ms={age_ms:.3f} max={limits.guest_metrics_max_age_ms}")
    if not isinstance(data, dict):
        raise MonitorError("guest metrics must be a JSON object")
    ready = data.get("ready")
    if not isinstance(ready, bool):
        raise MonitorError("guest metrics ready must be boolean")
    distro_state = data.get("distro_state")
    if distro_state is not None and distro_state not in ("running", "stopped", "starting", "unknown"):
        raise MonitorError("guest metrics distro_state must be running/stopped/starting/unknown")
    if ready and distro_state == "stopped":
        raise MonitorError("guest metrics ready=true conflicts with distro_state=stopped")
    out: dict[str, Any] = {
        "ready": ready,
        "age_ms": round(age_ms, 3),
        "mtime_ns": int(st.st_mtime_ns),
        "error": data.get("error") if isinstance(data.get("error"), str) else None,
        "observed_at": data.get("observed_at") if isinstance(data.get("observed_at"), str) else None,
        "probe_seq": data.get("probe_seq") if isinstance(data.get("probe_seq"), int) else None,
        "distro_state": distro_state,
    }
    if ready:
        free = data.get("guest_free_bytes")
        run_bytes = data.get("guest_run_bytes")
        if not isinstance(free, int) or isinstance(free, bool) or free < 0:
            raise MonitorError("guest metrics guest_free_bytes must be a non-negative integer")
        if not isinstance(run_bytes, int) or isinstance(run_bytes, bool) or run_bytes < 0:
            raise MonitorError("guest metrics guest_run_bytes must be a non-negative integer")
        out["guest_free_bytes"] = free
        out["guest_run_bytes"] = run_bytes
        if isinstance(data.get("guest_used_bytes"), int):
            out["guest_used_bytes"] = int(data["guest_used_bytes"])
    return out


def read_guest_restart_marker(path: Path, policy: PathPolicy) -> Optional[dict[str, Any]]:
    """Read the approved bounded guest-restart transition marker.

    Missing marker is None; malformed/symlink/oversize marker is a monitor
    failure.  The marker only declares a bounded ready=false transition; it
    never resets budget baselines or suspends host/F:/VHDX monitoring.
    """
    policy.still_under_root(path, "guest restart marker")
    try:
        st = os.lstat(path)
    except FileNotFoundError:
        return None
    except OSError as exc:
        raise MonitorError(f"guest restart marker stat failed: {exc}") from exc
    if stat.S_ISLNK(st.st_mode):
        raise MonitorError(f"guest restart marker is a symlink: {path}")
    if not stat.S_ISREG(st.st_mode):
        raise MonitorError(f"guest restart marker is not a regular file: {path}")
    if int(st.st_size) > MAX_GUEST_METRICS_BYTES:
        raise MonitorError(f"guest restart marker exceeds {MAX_GUEST_METRICS_BYTES} bytes")
    try:
        raw = path.read_bytes()
        if len(raw) > MAX_GUEST_METRICS_BYTES:
            raise ValueError("marker too large")
        data = json.loads(raw.decode("utf-8"))
    except FileNotFoundError:
        return None
    except Exception as exc:
        raise MonitorError(f"guest restart marker read/parse failed: {type(exc).__name__}: {exc}") from exc
    if not isinstance(data, dict) or data.get("schema") != "r8a-t3-guest-restart/v1":
        raise MonitorError("guest restart marker schema must be r8a-t3-guest-restart/v1")
    request_id = data.get("request_id")
    if not isinstance(request_id, str) or not request_id or len(request_id) > 200:
        raise MonitorError("guest restart marker request_id must be non-empty string <=200 chars")
    return {
        "schema": "r8a-t3-guest-restart/v1",
        "request_id": request_id,
        "declared_utc": data.get("declared_utc") if isinstance(data.get("declared_utc"), str) else None,
        "mtime_ns": int(st.st_mtime_ns),
    }


def read_guest_terminal_marker(path: Path, policy: PathPolicy, run_id: str) -> Optional[dict[str, Any]]:
    """Read the one-shot R5 terminal-distro-transition marker.

    Missing is None; malformed/symlink/oversize/wrong-run marker is a monitor
    failure.  This marker is separate from the R2 restart marker and only
    authorizes terminal ready=false when fresh guest metrics explicitly report
    distro_state=stopped within the bounded deadline.
    """
    policy.still_under_root(path, "guest terminal marker")
    try:
        st = os.lstat(path)
    except FileNotFoundError:
        return None
    except OSError as exc:
        raise MonitorError(f"guest terminal marker stat failed: {exc}") from exc
    if stat.S_ISLNK(st.st_mode):
        raise MonitorError(f"guest terminal marker is a symlink: {path}")
    if not stat.S_ISREG(st.st_mode):
        raise MonitorError(f"guest terminal marker is not a regular file: {path}")
    if int(st.st_size) > MAX_GUEST_METRICS_BYTES:
        raise MonitorError(f"guest terminal marker exceeds {MAX_GUEST_METRICS_BYTES} bytes")
    try:
        raw = path.read_bytes()
        if len(raw) > MAX_GUEST_METRICS_BYTES:
            raise ValueError("marker too large")
        data = json.loads(raw.decode("utf-8"))
    except FileNotFoundError:
        return None
    except Exception as exc:
        raise MonitorError(f"guest terminal marker read/parse failed: {type(exc).__name__}: {exc}") from exc
    if not isinstance(data, dict) or data.get("schema") != "r8a-t3-guest-terminal/v1":
        raise MonitorError("guest terminal marker schema must be r8a-t3-guest-terminal/v1")
    if data.get("run_id") != run_id:
        raise MonitorError("guest terminal marker run_id mismatch")
    if data.get("phase") != "final_distro_termination":
        raise MonitorError("guest terminal marker phase must be final_distro_termination")
    request_id = data.get("request_id")
    if not isinstance(request_id, str) or not request_id or len(request_id) > 200:
        raise MonitorError("guest terminal marker request_id must be non-empty string <=200 chars")
    return {
        "schema": "r8a-t3-guest-terminal/v1",
        "run_id": run_id,
        "phase": "final_distro_termination",
        "request_id": request_id,
        "mtime_ns": int(st.st_mtime_ns),
    }


def take_sample(
    *,
    policy: PathPolicy,
    limits: Limits,
    artifacts: list[Path],
    vhdx: list[Path],
    baseline: Optional[dict[str, Any]],
    seq: int,
    prev_start_mono: Optional[float],
    guest_metrics_file: Optional[Path] = None,
    require_guest_metrics: bool = False,
    allow_guest_pending: bool = False,
) -> tuple[dict[str, Any], dict[str, Any]]:
    start_mono = time.monotonic()
    t_utc = utc_now()
    degraded_channels: list[dict[str, Any]] = []
    free_error: Optional[str] = None
    try:
        free_bytes: Optional[int] = measure_free_bytes(policy)
    except MonitorError as exc:
        if baseline is None:
            raise
        free_bytes = None
        free_error = f"{type(exc).__name__}: {exc}"
        degraded_channels.append({"channel": "host_free", "state": "unknown", "error": free_error})
    seen: set[tuple[int, int]] = set()
    artifact_roots: list[dict[str, Any]] = []
    artifact_total: Optional[int] = 0
    for path in artifacts:
        try:
            size: Optional[int] = measure_path_tree(path, policy, seen)
        except MonitorError as exc:
            if baseline is None:
                raise
            artifact_total = None
            err = f"{type(exc).__name__}: {exc}"
            artifact_roots.append({"path": str(path), "bytes": None, "error": err})
            degraded_channels.append({"channel": "artifact", "path": str(path), "state": "unknown", "error": err})
            continue
        if artifact_total is not None:
            artifact_total += size
        artifact_roots.append({"path": str(path), "bytes": size})
    vhdx_info_now: dict[str, Optional[tuple[int, int]]] = {}
    for p in vhdx:
        key = str(p)
        try:
            vhdx_info_now[key] = measure_vhdx_info(p, policy)
        except MonitorError as exc:
            if baseline is None:
                raise
            vhdx_info_now[key] = None
            err = f"{type(exc).__name__}: {exc}"
            degraded_channels.append({"channel": "vhdx", "path": key, "state": "unknown", "error": err})
    if baseline is None:
        artifact_baseline: Optional[int] = artifact_total
        free_baseline: Optional[int] = free_bytes
        vhdx_base = {key: info[0] for key, info in vhdx_info_now.items() if info is not None}
        vhdx_alloc_base = {key: info[1] for key, info in vhdx_info_now.items() if info is not None}
        guest_baseline = None
    else:
        artifact_baseline = int(baseline["artifact_total_bytes"])
        free_baseline = int(baseline["free_bytes"])
        vhdx_base = {k: int(v) for k, v in dict(baseline["vhdx"]).items()}
        vhdx_alloc_base = {k: int(v) for k, v in dict(baseline.get("vhdx_allocated", {})).items()}
        guest_baseline = baseline.get("guest")
    vhdx_entries: list[dict[str, Any]] = []
    vhdx_total: Optional[int] = 0
    vhdx_growth_total: Optional[int] = 0
    vhdx_alloc_total: Optional[int] = 0
    vhdx_alloc_growth_total: Optional[int] = 0
    vhdx_unknown = False
    for path in vhdx:
        key = str(path)
        info = vhdx_info_now.get(key)
        base = int(vhdx_base.get(key, 0))
        alloc_base = int(vhdx_alloc_base.get(key, 0))
        if info is None:
            vhdx_unknown = True
            vhdx_entries.append({
                "path": key,
                "size_bytes": None,
                "baseline_bytes": base,
                "growth_bytes": None,
                "allocated_bytes": None,
                "allocated_baseline_bytes": alloc_base,
                "allocated_growth_bytes": None,
                "error": "vhdx_unreadable",
            })
            continue
        size, allocated = info
        growth = max(0, size - base)
        alloc_growth = max(0, allocated - alloc_base)
        if vhdx_total is not None:
            vhdx_total += size
        if vhdx_growth_total is not None:
            vhdx_growth_total += growth
        if vhdx_alloc_total is not None:
            vhdx_alloc_total += allocated
        if vhdx_alloc_growth_total is not None:
            vhdx_alloc_growth_total += alloc_growth
        vhdx_entries.append({
            "path": key,
            "size_bytes": size,
            "baseline_bytes": base,
            "growth_bytes": growth,
            "allocated_bytes": allocated,
            "allocated_baseline_bytes": alloc_base,
            "allocated_growth_bytes": alloc_growth,
        })
    if vhdx_unknown:
        vhdx_total = None
        vhdx_growth_total = None
        vhdx_alloc_total = None
        vhdx_alloc_growth_total = None
    if baseline is None:
        vhdx_base = {entry["path"]: entry["size_bytes"] for entry in vhdx_entries}
        vhdx_alloc_base = {entry["path"]: entry["allocated_bytes"] for entry in vhdx_entries}
    guest: dict[str, Any] = {
        "present": False,
        "required": bool(require_guest_metrics),
        "ready": False,
        "degraded": False,
        "channel_error": None,
        "guest_free_bytes": None,
        "guest_run_bytes": None,
        "guest_growth_bytes": None,
        "guest_baseline_run_bytes": None,
        "guest_baseline_free_bytes": None,
        "age_ms": None,
        "error": None,
        "distro_state": None,
    }
    if guest_metrics_file is not None:
        try:
            metrics = read_guest_metrics(guest_metrics_file, policy, limits)
            guest["present"] = True
            guest["ready"] = bool(metrics["ready"])
            guest["age_ms"] = metrics["age_ms"]
            guest["error"] = metrics.get("error")
            guest["distro_state"] = metrics.get("distro_state")
            if metrics["ready"]:
                free_b = int(metrics["guest_free_bytes"])
                run_b = int(metrics["guest_run_bytes"])
                if baseline is None:
                    if allow_guest_pending:
                        guest_baseline = {"free_bytes": free_b, "run_bytes": run_b}
                    else:
                        raise MonitorError("guest metrics baseline unavailable at preflight")
                elif guest_baseline is None:
                    if allow_guest_pending:
                        guest_baseline = {"free_bytes": free_b, "run_bytes": run_b}
                    else:
                        guest_baseline = {"free_bytes": free_b, "run_bytes": run_b}
                    if baseline is not None:
                        baseline["guest"] = guest_baseline
                guest["guest_free_bytes"] = free_b
                guest["guest_run_bytes"] = run_b
                guest["guest_baseline_run_bytes"] = int(guest_baseline["run_bytes"])
                guest["guest_baseline_free_bytes"] = int(guest_baseline["free_bytes"])
                guest["guest_growth_bytes"] = max(0, run_b - int(guest_baseline["run_bytes"]))
        except MonitorError as exc:
            if baseline is None and not (allow_guest_pending and not guest_metrics_file.exists()):
                raise
            # Recoverable channel degradation: keep sampling host/VHDX/artifact
            # and record the guest channel as unknown/degraded explicitly.
            guest["degraded"] = True
            guest["channel_error"] = f"{type(exc).__name__}: {exc}"
            guest["error"] = guest["channel_error"]
            degraded_channels.append({"channel": "guest_metrics", "state": "unknown", "error": guest["channel_error"]})
    elif require_guest_metrics:
        raise ConfigError("--require-guest-metrics requires --guest-metrics-file")

    scan_done = time.monotonic()
    interval_ms = None if prev_start_mono is None else round((start_mono - prev_start_mono) * 1000.0, 3)
    sample: dict[str, Any] = {
        "seq": seq,
        "t_utc": t_utc,
        "mono_start": round(start_mono, 6),
        "elapsed_ms": 0 if baseline is None else None,
        "sample_interval_ms": interval_ms,
        "scan_duration_ms": round((scan_done - start_mono) * 1000.0, 3),
        "free_bytes": free_bytes,
        "free_baseline_bytes": free_baseline,
        "free_consumed_bytes": max(0, free_baseline - free_bytes) if free_bytes is not None and free_baseline is not None else None,
        "free_error": free_error,
        "artifact_total_bytes": artifact_total,
        "artifact_baseline_bytes": artifact_baseline,
        "artifact_new_bytes": max(0, artifact_total - artifact_baseline) if artifact_total is not None and artifact_baseline is not None else None,
        "artifact_roots": artifact_roots,
        "vhdx_total_bytes": vhdx_total,
        "vhdx_total_growth_bytes": vhdx_growth_total,
        "vhdx_total_allocated_bytes": vhdx_alloc_total,
        "vhdx_total_allocated_growth_bytes": vhdx_alloc_growth_total,
        "vhdx": vhdx_entries,
        "guest": guest,
        "guest_ready": guest["ready"],
        "guest_distro_state": guest.get("distro_state"),
        "guest_free_bytes": guest["guest_free_bytes"],
        "guest_run_bytes": guest["guest_run_bytes"],
        "guest_growth_bytes": guest["guest_growth_bytes"],
        "guest_baseline_run_bytes": guest["guest_baseline_run_bytes"],
        "degraded_channels": degraded_channels,
    }
    baseline_dict = {
        "free_bytes": free_baseline,
        "artifact_total_bytes": artifact_baseline,
        "vhdx": {e["path"]: int(vhdx_base[e["path"]]) for e in vhdx_entries},
        "vhdx_allocated": {e["path"]: int(vhdx_alloc_base[e["path"]]) for e in vhdx_entries},
        "guest": guest_baseline,
    }
    return sample, baseline_dict


def evaluate_metrics(sample: dict[str, Any], limits: Limits) -> list[dict[str, Any]]:
    """Return hard/reserve breaches; reserve thresholds fire before hard limits."""
    breaches: list[dict[str, Any]] = []
    free_raw = sample.get("free_bytes")
    if free_raw is not None:
        free = int(free_raw)
        free_floor = int(limits.host_free_hard_floor_bytes)
        free_reserve_trigger = free_floor + int(limits.host_free_reserve_bytes)
        if free < free_floor:
            breaches.append({"metric": "host_free_bytes", "kind": "hard_floor", "value": free, "limit": free_floor, "threshold": free_floor})
        elif free < free_reserve_trigger:
            breaches.append({"metric": "host_free_bytes", "kind": "reserve", "value": free, "limit": free_floor, "threshold": free_reserve_trigger})

    art_total_raw = sample.get("artifact_total_bytes")
    art_new_raw = sample.get("artifact_new_bytes")
    art_hard = int(limits.artifact_hard_max_bytes)
    art_trigger = art_hard - int(limits.artifact_reserve_bytes)
    for metric, raw in (("artifact_total_bytes", art_total_raw), ("artifact_new_bytes", art_new_raw)):
        if raw is None:
            continue
        value = int(raw)
        if value > art_hard:
            breaches.append({"metric": metric, "kind": "hard_max", "value": value, "limit": art_hard, "threshold": art_hard})
        elif value > art_trigger:
            breaches.append({"metric": metric, "kind": "reserve", "value": value, "limit": art_hard, "threshold": art_trigger})

    vhdx_hard = int(limits.vhdx_growth_hard_max_bytes)
    vhdx_trigger = vhdx_hard - int(limits.vhdx_reserve_bytes)
    for entry in sample.get("vhdx", []):
        growth_raw = entry.get("growth_bytes")
        if growth_raw is not None:
            growth = int(growth_raw)
            if growth > vhdx_hard:
                breaches.append({"metric": f"vhdx_growth:{entry['path']}", "kind": "hard_max", "value": growth, "limit": vhdx_hard, "threshold": vhdx_hard})
            elif growth > vhdx_trigger:
                breaches.append({"metric": f"vhdx_growth:{entry['path']}", "kind": "reserve", "value": growth, "limit": vhdx_hard, "threshold": vhdx_trigger})
        alloc_raw = entry.get("allocated_growth_bytes")
        if alloc_raw is not None:
            alloc_growth = int(alloc_raw)
            if alloc_growth > vhdx_hard:
                breaches.append({"metric": f"vhdx_allocated_growth:{entry['path']}", "kind": "hard_max", "value": alloc_growth, "limit": vhdx_hard, "threshold": vhdx_hard})
            elif alloc_growth > vhdx_trigger:
                breaches.append({"metric": f"vhdx_allocated_growth:{entry['path']}", "kind": "reserve", "value": alloc_growth, "limit": vhdx_hard, "threshold": vhdx_trigger})
        size_raw = entry.get("size_bytes")
        if limits.vhdx_absolute_hard_max_bytes is not None and size_raw is not None:
            abs_hard = int(limits.vhdx_absolute_hard_max_bytes)
            abs_trigger = abs_hard - int(limits.vhdx_reserve_bytes)
            size = int(size_raw)
            if size > abs_hard:
                breaches.append({"metric": f"vhdx_size:{entry['path']}", "kind": "hard_max", "value": size, "limit": abs_hard, "threshold": abs_hard})
            elif size > abs_trigger:
                breaches.append({"metric": f"vhdx_size:{entry['path']}", "kind": "reserve", "value": size, "limit": abs_hard, "threshold": abs_trigger})

    guest = sample.get("guest") or {}
    if guest.get("ready"):
        gfree = int(guest["guest_free_bytes"])
        gfloor = int(limits.guest_free_hard_floor_bytes)
        gtrigger = gfloor + int(limits.guest_free_reserve_bytes)
        if gfree < gfloor:
            breaches.append({"metric": "guest_free_bytes", "kind": "hard_floor", "value": gfree, "limit": gfloor, "threshold": gfloor})
        elif gfree < gtrigger:
            breaches.append({"metric": "guest_free_bytes", "kind": "reserve", "value": gfree, "limit": gfloor, "threshold": gtrigger})
        ggrowth = int(guest.get("guest_growth_bytes") or 0)
        ghard = int(limits.guest_growth_hard_max_bytes)
        gtrigger2 = ghard - int(limits.guest_growth_reserve_bytes)
        if ggrowth > ghard:
            breaches.append({"metric": "guest_growth_bytes", "kind": "hard_max", "value": ggrowth, "limit": ghard, "threshold": ghard})
        elif ggrowth > gtrigger2:
            breaches.append({"metric": "guest_growth_bytes", "kind": "reserve", "value": ggrowth, "limit": ghard, "threshold": gtrigger2})
    return breaches


_HARD_KINDS = {"hard_floor", "hard_max"}
_KIND_RANK = {"hard_floor": 3, "hard_max": 3, "reserve": 2, "unknown": 1}


def breach_rank(breach: dict[str, Any]) -> tuple[int, float, float]:
    kind = str(breach.get("kind") or "unknown")
    limit = float(breach.get("limit") or 0.0)
    value = float(breach.get("value") or 0.0)
    ratio = (value / limit) if limit > 0 else 0.0
    return (_KIND_RANK.get(kind, 0), ratio, value)


def select_hardest_breach(breaches: list[dict[str, Any]]) -> Optional[dict[str, Any]]:
    if not breaches:
        return None
    return max(breaches, key=breach_rank)


def is_monitor_stale(now_mono: float, last_success_mono: float, limits: Limits) -> bool:
    return (now_mono - last_success_mono) * 1000.0 > float(limits.max_sample_gap_ms)


class Evidence:
    """Bounded asynchronous evidence sink.

    File opens/writes/fsyncs happen on a daemon writer thread.  Controller and
    monitor only enqueue non-blocking records; queue overflow or a writer error
    sets an evidence failure that the controller treats as monitor loss.  A
    blocked F: writer can delay evidence but cannot hold a controller lock or
    block child-stop/rollback cleanup.
    """

    def __init__(self, log_dir: Path, max_queue: int = 4096):
        self.log_dir = log_dir
        self.ts_path = log_dir / "timeseries.jsonl"
        self.ev_path = log_dir / "events.jsonl"
        self._queue: "queue.Queue[Optional[tuple[str, str]]]" = queue.Queue(maxsize=max_queue)
        self._error: Optional[str] = None
        self._lock = threading.Lock()
        self._closed = False
        self._thread = threading.Thread(target=self._writer, name="f-watchdog-evidence", daemon=True)
        self._thread.start()

    @property
    def error(self) -> Optional[str]:
        with self._lock:
            return self._error

    def failure_reason(self) -> Optional[str]:
        return self.error

    def _set_error(self, message: str) -> None:
        with self._lock:
            if self._error is None:
                self._error = message

    def _enqueue(self, kind: str, line: str) -> bool:
        if self._closed:
            return False
        if self.error is not None:
            return False
        try:
            self._queue.put_nowait((kind, line))
            return True
        except queue.Full:
            self._set_error("evidence_queue_full")
            return False

    def _writer(self) -> None:
        ts_fh = ev_fh = None
        try:
            ts_fh = open(self.ts_path, "a", encoding="utf-8")
            ev_fh = open(self.ev_path, "a", encoding="utf-8")
            while True:
                item = self._queue.get()
                if item is None:
                    break
                kind, line = item
                fh = ev_fh if kind == "event" else ts_fh
                fh.write(line)
                fh.flush()
                os.fsync(fh.fileno())
        except Exception as exc:
            self._set_error(f"evidence_writer_error: {type(exc).__name__}: {exc}")
        finally:
            for fh in (ts_fh, ev_fh):
                if fh is not None:
                    try:
                        fh.flush()
                        os.fsync(fh.fileno())
                    except Exception:
                        pass
                    try:
                        fh.close()
                    except Exception:
                        pass

    def close(self, timeout: float = 1.0) -> bool:
        self._closed = True
        try:
            self._queue.put_nowait(None)
        except queue.Full:
            self._set_error("evidence_queue_full_on_close")
        self._thread.join(timeout=max(0.0, timeout))
        if self._thread.is_alive():
            self._set_error("evidence_writer_close_timeout")
            return False
        return self.error is None

    def event(self, kind: str, **fields: Any) -> bool:
        record = {"t_utc": utc_now(), "mono": round(time.monotonic(), 6), "event": kind}
        record.update(fields)
        return self._enqueue("event", json_line(record) + "\n")

    def sample(self, sample: dict[str, Any], breaches: list[dict[str, Any]]) -> bool:
        record = dict(sample)
        record["breaches"] = breaches
        return self._enqueue("sample", json_line(record) + "\n")


def safe_evidence_event(evidence: Optional[Evidence], fallback_error: Optional[list[Any]], kind: str, **fields: Any) -> bool:
    if evidence is None:
        return False
    try:
        ok = evidence.event(kind, **fields)
        if not ok and fallback_error is not None:
            fallback_error.append(evidence.error or "evidence write failed")
        return bool(ok)
    except Exception as exc:
        if fallback_error is not None:
            fallback_error.append(f"event_error:{type(exc).__name__}:{exc}")
        try:
            evidence._set_error(f"event_exception:{type(exc).__name__}:{exc}")
        except Exception:
            pass
        return False


def safe_evidence_sample(evidence: Optional[Evidence], fallback_error: Optional[list[Any]], sample: dict[str, Any], breaches: list[dict[str, Any]]) -> bool:
    if evidence is None:
        return False
    try:
        ok = evidence.sample(sample, breaches)
        if not ok and fallback_error is not None:
            fallback_error.append(evidence.error or "evidence write failed")
        return bool(ok)
    except Exception as exc:
        if fallback_error is not None:
            fallback_error.append(f"sample_error:{type(exc).__name__}:{exc}")
        try:
            evidence._set_error(f"sample_exception:{type(exc).__name__}:{exc}")
        except Exception:
            pass
        return False


class Heartbeat:
    """Independent liveness thread; stale/blocked heartbeat is detected by the
    outer supervisor, not by the controller."""

    def __init__(self, path: Path, state: dict[str, Any], state_lock: threading.Lock, interval_s: float = 0.2):
        self.path = path
        self._state = state
        self._lock = state_lock
        self._interval = max(0.05, min(0.25, interval_s))
        self._stop = threading.Event()
        self._error: Optional[str] = None
        self._thread = threading.Thread(target=self._run, name="f-watchdog-heartbeat", daemon=True)
        self._thread.start()

    def _run(self) -> None:
        while not self._stop.is_set():
            try:
                with self._lock:
                    snap = dict(self._state)
                payload = {
                    "schema": SCHEMA,
                    "pid": os.getpid(),
                    "mono": round(time.monotonic(), 6),
                    "t_utc": utc_now(),
                    "phase": snap.get("phase"),
                    "child": snap.get("child"),
                }
                tmp = self.path.with_name(self.path.name + f".tmp.{os.getpid()}")
                with open(tmp, "w", encoding="utf-8") as fh:
                    fh.write(json_line(payload) + "\n")
                    fh.flush()
                os.replace(tmp, self.path)
            except Exception as exc:
                self._error = f"{type(exc).__name__}: {exc}"
            self._stop.wait(self._interval)

    def stop(self, timeout: float = 0.5) -> None:
        self._stop.set()
        self._thread.join(timeout=timeout)


def _proc_stat(pid: int) -> Optional[tuple[str, int, int, int]]:
    try:
        with open(f"/proc/{pid}/stat", "r", encoding="utf-8") as fh:
            text = fh.read()
    except OSError:
        return None
    try:
        rest = text.rsplit(")", 1)[1].strip().split()
        state = rest[0]
        ppid = int(rest[1])
        pgrp = int(rest[2])
        starttime = int(rest[19])
        return state, ppid, pgrp, starttime
    except (IndexError, ValueError):
        return None


def proc_is_alive(pid: int, starttime: Optional[int] = None) -> bool:
    info = _proc_stat(pid)
    if info is None:
        return False
    state, _ppid, _pgrp, st = info
    if state == "Z":
        return False
    if starttime is not None and st != starttime:
        return False
    return True


def collect_descendants(root_pid: int) -> list[tuple[int, int]]:
    all_procs: dict[int, tuple[int, int]] = {}
    try:
        names = os.listdir("/proc")
    except OSError:
        return []
    for name in names:
        if not name.isdigit():
            continue
        pid = int(name)
        info = _proc_stat(pid)
        if info is None:
            continue
        state, ppid, _pgrp, starttime = info
        if state == "Z":
            continue
        all_procs[pid] = (ppid, starttime)
    children: dict[int, list[int]] = {}
    for pid, (ppid, _st) in all_procs.items():
        children.setdefault(ppid, []).append(pid)
    out: list[tuple[int, int]] = []
    seen: set[int] = set()
    stack = [root_pid]
    while stack:
        parent = stack.pop()
        for child in children.get(parent, []):
            if child in seen:
                continue
            seen.add(child)
            st = all_procs[child][1]
            out.append((child, st))
            stack.append(child)
    return out


def enable_child_subreaper() -> None:
    try:
        libc = ctypes.CDLL(None, use_errno=True)
        libc.prctl(36, 1, 0, 0, 0)  # PR_SET_CHILD_SUBREAPER
    except Exception:
        pass


def collect_stage_descendants(baseline_desc: dict[int, int]) -> list[tuple[int, int]]:
    out = []
    for pid, st in collect_descendants(os.getpid()):
        if pid not in baseline_desc:
            out.append((pid, st))
    return out


def terminate_child_process_tree(
    child: subprocess.Popen[bytes],
    grace_ms: int,
    extra_tracked: Optional[list[tuple[int, int]]] = None,
) -> dict[str, Any]:
    started = utc_now()
    t0 = time.monotonic()
    pid = int(child.pid)
    pgid = pid
    tracked: dict[int, int] = {pid: 0}
    info = _proc_stat(pid)
    if info is not None:
        tracked[pid] = info[3]
    for dpid, dstart in collect_descendants(pid):
        tracked[dpid] = dstart
    for epid, estart in extra_tracked or []:
        if epid != os.getpid():
            tracked.setdefault(epid, estart)
    term_sent: list[int] = []
    kill_sent: list[int] = []
    try:
        os.killpg(pgid, signal.SIGTERM)
        term_sent.append(-pgid)
    except ProcessLookupError:
        pass
    except OSError:
        pass
    for tpid, tstart in list(tracked.items()):
        if tpid == pid or not proc_is_alive(tpid, tstart):
            continue
        try:
            os.kill(tpid, signal.SIGTERM)
            term_sent.append(tpid)
        except (ProcessLookupError, PermissionError):
            pass
    grace_s = max(0.0, grace_ms / 1000.0)
    deadline = time.monotonic() + grace_s
    while time.monotonic() < deadline:
        # Catch descendants that moved to the watchdog via subreaper.
        for dpid, dstart in collect_descendants(os.getpid()):
            if dpid != os.getpid() and dpid not in tracked:
                tracked[dpid] = dstart
        if child.poll() is not None:
            alive = [p for p, st in tracked.items() if p != pid and proc_is_alive(p, st)]
            if not alive:
                break
        time.sleep(0.02)
    for dpid, dstart in collect_descendants(os.getpid()):
        if dpid != os.getpid():
            tracked.setdefault(dpid, dstart)
    alive = [p for p, st in tracked.items() if (p == pid and child.poll() is None) or (p != pid and proc_is_alive(p, st))]
    if alive:
        try:
            os.killpg(pgid, signal.SIGKILL)
            kill_sent.append(-pgid)
        except ProcessLookupError:
            pass
        except OSError:
            pass
        for tpid, tstart in list(tracked.items()):
            if tpid == pid:
                continue
            if proc_is_alive(tpid, tstart):
                try:
                    os.kill(tpid, signal.SIGKILL)
                    kill_sent.append(tpid)
                except (ProcessLookupError, PermissionError):
                    pass
        kill_deadline = time.monotonic() + 1.0
        while time.monotonic() < kill_deadline:
            if child.poll() is not None and not [p for p, st in tracked.items() if p != pid and proc_is_alive(p, st)]:
                break
            time.sleep(0.02)
    try:
        child.wait(timeout=1.0)
    except subprocess.TimeoutExpired:
        try:
            os.kill(pid, signal.SIGKILL)
            kill_sent.append(pid)
        except OSError:
            pass
        try:
            child.wait(timeout=0.5)
        except subprocess.TimeoutExpired:
            pass
    survivors = []
    for tpid, tstart in tracked.items():
        if tpid == pid:
            if child.poll() is None:
                survivors.append({"pid": tpid, "starttime": tstart})
        elif proc_is_alive(tpid, tstart):
            survivors.append({"pid": tpid, "starttime": tstart})
    return {
        "pid": pid,
        "pgid": pgid,
        "started_utc": started,
        "finished_utc": utc_now(),
        "duration_ms": round((time.monotonic() - t0) * 1000.0, 3),
        "tracked_pids": [{"pid": p, "starttime": st} for p, st in tracked.items()],
        "term_signals": term_sent,
        "kill_signals": kill_sent,
        "exit_code": child.poll(),
        "survivors": survivors,
        "stopped": child.poll() is not None and not survivors,
    }


def stop_owned_pids(pids: list[tuple[int, int]], grace_ms: int = 2000) -> dict[str, Any]:
    term_sent: list[int] = []
    kill_sent: list[int] = []
    tracked = {pid: st for pid, st in pids if pid != os.getpid()}
    for pid, st in list(tracked.items()):
        if proc_is_alive(pid, st):
            try:
                os.kill(pid, signal.SIGTERM)
                term_sent.append(pid)
            except (ProcessLookupError, PermissionError):
                pass
    deadline = time.monotonic() + max(0.0, grace_ms / 1000.0)
    while time.monotonic() < deadline:
        if not any(proc_is_alive(p, st) for p, st in tracked.items()):
            break
        time.sleep(0.02)
    for pid, st in list(tracked.items()):
        if proc_is_alive(pid, st):
            try:
                os.kill(pid, signal.SIGKILL)
                kill_sent.append(pid)
            except (ProcessLookupError, PermissionError):
                pass
    kill_deadline = time.monotonic() + 1.0
    while time.monotonic() < kill_deadline:
        if not any(proc_is_alive(p, st) for p, st in tracked.items()):
            break
        time.sleep(0.02)
    survivors = [{"pid": p, "starttime": st} for p, st in tracked.items() if proc_is_alive(p, st)]
    return {
        "term_signals": term_sent,
        "kill_signals": kill_sent,
        "survivors": survivors,
        "stopped": not survivors,
    }


def run_hook(kind: str, cmd: Optional[list[str]], timeout_ms: int, log_dir: Path, cwd: Path) -> dict[str, Any]:
    """Bounded shell-free hook runner.  Never raises; a post-Popen exception or
    timeout still kills the hook process group and records failure."""
    result: dict[str, Any] = {
        "kind": kind,
        "configured": cmd is not None,
        "executed": False,
        "command": cmd,
        "success": True,
        "exit_code": None,
        "timed_out": False,
        "started_utc": None,
        "finished_utc": None,
        "duration_ms": None,
        "stdout_path": str(log_dir / f"{kind}-command.stdout"),
        "stderr_path": str(log_dir / f"{kind}-command.stderr"),
        "stdout_bytes": 0,
        "stderr_bytes": 0,
        "stdout_sha256": None,
        "stderr_sha256": None,
    }
    if cmd is None:
        result["executed"] = False
        result["skipped_reason"] = "not_configured"
        safe_write_json(log_dir / f"{kind}.json", result)
        return result
    proc: Optional[subprocess.Popen[bytes]] = None
    out_path = log_dir / f"{kind}-command.stdout"
    err_path = log_dir / f"{kind}-command.stderr"
    started = utc_now()
    t0 = time.monotonic()
    timed_out = False
    try:
        with open(out_path, "wb") as out_fh, open(err_path, "wb") as err_fh:
            try:
                proc = subprocess.Popen(
                    cmd, cwd=str(cwd), stdout=out_fh, stderr=err_fh,
                    stdin=subprocess.DEVNULL, start_new_session=True,
                )
            except OSError as exc:
                err_fh.write(f"spawn failed: {exc}\n".encode())
                err_fh.flush()
                rc = 127
            else:
                result["executed"] = True
                try:
                    rc = proc.wait(timeout=max(0.001, timeout_ms / 1000.0))
                except subprocess.TimeoutExpired:
                    timed_out = True
                    try:
                        os.killpg(int(proc.pid), signal.SIGTERM)
                    except OSError:
                        pass
                    try:
                        rc = proc.wait(timeout=1.0)
                    except subprocess.TimeoutExpired:
                        try:
                            os.killpg(int(proc.pid), signal.SIGKILL)
                        except OSError:
                            pass
                        try:
                            rc = proc.wait(timeout=1.0)
                        except subprocess.TimeoutExpired:
                            rc = None
            result.update({
                "executed": True,
                "started_utc": started,
                "finished_utc": utc_now(),
                "duration_ms": round((time.monotonic() - t0) * 1000.0, 3),
                "exit_code": rc,
                "timed_out": timed_out,
                "success": (not timed_out) and rc == 0,
            })
            result["stdout_bytes"] = out_path.stat().st_size if out_path.exists() else 0
            result["stderr_bytes"] = err_path.stat().st_size if err_path.exists() else 0
            result["stdout_sha256"] = sha256_file(out_path) if out_path.exists() else None
            result["stderr_sha256"] = sha256_file(err_path) if err_path.exists() else None
    except Exception as exc:
        result["success"] = False
        result["error"] = f"{type(exc).__name__}: {exc}"
        result["executed"] = True
    finally:
        if proc is not None:
            if proc.poll() is None:
                try:
                    os.killpg(int(proc.pid), signal.SIGKILL)
                except OSError:
                    pass
                try:
                    proc.wait(timeout=1.0)
                except Exception:
                    pass
            result["exit_code"] = proc.poll()
            if proc.poll() is None:
                result["success"] = False
                result["error"] = (result.get("error") or "") + " hook_process_still_alive"
            elif timed_out or proc.poll() != 0:
                result["success"] = False
        result.setdefault("finished_utc", utc_now())
        if result.get("duration_ms") is None:
            result["duration_ms"] = round((time.monotonic() - t0) * 1000.0, 3)
        if result.get("executed") and result.get("exit_code") is None and "error" in result:
            result["success"] = False
        safe_write_json(log_dir / f"{kind}.json", result)
    return result


class Peaks:
    def __init__(self) -> None:
        self.data: dict[str, Any] = {}

    def update(self, sample: dict[str, Any]) -> None:
        if not self.data:
            guest = sample.get("guest") or {}
            self.data = {
                "free_initial_bytes": int(sample["free_bytes"]),
                "free_min_bytes": int(sample["free_bytes"]),
                "free_max_bytes": int(sample["free_bytes"]),
                "free_consumed_peak_bytes": 0,
                "artifact_total_peak_bytes": int(sample["artifact_total_bytes"]),
                "artifact_new_peak_bytes": int(sample["artifact_new_bytes"]),
                "vhdx_total_size_peak_bytes": int(sample["vhdx_total_bytes"]),
                "vhdx_total_growth_peak_bytes": int(sample["vhdx_total_growth_bytes"]),
                "vhdx_total_allocated_peak_bytes": int(sample.get("vhdx_total_allocated_bytes", 0)),
                "vhdx_total_allocated_growth_peak_bytes": int(sample.get("vhdx_total_allocated_growth_bytes", 0)),
                "vhdx": {},
                "guest_free_min_bytes": guest.get("guest_free_bytes") if guest.get("ready") else None,
                "guest_growth_peak_bytes": int(guest.get("guest_growth_bytes") or 0) if guest.get("ready") else None,
                "sample_count": 0,
                "max_sample_interval_ms": None,
                "max_scan_duration_ms": 0.0,
            }
        d = self.data
        if sample.get("free_bytes") is not None:
            free = int(sample["free_bytes"])
            d["free_min_bytes"] = min(int(d["free_min_bytes"]), free)
            d["free_max_bytes"] = max(int(d["free_max_bytes"]), free)
            d["free_consumed_peak_bytes"] = max(int(d["free_consumed_peak_bytes"]), max(0, int(d["free_initial_bytes"]) - free))
        if sample.get("artifact_total_bytes") is not None:
            d["artifact_total_peak_bytes"] = max(int(d["artifact_total_peak_bytes"]), int(sample["artifact_total_bytes"]))
        if sample.get("artifact_new_bytes") is not None:
            d["artifact_new_peak_bytes"] = max(int(d["artifact_new_peak_bytes"]), int(sample["artifact_new_bytes"]))
        if sample.get("vhdx_total_bytes") is not None:
            d["vhdx_total_size_peak_bytes"] = max(int(d["vhdx_total_size_peak_bytes"]), int(sample["vhdx_total_bytes"]))
        if sample.get("vhdx_total_growth_bytes") is not None:
            d["vhdx_total_growth_peak_bytes"] = max(int(d["vhdx_total_growth_peak_bytes"]), int(sample["vhdx_total_growth_bytes"]))
        if sample.get("vhdx_total_allocated_bytes") is not None:
            d["vhdx_total_allocated_peak_bytes"] = max(int(d["vhdx_total_allocated_peak_bytes"]), int(sample["vhdx_total_allocated_bytes"]))
        if sample.get("vhdx_total_allocated_growth_bytes") is not None:
            d["vhdx_total_allocated_growth_peak_bytes"] = max(int(d["vhdx_total_allocated_growth_peak_bytes"]), int(sample["vhdx_total_allocated_growth_bytes"]))
        for entry in sample.get("vhdx", []):
            key = entry["path"]
            if entry.get("size_bytes") is None or entry.get("growth_bytes") is None:
                d["vhdx"].setdefault(key, {
                    "baseline_bytes": int(entry.get("baseline_bytes", 0)),
                    "size_min_bytes": None, "size_max_bytes": None, "growth_peak_bytes": None,
                    "size_last_bytes": None, "growth_last_bytes": None,
                    "allocated_baseline_bytes": int(entry.get("allocated_baseline_bytes", 0)),
                    "allocated_growth_peak_bytes": None, "allocated_last_bytes": None,
                })
                continue
            size = int(entry["size_bytes"]); growth = int(entry["growth_bytes"])
            v = d["vhdx"].setdefault(key, {
                "baseline_bytes": int(entry["baseline_bytes"]),
                "size_min_bytes": size, "size_max_bytes": size, "growth_peak_bytes": growth,
                "size_last_bytes": size, "growth_last_bytes": growth,
                "allocated_baseline_bytes": int(entry.get("allocated_baseline_bytes", 0)),
                "allocated_growth_peak_bytes": int(entry.get("allocated_growth_bytes") or 0),
                "allocated_last_bytes": int(entry.get("allocated_bytes") or 0),
            })
            if v.get("size_min_bytes") is not None:
                v["size_min_bytes"] = min(int(v["size_min_bytes"]), size)
                v["size_max_bytes"] = max(int(v["size_max_bytes"]), size)
                v["growth_peak_bytes"] = max(int(v["growth_peak_bytes"]), growth)
            else:
                v["size_min_bytes"] = size; v["size_max_bytes"] = size; v["growth_peak_bytes"] = growth
            v["size_last_bytes"] = size
            v["growth_last_bytes"] = growth
            if entry.get("allocated_growth_bytes") is not None:
                if v.get("allocated_growth_peak_bytes") is not None:
                    v["allocated_growth_peak_bytes"] = max(int(v["allocated_growth_peak_bytes"]), int(entry["allocated_growth_bytes"]))
                else:
                    v["allocated_growth_peak_bytes"] = int(entry["allocated_growth_bytes"])
            if entry.get("allocated_bytes") is not None:
                v["allocated_last_bytes"] = int(entry["allocated_bytes"])
        guest = sample.get("guest") or {}
        if guest.get("ready"):
            gfree = int(guest["guest_free_bytes"])
            gfound = int(guest.get("guest_growth_bytes") or 0)
            if d["guest_free_min_bytes"] is None:
                d["guest_free_min_bytes"] = gfree
            else:
                d["guest_free_min_bytes"] = min(int(d["guest_free_min_bytes"]), gfree)
            if d["guest_growth_peak_bytes"] is None:
                d["guest_growth_peak_bytes"] = gfound
            else:
                d["guest_growth_peak_bytes"] = max(int(d["guest_growth_peak_bytes"]), gfound)
        interval = sample.get("sample_interval_ms")
        if interval is not None:
            prev = d["max_sample_interval_ms"]
            d["max_sample_interval_ms"] = float(interval) if prev is None else max(float(prev), float(interval))
        d["max_scan_duration_ms"] = max(float(d["max_scan_duration_ms"]), float(sample.get("scan_duration_ms") or 0.0))
        d["sample_count"] = int(d["sample_count"]) + 1


def build_args() -> argparse.Namespace:
    p = argparse.ArgumentParser(description="F:-only external watchdog for bounded R8a T3 actions")
    p.add_argument("--f-root", default="/mnt/f", help="F: mount root; every persisted/monitored path must resolve under it")
    p.add_argument("--log-dir", required=True)
    p.add_argument("--state-file", default=None)
    p.add_argument("--cancel-file", default=None)
    p.add_argument("--command-json", required=True, help="JSON argv array for bounded command")
    p.add_argument("--stop-command-json", default=None, help="JSON argv array; freezes/stops test-owned API/process work outside child tree")
    p.add_argument("--rollback-command-json", default=None, help="JSON argv array; ordered owned cleanup/rollback hook")
    p.add_argument("--require-hooks", action="store_true", help="fail config unless stop and rollback hooks are supplied")
    p.add_argument("--vhdx", action="append", default=[], help="VHDX file to monitor (repeatable, required at least once)")
    p.add_argument("--artifact", action="append", default=[], help="artifact file/dir to monitor (repeatable, required at least once)")
    p.add_argument("--guest-metrics-file", default=None, help="F:-local JSON snapshot with guest free/run bytes")
    p.add_argument("--require-guest-metrics", action="store_true", help="require fresh ready guest metrics during the run")
    p.add_argument("--interval-ms", type=int, default=500)
    p.add_argument("--max-sample-gap-ms", type=int, default=1500)
    p.add_argument("--host-free-hard-floor-bytes", type=int, default=4 * 1024 ** 3)
    p.add_argument("--host-free-reserve-bytes", type=int, default=512 * 1024 ** 2)
    p.add_argument("--artifact-hard-max-bytes", type=int, default=4 * 1024 ** 3)
    p.add_argument("--artifact-reserve-bytes", type=int, default=256 * 1024 ** 2)
    p.add_argument("--vhdx-growth-hard-max-bytes", type=int, default=512 * 1024 ** 2)
    p.add_argument("--vhdx-reserve-bytes", type=int, default=64 * 1024 ** 2)
    p.add_argument("--vhdx-absolute-hard-max-bytes", type=int, default=None)
    p.add_argument("--guest-free-hard-floor-bytes", type=int, default=1024 ** 3)
    p.add_argument("--guest-free-reserve-bytes", type=int, default=256 * 1024 ** 2)
    p.add_argument("--guest-growth-hard-max-bytes", type=int, default=512 * 1024 ** 2)
    p.add_argument("--guest-growth-reserve-bytes", type=int, default=64 * 1024 ** 2)
    p.add_argument("--guest-metrics-max-age-ms", type=int, default=3000)
    p.add_argument("--guest-ready-grace-ms", type=int, default=120_000)
    p.add_argument("--run-id", default=None, help="run_id required to validate the R5 terminal marker")
    p.add_argument("--guest-stop-marker", default=None, help="F:-local one-shot R5 terminal marker written just before final distro termination")
    p.add_argument("--guest-restart-marker", default=None, help="F:-local marker written by the approved runner before a targeted distro restart; permits one bounded ready=false transition")
    p.add_argument("--guest-restart-timeout-ms", type=int, default=60_000)
    p.add_argument("--guest-restart-max-count", type=int, default=1)
    p.add_argument("--guest-stop-timeout-ms", type=int, default=60_000)
    p.add_argument("--stop-timeout-ms", type=int, default=10_000)
    p.add_argument("--rollback-timeout-ms", type=int, default=30_000)
    p.add_argument("--child-grace-ms", type=int, default=2_000)
    return p.parse_args()


def parse_args(argv: list[str]) -> argparse.Namespace:
    old = sys.argv
    sys.argv = [old[0]] + list(argv)
    try:
        return build_args()
    finally:
        sys.argv = old


def run_watchdog(args: argparse.Namespace) -> int:
    started_utc = utc_now()
    started_mono = time.monotonic()
    limits: Optional[Limits] = None
    policy: Optional[PathPolicy] = None
    log_dir: Optional[Path] = None
    state_file: Optional[Path] = None
    cancel_file: Optional[Path] = None
    command: Optional[list[str]] = None
    stop_cmd: Optional[list[str]] = None
    rollback_cmd: Optional[list[str]] = None
    vhdx_paths: list[Path] = []
    artifact_paths: list[Path] = []
    guest_metrics_file: Optional[Path] = None
    guest_stop_marker: Optional[Path] = None
    guest_restart_marker: Optional[Path] = None
    run_id: Optional[str] = args_run_id if (args_run_id := getattr(args, "run_id", None)) else None
    require_guest = False
    try:
        limits = validate_limits(args)
        policy = PathPolicy(args.f_root)
        command = parse_command_json(args.command_json, "--command-json", True)
        stop_cmd = parse_command_json(args.stop_command_json, "--stop-command-json", bool(args.require_hooks))
        rollback_cmd = parse_command_json(args.rollback_command_json, "--rollback-command-json", bool(args.require_hooks))
        if args.require_hooks and (stop_cmd is None or rollback_cmd is None):
            raise ConfigError("--require-hooks requires both stop and rollback commands")
        log_dir = policy.resolve(args.log_dir, "--log-dir")
        if log_dir.exists():
            raise ConfigError(f"--log-dir must not exist before creation: {log_dir}")
        state_file = policy.resolve(args.state_file, "--state-file") if args.state_file else (log_dir / "last-state.json")
        if state_file.exists():
            raise ConfigError(f"--state-file must not pre-exist: {state_file}")
        cancel_file = policy.resolve(args.cancel_file, "--cancel-file") if args.cancel_file else None
        if cancel_file is not None and cancel_file.exists():
            raise ConfigError("--cancel-file must not pre-exist: " + str(cancel_file))
        if not args.vhdx:
            raise ConfigError("at least one --vhdx is required")
        if not args.artifact:
            raise ConfigError("at least one --artifact is required")
        vhdx_paths = []
        seen_v: set[str] = set()
        for raw in args.vhdx:
            path = policy.resolve(raw, "--vhdx", must_exist=True, regular_file=True)
            if str(path) in seen_v:
                continue
            seen_v.add(str(path))
            vhdx_paths.append(path)
        require_guest = bool(args.require_guest_metrics)
        guest_metrics_file = policy.resolve(args.guest_metrics_file, "--guest-metrics-file") if args.guest_metrics_file else None
        if require_guest and guest_metrics_file is None:
            raise ConfigError("--require-guest-metrics requires --guest-metrics-file")
        if args.guest_stop_marker:
            if not args.run_id:
                raise ConfigError("--guest-stop-marker requires --run-id")
            guest_stop_marker = policy.resolve(args.guest_stop_marker, "--guest-stop-marker")
            if guest_stop_marker.exists():
                raise ConfigError(f"--guest-stop-marker must not pre-exist: {guest_stop_marker}")
        if args.guest_restart_marker:
            if not require_guest:
                raise ConfigError("--guest-restart-marker requires --require-guest-metrics")
            guest_restart_marker = policy.resolve(args.guest_restart_marker, "--guest-restart-marker")
            if guest_restart_marker.exists():
                raise ConfigError(f"--guest-restart-marker must not pre-exist: {guest_restart_marker}")
        log_dir.mkdir(parents=False, exist_ok=False)
        artifact_paths = []
        seen_a: set[str] = set()
        for raw in args.artifact:
            path = policy.resolve(raw, "--artifact", must_exist=True)
            if str(path) in seen_a:
                continue
            seen_a.add(str(path))
            artifact_paths.append(path)
    except ConfigError as exc:
        print(f"CONFIG_ERROR: {exc}", file=sys.stderr)
        return EXIT_CONFIG

    assert limits is not None and policy is not None and log_dir is not None and command is not None
    assert state_file is not None

    evidence = Evidence(log_dir)
    hb_state: dict[str, Any] = {"phase": "init", "child": None}
    hb_lock = threading.Lock()
    heartbeat = Heartbeat(log_dir / "heartbeat.json", hb_state, hb_lock, interval_s=limits.interval_ms / 1000.0)
    events: list[dict[str, Any]] = []
    peaks = Peaks()
    cancel_event = threading.Event()
    cancel_name = {"signal": None}
    evidence_errors: list[Any] = []

    def _signal_handler(signum: int, _frame: Any) -> None:
        cancel_name["signal"] = signal.Signals(signum).name
        cancel_event.set()

    old_int = signal.signal(signal.SIGINT, _signal_handler)
    old_term = signal.signal(signal.SIGTERM, _signal_handler)
    enable_child_subreaper()

    child: Optional[subprocess.Popen[bytes]] = None
    child_started = False
    baseline_desc: dict[int, int] = {}
    baseline: Optional[dict[str, Any]] = None
    child_out = child_err = None
    shared: Optional[dict[str, Any]] = None
    monitor_thread: Optional[threading.Thread] = None
    hooks_done = False
    stop_result: Optional[dict[str, Any]] = None
    rollback_result: Optional[dict[str, Any]] = None

    def set_hb(phase: str, child_info: Optional[dict[str, Any]] = None) -> None:
        with hb_lock:
            hb_state["phase"] = phase
            if child_info is not None:
                hb_state["child"] = child_info

    def finish(
        *,
        primary_reason: str,
        primary_code: int,
        child_info: dict[str, Any],
        stop_result: Optional[dict[str, Any]] = None,
        rollback_result: Optional[dict[str, Any]] = None,
        final_sample: Optional[dict[str, Any]] = None,
        final_breaches: Optional[list[dict[str, Any]]] = None,
        monitor_error: Optional[str] = None,
        extra: Optional[dict[str, Any]] = None,
    ) -> int:
        stop_failed = False
        if stop_result is not None:
            stop_failed = (not stop_result.get("success", True)) or bool(child_info.get("survivors"))
            if stop_result.get("configured") and not stop_result.get("success", False):
                stop_failed = True
        rollback_failed = bool(rollback_result is not None and rollback_result.get("configured") and not rollback_result.get("success", False))
        fatal_cleanup_errors = extra.get("fatal_cleanup_errors") if isinstance(extra, dict) else None
        cleanup_verified = bool(
            isinstance(stop_result, dict) and stop_result.get("success") is True
            and isinstance(rollback_result, dict) and rollback_result.get("success") is True
            and not stop_failed and not rollback_failed
            and not fatal_cleanup_errors
        )
        final_code = primary_code
        if stop_failed:
            final_code = EXIT_STOP_FAILED
        elif rollback_failed:
            final_code = EXIT_ROLLBACK_FAILED
        finished_utc = utc_now()
        summary = {
            "schema": SCHEMA,
            "run_id": log_dir.name,
            "started_utc": started_utc,
            "finished_utc": finished_utc,
            "duration_ms": round((time.monotonic() - started_mono) * 1000.0, 3),
            "status": STATUS_BY_CODE.get(final_code, "unknown"),
            "primary_reason": primary_reason,
            "primary_exit_code": primary_code,
            "final_exit_code": final_code,
            "exit_code": final_code,
            "config": {
                "f_root": str(policy.root),
                "log_dir": str(log_dir),
                "state_file": str(state_file),
                "cancel_file": str(cancel_file) if cancel_file else None,
                "command": command,
                "stop_command": stop_cmd,
                "rollback_command": rollback_cmd,
                "vhdx": [str(p) for p in vhdx_paths],
                "artifacts": [str(p) for p in artifact_paths],
                "guest_metrics_file": str(guest_metrics_file) if guest_metrics_file else None,
                "run_id": run_id,
                "guest_stop_marker": str(guest_stop_marker) if guest_stop_marker else None,
                "guest_stop_timeout_ms": limits.guest_stop_timeout_ms,
                "guest_restart_marker": str(guest_restart_marker) if guest_restart_marker else None,
                "guest_restart_timeout_ms": limits.guest_restart_timeout_ms,
                "guest_restart_max_count": limits.guest_restart_max_count,
                "require_guest_metrics": require_guest,
                "heartbeat_path": str(log_dir / "heartbeat.json"),
                "limits": dataclasses.asdict(limits),
            },
            "child": child_info,
            "peaks": peaks.data,
            "last_sample": final_sample,
            "final_breaches": final_breaches or [],
            "monitor_error": monitor_error,
            "stop": stop_result,
            "rollback": rollback_result,
            "timeseries_path": str(evidence.ts_path),
            "events_path": str(evidence.ev_path),
            "stop_failed": stop_failed,
            "rollback_failed": rollback_failed,
            "cleanup_verified": cleanup_verified,
            "evidence_error": evidence.error,
        }
        if extra:
            summary.update(extra)
        if shared is not None:
            try:
                with shared["lock"]:
                    summary["guest_restart"] = json.loads(json.dumps(shared.get("guest_restart")))
                    summary["guest_terminal"] = json.loads(json.dumps(shared.get("guest_terminal")))
                    summary["cleanup_sample_count"] = int(shared.get("cleanup_sample_count", 0))
            except Exception:
                summary["guest_restart"] = None
                summary["guest_terminal"] = None
                summary["cleanup_sample_count"] = 0
        safe_evidence_event(evidence, evidence_errors, "finished", final_exit_code=final_code, status=summary["status"], primary_reason=primary_reason)
        evidence.close(timeout=1.0)
        heartbeat.stop(timeout=0.5)
        safe_write_json(log_dir / "summary.json", summary)
        safe_write_json(state_file, {"finished": True, "summary": summary})
        try:
            with open(log_dir / "exit-code.txt", "w", encoding="utf-8") as fh:
                fh.write(f"{final_code}\n")
        except Exception:
            pass
        try:
            signal.signal(signal.SIGINT, old_int)
            signal.signal(signal.SIGTERM, old_term)
        except Exception:
            pass
        print(json.dumps({"schema": SCHEMA, "status": summary["status"], "primary_reason": primary_reason, "exit_code": final_code, "log_dir": str(log_dir)}, ensure_ascii=False))
        return final_code

    def run_cleanup_hooks() -> tuple[dict[str, Any], dict[str, Any]]:
        nonlocal hooks_done
        st = run_hook("stop", stop_cmd, limits.stop_timeout_ms, log_dir, policy.root)
        safe_evidence_event(evidence, evidence_errors, "stop_hook", result=st)
        rb = run_hook("rollback", rollback_cmd, limits.rollback_timeout_ms, log_dir, policy.root)
        safe_evidence_event(evidence, evidence_errors, "rollback_hook", result=rb)
        hooks_done = True
        return st, rb

    def final_sync_sample(seq: int, allow_pending: bool = False) -> tuple[Optional[dict[str, Any]], list[dict[str, Any]]]:
        try:
            smp, _ = take_sample(
                policy=policy, limits=limits, artifacts=artifact_paths, vhdx=vhdx_paths,
                baseline=baseline, seq=seq, prev_start_mono=None,
                guest_metrics_file=guest_metrics_file, require_guest_metrics=require_guest,
                allow_guest_pending=allow_pending,
            )
            br = evaluate_metrics(smp, limits)
            peaks.update(smp)
            safe_evidence_sample(evidence, evidence_errors, smp, br)
            return smp, br
        except Exception as exc:
            evidence._set_error(f"final_sample_error: {type(exc).__name__}: {exc}")
            return None, []

    try:
        set_hb("preflight")
        pre_sample, baseline = take_sample(
            policy=policy, limits=limits, artifacts=artifact_paths, vhdx=vhdx_paths,
            baseline=None, seq=1, prev_start_mono=None,
            guest_metrics_file=guest_metrics_file, require_guest_metrics=require_guest,
            allow_guest_pending=True,
        )
        pre_breaches = evaluate_metrics(pre_sample, limits)
        peaks.update(pre_sample)
        safe_evidence_sample(evidence, evidence_errors, pre_sample, pre_breaches)
        safe_evidence_event(evidence, evidence_errors, "preflight", baseline={k: baseline[k] for k in ("free_bytes", "artifact_total_bytes")}, vhdx=baseline["vhdx"], guest=baseline.get("guest"), breaches=pre_breaches)
        safe_write_json(state_file, {"finished": False, "phase": "preflight", "baseline": baseline, "peaks": peaks.data, "last_sample": pre_sample})
        if pre_breaches:
            reason = f"threshold_preflight:{pre_breaches[0]['metric']}:{pre_breaches[0]['kind']}"
            child_info = {"pid": None, "started": False, "exit_code": None, "survivors": []}
            no_stop = {"kind": "stop", "configured": stop_cmd is not None, "executed": False, "skipped_reason": "preflight_threshold_no_child", "success": True}
            no_rb = {"kind": "rollback", "configured": rollback_cmd is not None, "executed": False, "skipped_reason": "preflight_threshold_no_child", "success": True}
            safe_write_json(log_dir / "stop.json", no_stop)
            safe_write_json(log_dir / "rollback.json", no_rb)
            return finish(primary_reason=reason, primary_code=EXIT_THRESHOLD, child_info=child_info, stop_result=no_stop, rollback_result=no_rb, final_sample=pre_sample, final_breaches=pre_breaches)

        # Cancellation/evidence failure before Popen must prevent child start.
        pre_cancel_reason: Optional[str] = None
        pre_cancel_code: Optional[int] = None
        if cancel_event.is_set():
            pre_cancel_reason = f"cancelled_prestart:{cancel_name['signal'] or 'signal'}"
            pre_cancel_code = EXIT_CANCELLED
        elif cancel_file is not None and cancel_file.exists():
            pre_cancel_reason = "cancelled_by_file_prestart"
            pre_cancel_code = EXIT_CANCELLED
        elif evidence.error is not None:
            pre_cancel_reason = f"evidence_write_error_prestart:{evidence.error}"
            pre_cancel_code = EXIT_MONITOR
        if pre_cancel_reason is not None and pre_cancel_code is not None:
            child_info = {"pid": None, "started": False, "exit_code": None, "survivors": []}
            st, rb = run_cleanup_hooks()
            return finish(primary_reason=pre_cancel_reason, primary_code=pre_cancel_code, child_info=child_info, stop_result=st, rollback_result=rb, final_sample=pre_sample)

        shared = {
            "lock": threading.Lock(),
            "stop_event": threading.Event(),
            "abort_reason": None,
            "abort_code": None,
            "abort_mono": None,
            "last_success_mono": time.monotonic(),
            "last_sample": pre_sample,
            "seq": 1,
            "monitor_error": None,
            "cleanup_monitor_error": None,
            "cleanup_started": False,
            "cleanup_breaches": [],
            "sample_count": 1,
            "guest_ever_ready": bool(pre_sample.get("guest_ready")),
            "child_start_mono": None,
            "guest_restart": {
                "marker_path": str(guest_restart_marker) if guest_restart_marker else None,
                "timeout_ms": limits.guest_restart_timeout_ms,
                "max_count": limits.guest_restart_max_count,
                "observed_request_id": None,
                "count": 0,
                "state": "idle" if guest_restart_marker is not None else "disabled",
                "started_mono": None,
                "deadline_mono": None,
                "saw_unready": False,
                "completed_mono": None,
                "transition_ready_false_samples": 0,
            },
            "guest_terminal": {
                "marker_path": str(guest_stop_marker) if guest_stop_marker else None,
                "run_id": run_id,
                "timeout_ms": limits.guest_stop_timeout_ms,
                "observed_request_id": None,
                "count": 0,
                "state": "idle" if guest_stop_marker is not None else "disabled",
                "started_mono": None,
                "deadline_mono": None,
                "verified_mono": None,
            },
            "cleanup_sample_count": 0,
        }

        def set_abort(reason: str, code: int) -> bool:
            with shared["lock"]:
                if shared["abort_reason"] is None:
                    shared["abort_reason"] = reason
                    shared["abort_code"] = code
                    shared["abort_mono"] = time.monotonic()
                    return True
            return False

        def monitor_loop() -> None:
            prev_start = float(pre_sample["mono_start"])
            seq = 2
            interval_s = limits.interval_ms / 1000.0

            def wait_next(s_start: float) -> None:
                stop_wait = max(0.0, interval_s - (time.monotonic() - s_start))
                shared["stop_event"].wait(stop_wait)

            while not shared["stop_event"].is_set():
                s_start = time.monotonic()
                try:
                    sample, _ = take_sample(
                        policy=policy, limits=limits, artifacts=artifact_paths, vhdx=vhdx_paths,
                        baseline=baseline, seq=seq, prev_start_mono=prev_start,
                        guest_metrics_file=guest_metrics_file, require_guest_metrics=require_guest,
                    )
                except Exception as exc:
                    msg = f"{type(exc).__name__}: {exc}"
                    with shared["lock"]:
                        if shared["cleanup_started"]:
                            shared["cleanup_monitor_error"] = msg
                        else:
                            shared["monitor_error"] = msg
                            if shared["abort_reason"] is None:
                                shared["abort_reason"] = "monitor_error"
                                shared["abort_code"] = EXIT_MONITOR
                                shared["abort_mono"] = time.monotonic()
                    safe_evidence_event(evidence, evidence_errors, "monitor_error", error=msg)
                    # Do not return: if this is the cleanup phase, keep trying to
                    # sample healthy channels until the controller stops us.
                    wait_next(s_start)
                    continue
                if evidence.error is not None:
                    msg = f"evidence_write_error: {evidence.error}"
                    with shared["lock"]:
                        if shared["cleanup_started"]:
                            shared["cleanup_monitor_error"] = msg
                        else:
                            shared["monitor_error"] = msg
                            if shared["abort_reason"] is None:
                                shared["abort_reason"] = msg
                                shared["abort_code"] = EXIT_MONITOR
                                shared["abort_mono"] = time.monotonic()
                    wait_next(s_start)
                    continue

                breaches = evaluate_metrics(sample, limits)
                guest = sample.get("guest") or {}
                guest_degraded = bool(guest.get("degraded"))
                guest_channel_error = guest.get("channel_error")
                guest_distro_state = guest.get("distro_state")

                restart_marker = None
                restart_parse_error: Optional[str] = None
                if guest_restart_marker is not None:
                    try:
                        restart_marker = read_guest_restart_marker(guest_restart_marker, policy)
                    except MonitorError as exc:
                        restart_parse_error = str(exc)
                terminal_marker = None
                terminal_parse_error: Optional[str] = None
                if guest_stop_marker is not None:
                    try:
                        terminal_marker = read_guest_terminal_marker(guest_stop_marker, policy, run_id or "")
                    except MonitorError as exc:
                        terminal_parse_error = str(exc)

                restart_events: list[tuple[str, dict[str, Any]]] = []
                terminal_events: list[tuple[str, dict[str, Any]]] = []
                failure_msg: Optional[str] = None
                with shared["lock"]:
                    now = time.monotonic()
                    cleanup_started = bool(shared["cleanup_started"])
                    peaks.update(sample)
                    shared["last_sample"] = sample
                    shared["last_success_mono"] = now
                    shared["seq"] = seq
                    shared["sample_count"] += 1
                    if cleanup_started:
                        shared["cleanup_sample_count"] = int(shared.get("cleanup_sample_count", 0)) + 1
                    guest_ready = bool(sample.get("guest_ready"))
                    if guest_ready:
                        shared["guest_ever_ready"] = True
                    guest_started = shared["child_start_mono"]

                    # --- R2 bounded guest restart transition (separate from R5) ---
                    rs = shared["guest_restart"]
                    restart_permits_unready = False
                    if guest_restart_marker is not None:
                        if restart_parse_error is not None:
                            failure_msg = f"guest_restart_marker_invalid:{restart_parse_error}"
                        elif restart_marker is None:
                            if rs["state"] == "in_progress":
                                failure_msg = "guest_restart_marker_disappeared"
                        else:
                            rid = restart_marker["request_id"]
                            if rs["observed_request_id"] != rid:
                                if rs["state"] == "in_progress":
                                    failure_msg = "guest_restart_marker_changed_in_progress"
                                elif shared["guest_terminal"]["state"] in ("in_progress", "verified_stopped"):
                                    failure_msg = "guest_restart_after_terminal"
                                elif rs["count"] >= limits.guest_restart_max_count:
                                    failure_msg = "guest_restart_limit_exceeded"
                                else:
                                    rs["count"] += 1
                                    rs["observed_request_id"] = rid
                                    rs["state"] = "in_progress"
                                    rs["started_mono"] = now
                                    rs["deadline_mono"] = now + (limits.guest_restart_timeout_ms / 1000.0)
                                    rs["saw_unready"] = False
                                    rs["completed_mono"] = None
                                    rs["transition_ready_false_samples"] = 0
                                    restart_events.append(("guest_restart_started", {
                                        "request_id": rid,
                                        "count": rs["count"],
                                        "timeout_ms": limits.guest_restart_timeout_ms,
                                    }))
                            if failure_msg is None and rs["state"] == "in_progress":
                                if not guest_ready:
                                    rs["saw_unready"] = True
                                    rs["transition_ready_false_samples"] = int(rs.get("transition_ready_false_samples", 0)) + 1
                                deadline_exceeded = rs["deadline_mono"] is not None and now > float(rs["deadline_mono"])
                                # Deadline is enforced BEFORE accepting recovery: a
                                # ready sample that arrives after the declared window
                                # is late recovery (timeout), not success.
                                if deadline_exceeded and (rs["saw_unready"] or not guest_ready):
                                    failure_msg = "guest_restart_timeout"
                                elif guest_ready and rs["saw_unready"]:
                                    rs["state"] = "completed"
                                    rs["completed_mono"] = now
                                    restart_events.append(("guest_restart_completed", {
                                        "request_id": rid,
                                        "count": rs["count"],
                                        "duration_ms": round((now - float(rs.get("started_mono") or now)) * 1000.0, 3),
                                    }))
                                elif guest_ready and not rs["saw_unready"] and deadline_exceeded:
                                    rs["state"] = "completed"
                                    rs["completed_mono"] = now
                                    restart_events.append(("guest_restart_closed_unused", {"request_id": rid}))
                                if rs["state"] == "in_progress" and not guest_ready:
                                    restart_permits_unready = True

                    # --- R5 one-shot bounded terminal transition (separate from R2) ---
                    ts = shared["guest_terminal"]
                    terminal_permits_unready = False
                    if guest_stop_marker is not None and failure_msg is None:
                        if terminal_parse_error is not None:
                            failure_msg = f"guest_terminal_marker_invalid:{terminal_parse_error}"
                        elif terminal_marker is None:
                            if ts["state"] in ("in_progress", "verified_stopped"):
                                failure_msg = "guest_terminal_marker_disappeared"
                        else:
                            trid = terminal_marker["request_id"]
                            if ts["state"] == "idle":
                                if rs["state"] == "in_progress":
                                    failure_msg = "guest_terminal_early_during_restart"
                                else:
                                    ts["state"] = "in_progress"
                                    ts["observed_request_id"] = trid
                                    ts["started_mono"] = now
                                    ts["deadline_mono"] = now + (limits.guest_stop_timeout_ms / 1000.0)
                                    ts["count"] = 1
                                    terminal_events.append(("guest_terminal_started", {
                                        "request_id": trid, "timeout_ms": limits.guest_stop_timeout_ms,
                                    }))
                            elif ts["observed_request_id"] != trid:
                                failure_msg = "guest_terminal_marker_changed"
                            if failure_msg is None:
                                deadline_exceeded = ts["deadline_mono"] is not None and now > float(ts["deadline_mono"])
                                if ts["state"] == "in_progress":
                                    if deadline_exceeded:
                                        failure_msg = "guest_terminal_timeout"
                                    elif guest_degraded:
                                        failure_msg = "guest_terminal_probe_lost"
                                    elif guest_ready:
                                        pass  # still running before terminate; bounded wait
                                    elif guest_distro_state == "stopped":
                                        ts["state"] = "verified_stopped"
                                        ts["verified_mono"] = now
                                        terminal_events.append(("guest_terminal_verified_stopped", {
                                            "request_id": trid, "count": ts["count"],
                                        }))
                                    else:
                                        failure_msg = "guest_terminal_stopped_unverified"
                                elif ts["state"] == "verified_stopped":
                                    if guest_degraded:
                                        failure_msg = "guest_terminal_probe_lost"
                                    elif guest_ready:
                                        failure_msg = "guest_terminal_ready_after_stopped"
                                    elif guest_distro_state != "stopped":
                                        failure_msg = "guest_terminal_stopped_unverified"
                                if ts["state"] == "verified_stopped":
                                    terminal_permits_unready = True

                    host_degraded = [c for c in (sample.get("degraded_channels") or []) if c.get("channel") != "guest_metrics"]
                    if failure_msg is None and host_degraded:
                        failure_msg = "channel_degraded:" + ",".join(
                            f"{c.get('channel')}:{c.get('state')}" + (f":{c.get('path')}" if c.get("path") else "")
                            for c in host_degraded
                        )
                    if failure_msg is None and require_guest and guest_degraded:
                        failure_msg = "guest_metrics_degraded:" + (guest_channel_error or "unknown")
                    unready_allowed = restart_permits_unready or terminal_permits_unready
                    if failure_msg is None and require_guest and not guest_ready and not unready_allowed:
                        if (not shared["guest_ever_ready"]) and guest_started is not None and (now - guest_started) * 1000.0 > limits.guest_ready_grace_ms:
                            failure_msg = "guest_metrics_not_ready"
                        elif shared["guest_ever_ready"]:
                            failure_msg = "guest_metrics_lost_after_ready"

                    if failure_msg is not None:
                        if cleanup_started:
                            shared["cleanup_monitor_error"] = failure_msg
                        else:
                            shared["monitor_error"] = failure_msg
                            if shared["abort_reason"] is None:
                                shared["abort_reason"] = failure_msg
                                shared["abort_code"] = EXIT_MONITOR
                                shared["abort_mono"] = now
                    if cleanup_started and breaches:
                        shared["cleanup_breaches"].extend(breaches)
                    if shared["cleanup_monitor_error"] is None and (not cleanup_started) and breaches and shared["abort_reason"] is None:
                        shared["abort_reason"] = f"threshold:{breaches[0]['metric']}:{breaches[0]['kind']}"
                        shared["abort_code"] = EXIT_THRESHOLD
                        shared["abort_mono"] = now

                for ev_kind, ev_fields in restart_events:
                    safe_evidence_event(evidence, evidence_errors, ev_kind, **ev_fields)
                for ev_kind, ev_fields in terminal_events:
                    safe_evidence_event(evidence, evidence_errors, ev_kind, **ev_fields)
                safe_evidence_sample(evidence, evidence_errors, sample, breaches)
                if failure_msg is not None:
                    safe_evidence_event(evidence, evidence_errors, "monitor_error", error=failure_msg)
                if breaches and not cleanup_started:
                    safe_evidence_event(evidence, evidence_errors, "threshold_breach", breaches=breaches, sample_seq=seq)
                interval_recorded = sample.get("sample_interval_ms")
                if interval_recorded is not None and float(interval_recorded) > float(MAX_SAMPLE_INTERVAL_MS):
                    with shared["lock"]:
                        if shared["cleanup_started"]:
                            shared["cleanup_monitor_error"] = "monitor_interval_exceeded"
                        else:
                            shared["monitor_error"] = "monitor_interval_exceeded"
                            if shared["abort_reason"] is None:
                                shared["abort_reason"] = "monitor_interval_exceeded"
                                shared["abort_code"] = EXIT_MONITOR
                                shared["abort_mono"] = time.monotonic()
                    safe_evidence_event(evidence, evidence_errors, "monitor_interval_exceeded", sample_interval_ms=interval_recorded, max_ms=MAX_SAMPLE_INTERVAL_MS)
                prev_start = s_start
                seq += 1
                wait_next(s_start)

        # Popen immediately after final cancellation/evidence checks.
        if cancel_event.is_set() or (cancel_file is not None and cancel_file.exists()) or evidence.error is not None:
            child_info = {"pid": None, "started": False, "exit_code": None, "survivors": []}
            st, rb = run_cleanup_hooks()
            reason = f"cancelled_prestart:{cancel_name['signal'] or 'signal'}" if (cancel_event.is_set() or (cancel_file is not None and cancel_file.exists())) else f"evidence_write_error_prestart:{evidence.error}"
            code = EXIT_CANCELLED if "cancelled" in reason else EXIT_MONITOR
            return finish(primary_reason=reason, primary_code=code, child_info=child_info, stop_result=st, rollback_result=rb, final_sample=pre_sample)

        child_out = open(log_dir / "child.stdout", "wb")
        child_err = open(log_dir / "child.stderr", "wb")
        baseline_desc = {pid: st for pid, st in collect_descendants(os.getpid())}
        try:
            child = subprocess.Popen(
                command, cwd=str(policy.root), stdin=subprocess.DEVNULL,
                stdout=child_out, stderr=child_err, start_new_session=True,
            )
        except OSError as exc:
            safe_evidence_event(evidence, evidence_errors, "child_start_failed", error=str(exc))
            start_failure = {"pid": None, "started": False, "spawn_error": str(exc), "exit_code": None, "survivors": []}
            st, rb = run_cleanup_hooks()
            child_out.close(); child_err.close()
            return finish(primary_reason="child_start_failed", primary_code=EXIT_CHILD, child_info=start_failure, stop_result=st, rollback_result=rb, final_sample=pre_sample)
        child_started = True
        info = _proc_stat(child.pid)
        starttime = info[3] if info else None
        with shared["lock"]:
            shared["child_start_mono"] = time.monotonic()
        hb_child = {"pid": child.pid, "starttime": starttime}
        set_hb("running", hb_child)
        safe_evidence_event(evidence, evidence_errors, "child_started", pid=child.pid, command=command)
        monitor_thread = threading.Thread(target=monitor_loop, name="f-watchdog-monitor", daemon=True)
        monitor_thread.start()

        child_rc: Optional[int] = None
        loop_break = "child_exited"
        while True:
            if cancel_event.is_set():
                sig = cancel_name["signal"] or "signal"
                set_abort(f"cancelled:{sig}", EXIT_CANCELLED)
                safe_evidence_event(evidence, evidence_errors, "cancelled", signal=sig)
                loop_break = "abort"
                break
            if cancel_file is not None and cancel_file.exists():
                set_abort("cancelled_by_file", EXIT_CANCELLED)
                safe_evidence_event(evidence, evidence_errors, "cancelled", cancel_file=str(cancel_file))
                loop_break = "abort"
                break
            if evidence.error is not None:
                set_abort(f"evidence_write_error:{evidence.error}", EXIT_MONITOR)
                loop_break = "abort"
                break
            with shared["lock"]:
                abort_reason = shared["abort_reason"]
                abort_code = shared["abort_code"]
                last_success = shared["last_success_mono"]
            if abort_reason is not None:
                loop_break = "abort"
                break
            if is_monitor_stale(time.monotonic(), last_success, limits):
                set_abort("monitor_stale", EXIT_MONITOR)
                safe_evidence_event(evidence, evidence_errors, "monitor_stale", last_success_age_ms=round((time.monotonic() - last_success) * 1000.0, 3))
                loop_break = "abort"
                break
            rc = child.poll()
            if rc is not None:
                child_rc = rc
                loop_break = "child_exited"
                break
            time.sleep(0.02)

        safe_evidence_event(evidence, evidence_errors, "loop_exit", reason=loop_break, child_poll=child.poll())
        primary_reason: Optional[str] = None
        primary_code: Optional[int] = None
        cleanup_needed = False
        escaped_work = False
        success_final_sample: Optional[dict[str, Any]] = None

        if loop_break == "abort":
            with shared["lock"]:
                primary_reason = shared["abort_reason"] or "aborted"
                primary_code = int(shared["abort_code"] or EXIT_MONITOR)
            cleanup_needed = True
        else:
            if child_rc != 0:
                primary_reason = f"child_exit_{child_rc}"
                primary_code = EXIT_CHILD
                cleanup_needed = True
            else:
                # Detect escaped/reparented stage work before claiming success.
                escaped = collect_stage_descendants(baseline_desc)
                if escaped:
                    escaped_work = True
                    stop_esc = stop_owned_pids(escaped, limits.child_grace_ms)
                    primary_reason = "escaped_stage_work"
                    primary_code = EXIT_CHILD if stop_esc["stopped"] else EXIT_STOP_FAILED
                    cleanup_needed = True
                else:
                    # Normal R5 path may have written the one-shot terminal
                    # marker and stopped the guest.  Wait boundedly for the
                    # monitor thread to observe fresh distro_state=stopped
                    # (never infer stopped from arbitrary probe errors).
                    if guest_stop_marker is not None and guest_stop_marker.exists():
                        term_wait_deadline = time.monotonic() + (limits.guest_stop_timeout_ms / 1000.0) + 0.5
                        while time.monotonic() < term_wait_deadline:
                            with shared["lock"]:
                                term_state = shared["guest_terminal"]["state"]
                                term_mon_err = shared["monitor_error"]
                                term_abort = shared["abort_reason"]
                            if term_state == "verified_stopped" or term_mon_err is not None or term_abort is not None:
                                break
                            if not guest_stop_marker.exists():
                                break
                            time.sleep(0.02)
                    # Keep monitor active during final synchronous sample; only clean
                    # success stops it without hooks.
                    final_seq = int(shared["seq"]) + 1
                    fsmp, fbr = final_sync_sample(final_seq)
                    success_final_sample = fsmp
                    if fsmp is None:
                        with shared["lock"]:
                            primary_reason = shared.get("monitor_error") or f"final_sample_error:{evidence.error}"
                        primary_code = EXIT_MONITOR
                        cleanup_needed = True
                    elif fbr:
                        hardest_final = select_hardest_breach(fbr) or fbr[0]
                        primary_reason = f"threshold_final:{hardest_final['metric']}:{hardest_final['kind']}"
                        primary_code = EXIT_THRESHOLD
                        cleanup_needed = True
                    else:
                        with shared["lock"]:
                            abort_late = shared["abort_reason"]
                            mon_err = shared["monitor_error"]
                            term_state = shared["guest_terminal"]["state"]
                        final_guest = fsmp.get("guest") if isinstance(fsmp, dict) else {}
                        if require_guest and isinstance(final_guest, dict) and final_guest.get("degraded"):
                            primary_reason = "final_sample_guest_degraded"
                            primary_code = EXIT_MONITOR
                            cleanup_needed = True
                        elif guest_stop_marker is not None and guest_stop_marker.exists() and term_state != "verified_stopped":
                            primary_reason = mon_err or "guest_terminal_not_verified"
                            primary_code = EXIT_MONITOR
                            cleanup_needed = True
                        elif guest_stop_marker is not None and guest_stop_marker.exists() and (
                            final_guest.get("ready") is not False or final_guest.get("distro_state") != "stopped"
                        ):
                            primary_reason = "guest_terminal_final_sample_unverified"
                            primary_code = EXIT_MONITOR
                            cleanup_needed = True
                        elif abort_late is not None:
                            primary_reason = abort_late
                            primary_code = int(shared["abort_code"] or EXIT_MONITOR)
                            cleanup_needed = True
                        elif mon_err is not None:
                            primary_reason = "monitor_error"
                            primary_code = EXIT_MONITOR
                            cleanup_needed = True
                        elif evidence.error is not None:
                            primary_reason = f"evidence_write_error:{evidence.error}"
                            primary_code = EXIT_MONITOR
                            cleanup_needed = True

        if cleanup_needed:
            with shared["lock"]:
                shared["cleanup_started"] = True
            safe_evidence_event(evidence, evidence_errors, "abort", reason=primary_reason, primary_exit_code=primary_code)
            child_info: dict[str, Any] = {"pid": child.pid if child else None, "started": True, "initial_exit_code": child.poll()}
            if child is not None:
                extra = collect_stage_descendants(baseline_desc) if child_started else []
                stop_tree = terminate_child_process_tree(child, limits.child_grace_ms, extra_tracked=extra)
                child_info["stop"] = stop_tree
                child_info["exit_code"] = stop_tree.get("exit_code")
                child_info["survivors"] = stop_tree.get("survivors", [])
            else:
                child_info["survivors"] = []
            safe_evidence_event(evidence, evidence_errors, "child_stopped", stop=child_info.get("stop"))
            st, rb = run_cleanup_hooks()
            stop_result, rollback_result = st, rb
            # Stop monitor only after hooks finish; it covered stop/rollback.
            shared["stop_event"].set()
            if monitor_thread is not None:
                monitor_thread.join(timeout=max(0.5, min(2.0, limits.max_sample_gap_ms / 1000.0)))
            cleanup_monitor_error = None
            cleanup_breaches: list[dict[str, Any]] = []
            monitor_error_val: Optional[str] = None
            abort_reason_val: Optional[str] = None
            abort_code_val: Optional[int] = None
            with shared["lock"]:
                monitor_error_val = shared["monitor_error"]
                cleanup_monitor_error = shared["cleanup_monitor_error"]
                cleanup_breaches = list(shared["cleanup_breaches"])
                abort_reason_val = shared["abort_reason"]
                abort_code_val = shared["abort_code"]
            if monitor_thread is not None and monitor_thread.is_alive():
                cleanup_monitor_error = cleanup_monitor_error or "monitor_thread_stalled"
                safe_evidence_event(evidence, evidence_errors, "monitor_stalled", detail=cleanup_monitor_error)
            # Synchronous final sample after hooks (best effort).
            final_smp, final_br = final_sync_sample(int(shared["seq"]) + 1)
            if final_br:
                cleanup_breaches.extend(final_br)
            # Determine final outcome from primary + cleanup observations.
            final_primary_reason = primary_reason or "unknown"
            final_primary_code = int(primary_code if primary_code is not None else EXIT_MONITOR)
            cleanup_hardest = select_hardest_breach(cleanup_breaches)
            extra_summary: dict[str, Any] = {
                "cleanup_breaches": cleanup_breaches,
                "cleanup_hardest_breach": cleanup_hardest,
                "cleanup_monitor_error": cleanup_monitor_error,
                "escaped_stage_work": escaped_work,
            }
            if cleanup_monitor_error is not None or (monitor_error_val is not None and final_primary_code not in (EXIT_STOP_FAILED, EXIT_ROLLBACK_FAILED)):
                final_primary_reason = f"{final_primary_reason}:cleanup_monitor_error:{cleanup_monitor_error or monitor_error_val}"
                final_primary_code = EXIT_MONITOR
            elif cleanup_breaches and final_primary_code not in (EXIT_STOP_FAILED, EXIT_ROLLBACK_FAILED):
                hardest = cleanup_hardest or cleanup_breaches[0]
                final_primary_code = EXIT_THRESHOLD
                final_primary_reason = f"{final_primary_reason}:cleanup_threshold:{hardest['metric']}:{hardest['kind']}"
            if monitor_error_val is not None and final_primary_code == EXIT_MONITOR and monitor_error_val not in final_primary_reason:
                final_primary_reason = final_primary_reason + f":{monitor_error_val}"
            child_out.close(); child_err.close()
            return finish(
                primary_reason=final_primary_reason, primary_code=final_primary_code, child_info=child_info,
                stop_result=stop_result, rollback_result=rollback_result,
                final_sample=final_smp or (shared["last_sample"] if shared else None),
                final_breaches=cleanup_breaches, monitor_error=cleanup_monitor_error or monitor_error_val,
                extra=extra_summary,
            )

        # Clean success path: stop monitor and verify no late abort/breach.
        shared["stop_event"].set()
        if monitor_thread is not None:
            monitor_thread.join(timeout=max(0.5, min(2.0, limits.max_sample_gap_ms / 1000.0)))
        with shared["lock"]:
            late_abort = shared["abort_reason"]
            late_mon_err = shared["monitor_error"]
            final_sample = shared["last_sample"]
        monitor_alive = monitor_thread is not None and monitor_thread.is_alive()
        if monitor_alive or late_abort is not None or late_mon_err is not None or evidence.error is not None:
            # Late failure after child exit: run hooks with failed monitor (best effort) and never claim success.
            with shared["lock"]:
                shared["cleanup_started"] = True
            reason = "monitor_thread_stalled" if monitor_alive else (late_abort or late_mon_err or f"evidence_write_error:{evidence.error}")
            code = EXIT_MONITOR
            safe_evidence_event(evidence, evidence_errors, "abort", reason=reason, primary_exit_code=code)
            child_info = {"pid": child.pid, "started": True, "exit_code": child.poll(), "survivors": []}
            st, rb = run_cleanup_hooks()
            stop_result, rollback_result = st, rb
            final_smp, final_br = final_sync_sample(int(shared["seq"]) + 1)
            child_out.close(); child_err.close()
            return finish(primary_reason=reason, primary_code=code, child_info=child_info, stop_result=stop_result, rollback_result=rollback_result, final_sample=final_smp or final_sample, final_breaches=final_br, monitor_error=reason)

        child_info = {
            "pid": child.pid, "started": True, "exit_code": child.poll(),
            "stop": None, "survivors": [],
        }
        safe_evidence_event(evidence, evidence_errors, "child_exit", exit_code=child_rc, outcome="success")
        stop_result = {"kind": "stop", "configured": stop_cmd is not None, "executed": False, "skipped_reason": "success", "success": True}
        rollback_result = {"kind": "rollback", "configured": rollback_cmd is not None, "executed": False, "skipped_reason": "success", "success": True}
        safe_write_json(log_dir / "stop.json", stop_result)
        safe_write_json(log_dir / "rollback.json", rollback_result)
        child_out.close(); child_err.close()
        final_sample = success_final_sample if success_final_sample is not None else shared["last_sample"]
        return finish(primary_reason="completed", primary_code=EXIT_OK, child_info=child_info, stop_result=stop_result, rollback_result=rollback_result, final_sample=final_sample)

    except Exception as exc:
        # Fatal internal error: guarantee bounded child stop and ordered hooks
        # independent of evidence/summary writes.
        safe_evidence_event(evidence, evidence_errors, "fatal", error=f"{type(exc).__name__}: {exc}")
        child_info = {"pid": child.pid if child else None, "started": bool(child_started), "exit_code": child.poll() if child else None, "survivors": []}
        st = stop_result
        rb = rollback_result
        fatal_cleanup_errors: list[str] = []
        if child is not None:
            try:
                stop_tree = terminate_child_process_tree(child, limits.child_grace_ms, extra_tracked=collect_stage_descendants(baseline_desc))
                child_info["stop"] = stop_tree
                child_info["exit_code"] = stop_tree.get("exit_code")
                child_info["survivors"] = stop_tree.get("survivors", [])
            except Exception as cleanup_exc:
                fatal_cleanup_errors.append(f"child_stop:{type(cleanup_exc).__name__}:{cleanup_exc}")
                st = {"kind": "stop", "configured": stop_cmd is not None, "executed": False,
                      "success": False, "error": f"fatal_child_stop_error:{type(cleanup_exc).__name__}:{cleanup_exc}"}
        if not hooks_done:
            try:
                st, rb = run_cleanup_hooks()
            except Exception as cleanup_exc:
                fatal_cleanup_errors.append(f"cleanup_hooks:{type(cleanup_exc).__name__}:{cleanup_exc}")
                st = {"kind": "stop", "configured": stop_cmd is not None, "executed": False,
                      "success": False, "error": f"fatal_cleanup_hook_error:{type(cleanup_exc).__name__}:{cleanup_exc}"}
                rb = {"kind": "rollback", "configured": rollback_cmd is not None, "executed": False,
                      "success": False, "error": f"fatal_cleanup_hook_error:{type(cleanup_exc).__name__}:{cleanup_exc}"}
        if st is None:
            st = {"kind": "stop", "configured": stop_cmd is not None, "executed": False,
                  "success": False, "error": "fatal_stop_unverified"}
        if rb is None:
            rb = {"kind": "rollback", "configured": rollback_cmd is not None, "executed": False,
                  "success": False, "error": "fatal_rollback_unverified"}
        if fatal_cleanup_errors:
            child_info["fatal_cleanup_errors"] = list(fatal_cleanup_errors)
        try:
            if child_out is not None:
                child_out.close()
            if child_err is not None:
                child_err.close()
        except Exception:
            pass
        try:
            if shared is not None and monitor_thread is not None:
                shared["stop_event"].set()
                monitor_thread.join(timeout=0.5)
        except Exception:
            pass
        try:
            return finish(
                primary_reason=f"fatal:{type(exc).__name__}:{exc}",
                primary_code=EXIT_CONFIG,
                child_info=child_info,
                stop_result=st,
                rollback_result=rb,
                final_sample=None,
                extra={
                    "fatal_cleanup_executed": not fatal_cleanup_errors,
                    "fatal_cleanup_errors": fatal_cleanup_errors,
                },
            )
        except Exception:
            try:
                evidence.close(timeout=0.5)
            except Exception:
                pass
            try:
                heartbeat.stop(timeout=0.2)
            except Exception:
                pass
            print(f"FATAL: {type(exc).__name__}: {exc}", file=sys.stderr)
            return EXIT_CONFIG


if __name__ == "__main__":
    raise SystemExit(run_watchdog(parse_args(sys.argv[1:])))
