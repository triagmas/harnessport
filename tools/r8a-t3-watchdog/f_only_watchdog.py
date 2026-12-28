#!/usr/bin/env python3
"""F:-only external watchdog for bounded R8a T3 host/distro actions.

The watchdog is intentionally independent of Docker/Podman/WSL APIs.  It runs
one bounded command in a new process group, samples F:-local metrics at a
configurable cadence <= 1000 ms, and fails closed on budget/reserve breaches,
monitoring loss, or cancellation.  On abort/failure it stops the child process
tree, invokes a configured stop hook for processes that live outside this
process tree (for example test-owned processes inside a distro), and invokes a
configured rollback hook.  Every timeseries sample, peak, exit code and
stop/rollback output is retained under the F:-local log directory.
"""

from __future__ import annotations

import argparse
import dataclasses
import datetime as _dt
import hashlib
import json
import os
import signal
import stat
import subprocess
import sys
import threading
import time
from pathlib import Path
from typing import Any, Optional

SCHEMA = "r8a-t3-watchdog/v1"
MAX_SAMPLE_INTERVAL_MS = 1000

EXIT_OK = 0
EXIT_CONFIG = 2
EXIT_THRESHOLD = 10
EXIT_MONITOR = 11
EXIT_CANCELLED = 12
EXIT_CHILD = 13
EXIT_STOP_FAILED = 14
EXIT_ROLLBACK_FAILED = 15

STATUS_BY_CODE = {
    EXIT_OK: "success",
    EXIT_THRESHOLD: "threshold",
    EXIT_MONITOR: "monitor_failure",
    EXIT_CANCELLED: "cancelled",
    EXIT_CHILD: "child_failed",
    EXIT_STOP_FAILED: "stop_failed",
    EXIT_ROLLBACK_FAILED: "rollback_failed",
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


def measure_vhdx(path: Path, policy: PathPolicy) -> int:
    policy.still_under_root(path, "VHDX")
    try:
        lst = os.lstat(path)
    except OSError as exc:
        raise MonitorError(f"VHDX stat failed {path}: {exc}") from exc
    if stat.S_ISLNK(lst.st_mode):
        raise MonitorError(f"VHDX is a symlink: {path}")
    if not stat.S_ISREG(lst.st_mode):
        raise MonitorError(f"VHDX is not a regular file: {path}")
    return int(lst.st_size)


def take_sample(
    *,
    policy: PathPolicy,
    limits: Limits,
    artifacts: list[Path],
    vhdx: list[Path],
    baseline: Optional[dict[str, Any]],
    seq: int,
    prev_start_mono: Optional[float],
) -> tuple[dict[str, Any], dict[str, Any]]:
    start_mono = time.monotonic()
    t_utc = utc_now()
    free_bytes = measure_free_bytes(policy)
    seen: set[tuple[int, int]] = set()
    artifact_roots: list[dict[str, Any]] = []
    artifact_total = 0
    for path in artifacts:
        size = measure_path_tree(path, policy, seen)
        artifact_total += size
        artifact_roots.append({"path": str(path), "bytes": size})
    if baseline is None:
        artifact_baseline = artifact_total
        free_baseline = free_bytes
        vhdx_map_baseline = {str(p): measure_vhdx(p, policy) for p in vhdx}
    else:
        artifact_baseline = int(baseline["artifact_total_bytes"])
        free_baseline = int(baseline["free_bytes"])
        vhdx_map_baseline = dict(baseline["vhdx"])
    vhdx_entries: list[dict[str, Any]] = []
    vhdx_total = 0
    vhdx_growth_total = 0
    for path in vhdx:
        key = str(path)
        size = measure_vhdx(path, policy)
        base = int(vhdx_map_baseline[key])
        growth = max(0, size - base)
        vhdx_total += size
        vhdx_growth_total += growth
        vhdx_entries.append({"path": key, "size_bytes": size, "baseline_bytes": base, "growth_bytes": growth})
    if baseline is None:
        vhdx_map_baseline = {entry["path"]: entry["size_bytes"] for entry in vhdx_entries}
    scan_done = time.monotonic()
    interval_ms = None if prev_start_mono is None else round((start_mono - prev_start_mono) * 1000.0, 3)
    sample = {
        "seq": seq,
        "t_utc": t_utc,
        "mono_start": round(start_mono, 6),
        "elapsed_ms": 0 if baseline is None else None,
        "sample_interval_ms": interval_ms,
        "scan_duration_ms": round((scan_done - start_mono) * 1000.0, 3),
        "free_bytes": free_bytes,
        "free_baseline_bytes": free_baseline,
        "free_consumed_bytes": max(0, free_baseline - free_bytes),
        "artifact_total_bytes": artifact_total,
        "artifact_baseline_bytes": artifact_baseline,
        "artifact_new_bytes": max(0, artifact_total - artifact_baseline),
        "artifact_roots": artifact_roots,
        "vhdx_total_bytes": vhdx_total,
        "vhdx_total_growth_bytes": vhdx_growth_total,
        "vhdx": vhdx_entries,
    }
    baseline_dict = {
        "free_bytes": free_baseline,
        "artifact_total_bytes": artifact_baseline,
        "vhdx": {entry["path"]: int(baseline["vhdx"][entry["path"]]) if baseline is not None else entry["size_bytes"] for entry in vhdx_entries},
    }
    return sample, baseline_dict


def evaluate_metrics(sample: dict[str, Any], limits: Limits) -> list[dict[str, Any]]:
    """Return hard/reserve breaches; reserve thresholds fire before hard limits."""
    breaches: list[dict[str, Any]] = []
    free = int(sample["free_bytes"])
    free_floor = int(limits.host_free_hard_floor_bytes)
    free_reserve_trigger = free_floor + int(limits.host_free_reserve_bytes)
    if free < free_floor:
        breaches.append({"metric": "host_free_bytes", "kind": "hard_floor", "value": free, "limit": free_floor, "threshold": free_floor})
    elif free < free_reserve_trigger:
        breaches.append({"metric": "host_free_bytes", "kind": "reserve", "value": free, "limit": free_floor, "threshold": free_reserve_trigger})

    art_total = int(sample["artifact_total_bytes"])
    art_new = int(sample["artifact_new_bytes"])
    art_hard = int(limits.artifact_hard_max_bytes)
    art_trigger = art_hard - int(limits.artifact_reserve_bytes)
    for metric, value in (("artifact_total_bytes", art_total), ("artifact_new_bytes", art_new)):
        if value > art_hard:
            breaches.append({"metric": metric, "kind": "hard_max", "value": value, "limit": art_hard, "threshold": art_hard})
        elif value > art_trigger:
            breaches.append({"metric": metric, "kind": "reserve", "value": value, "limit": art_hard, "threshold": art_trigger})

    vhdx_hard = int(limits.vhdx_growth_hard_max_bytes)
    vhdx_trigger = vhdx_hard - int(limits.vhdx_reserve_bytes)
    for entry in sample["vhdx"]:
        growth = int(entry["growth_bytes"])
        if growth > vhdx_hard:
            breaches.append({"metric": f"vhdx_growth:{entry['path']}", "kind": "hard_max", "value": growth, "limit": vhdx_hard, "threshold": vhdx_hard})
        elif growth > vhdx_trigger:
            breaches.append({"metric": f"vhdx_growth:{entry['path']}", "kind": "reserve", "value": growth, "limit": vhdx_hard, "threshold": vhdx_trigger})
        if limits.vhdx_absolute_hard_max_bytes is not None:
            abs_hard = int(limits.vhdx_absolute_hard_max_bytes)
            abs_trigger = abs_hard - int(limits.vhdx_reserve_bytes)
            size = int(entry["size_bytes"])
            if size > abs_hard:
                breaches.append({"metric": f"vhdx_size:{entry['path']}", "kind": "hard_max", "value": size, "limit": abs_hard, "threshold": abs_hard})
            elif size > abs_trigger:
                breaches.append({"metric": f"vhdx_size:{entry['path']}", "kind": "reserve", "value": size, "limit": abs_hard, "threshold": abs_trigger})
    return breaches


def is_monitor_stale(now_mono: float, last_success_mono: float, limits: Limits) -> bool:
    return (now_mono - last_success_mono) * 1000.0 > float(limits.max_sample_gap_ms)


class Evidence:
    def __init__(self, log_dir: Path):
        self.log_dir = log_dir
        self.lock = threading.Lock()
        self.ts_path = log_dir / "timeseries.jsonl"
        self.ev_path = log_dir / "events.jsonl"
        self.ts_fh = open(self.ts_path, "a", encoding="utf-8")
        self.ev_fh = open(self.ev_path, "a", encoding="utf-8")

    def close(self) -> None:
        for fh in (self.ts_fh, self.ev_fh):
            try:
                fh.flush()
                os.fsync(fh.fileno())
            except OSError:
                pass
            try:
                fh.close()
            except OSError:
                pass

    def event(self, kind: str, **fields: Any) -> None:
        record = {"t_utc": utc_now(), "mono": round(time.monotonic(), 6), "event": kind}
        record.update(fields)
        line = json_line(record) + "\n"
        with self.lock:
            self.ev_fh.write(line)
            self.ev_fh.flush()
            os.fsync(self.ev_fh.fileno())

    def sample(self, sample: dict[str, Any], breaches: list[dict[str, Any]]) -> None:
        record = dict(sample)
        record["breaches"] = breaches
        line = json_line(record) + "\n"
        with self.lock:
            self.ts_fh.write(line)
            self.ts_fh.flush()
            os.fsync(self.ts_fh.fileno())


def _proc_stat(pid: int) -> Optional[tuple[str, int, int, int]]:
    """Return (state, ppid, pgrp, starttime) from /proc/pid/stat."""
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


def terminate_child_process_tree(child: subprocess.Popen[bytes], grace_ms: int) -> dict[str, Any]:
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
        if child.poll() is not None:
            alive = [p for p, st in tracked.items() if p != pid and proc_is_alive(p, st)]
            if not alive:
                break
        time.sleep(0.02)
    # capture any newly spawned descendants while the child is still alive
    if child.poll() is None:
        for dpid, dstart in collect_descendants(pid):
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


def run_hook(kind: str, cmd: Optional[list[str]], timeout_ms: int, log_dir: Path, cwd: Path) -> dict[str, Any]:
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
        write_json_atomic(log_dir / f"{kind}.json", result)
        return result
    started = utc_now()
    t0 = time.monotonic()
    out_path = log_dir / f"{kind}-command.stdout"
    err_path = log_dir / f"{kind}-command.stderr"
    timed_out = False
    rc: Optional[int] = None
    with open(out_path, "wb") as out_fh, open(err_path, "wb") as err_fh:
        try:
            proc = subprocess.Popen(cmd, cwd=str(cwd), stdout=out_fh, stderr=err_fh, stdin=subprocess.DEVNULL, start_new_session=True)
        except OSError as exc:
            err_fh.write(f"spawn failed: {exc}\n".encode())
            err_fh.flush()
            rc = 127
        else:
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
    finished = utc_now()
    out_bytes = out_path.stat().st_size if out_path.exists() else 0
    err_bytes = err_path.stat().st_size if err_path.exists() else 0
    result.update({
        "executed": True,
        "started_utc": started,
        "finished_utc": finished,
        "duration_ms": round((time.monotonic() - t0) * 1000.0, 3),
        "exit_code": rc,
        "timed_out": timed_out,
        "success": (not timed_out) and rc == 0,
        "stdout_bytes": out_bytes,
        "stderr_bytes": err_bytes,
        "stdout_sha256": sha256_file(out_path) if out_path.exists() else None,
        "stderr_sha256": sha256_file(err_path) if err_path.exists() else None,
    })
    write_json_atomic(log_dir / f"{kind}.json", result)
    return result


class Peaks:
    def __init__(self) -> None:
        self.data: dict[str, Any] = {}

    def update(self, sample: dict[str, Any]) -> None:
        if not self.data:
            self.data = {
                "free_initial_bytes": int(sample["free_bytes"]),
                "free_min_bytes": int(sample["free_bytes"]),
                "free_max_bytes": int(sample["free_bytes"]),
                "free_consumed_peak_bytes": 0,
                "artifact_total_peak_bytes": int(sample["artifact_total_bytes"]),
                "artifact_new_peak_bytes": int(sample["artifact_new_bytes"]),
                "vhdx_total_size_peak_bytes": int(sample["vhdx_total_bytes"]),
                "vhdx_total_growth_peak_bytes": int(sample["vhdx_total_growth_bytes"]),
                "vhdx": {},
                "sample_count": 0,
                "max_sample_interval_ms": None,
                "max_scan_duration_ms": 0.0,
            }
        d = self.data
        d["free_min_bytes"] = min(int(d["free_min_bytes"]), int(sample["free_bytes"]))
        d["free_max_bytes"] = max(int(d["free_max_bytes"]), int(sample["free_bytes"]))
        d["free_consumed_peak_bytes"] = max(int(d["free_consumed_peak_bytes"]), max(0, int(d["free_initial_bytes"]) - int(sample["free_bytes"])))
        d["artifact_total_peak_bytes"] = max(int(d["artifact_total_peak_bytes"]), int(sample["artifact_total_bytes"]))
        d["artifact_new_peak_bytes"] = max(int(d["artifact_new_peak_bytes"]), int(sample["artifact_new_bytes"]))
        d["vhdx_total_size_peak_bytes"] = max(int(d["vhdx_total_size_peak_bytes"]), int(sample["vhdx_total_bytes"]))
        d["vhdx_total_growth_peak_bytes"] = max(int(d["vhdx_total_growth_peak_bytes"]), int(sample["vhdx_total_growth_bytes"]))
        for entry in sample["vhdx"]:
            key = entry["path"]
            v = d["vhdx"].setdefault(key, {
                "baseline_bytes": int(entry["baseline_bytes"]),
                "size_min_bytes": int(entry["size_bytes"]),
                "size_max_bytes": int(entry["size_bytes"]),
                "growth_peak_bytes": int(entry["growth_bytes"]),
                "size_last_bytes": int(entry["size_bytes"]),
                "growth_last_bytes": int(entry["growth_bytes"]),
            })
            v["size_min_bytes"] = min(int(v["size_min_bytes"]), int(entry["size_bytes"]))
            v["size_max_bytes"] = max(int(v["size_max_bytes"]), int(entry["size_bytes"]))
            v["growth_peak_bytes"] = max(int(v["growth_peak_bytes"]), int(entry["growth_bytes"]))
            v["size_last_bytes"] = int(entry["size_bytes"])
            v["growth_last_bytes"] = int(entry["growth_bytes"])
        interval = sample.get("sample_interval_ms")
        if interval is not None:
            d["max_sample_interval_ms"] = float(interval) if d["max_sample_interval_ms"] is None else max(float(d["max_sample_interval_ms"]), float(interval))
        d["max_scan_duration_ms"] = max(float(d["max_scan_duration_ms"]), float(sample.get("scan_duration_ms") or 0.0))
        d["sample_count"] = int(d["sample_count"]) + 1


def build_args() -> argparse.Namespace:
    p = argparse.ArgumentParser(description="F:-only external watchdog for bounded R8a T3 actions")
    p.add_argument("--f-root", default="/mnt/f", help="F: mount root; every persisted/monitored path must resolve under it")
    p.add_argument("--log-dir", required=True)
    p.add_argument("--state-file", default=None)
    p.add_argument("--cancel-file", default=None)
    p.add_argument("--command-json", required=True, help="JSON argv array for bounded command")
    p.add_argument("--stop-command-json", default=None, help="JSON argv array; stops test-owned processes outside child tree (e.g. in distro)")
    p.add_argument("--rollback-command-json", default=None, help="JSON argv array; rollback evidence hook")
    p.add_argument("--require-hooks", action="store_true", help="fail config unless stop and rollback hooks are supplied")
    p.add_argument("--vhdx", action="append", default=[], help="VHDX file to monitor (repeatable, required at least once)")
    p.add_argument("--artifact", action="append", default=[], help="artifact file/dir to monitor (repeatable, required at least once)")
    p.add_argument("--interval-ms", type=int, default=500)
    p.add_argument("--max-sample-gap-ms", type=int, default=1500)
    p.add_argument("--host-free-hard-floor-bytes", type=int, default=4 * 1024 ** 3)
    p.add_argument("--host-free-reserve-bytes", type=int, default=512 * 1024 ** 2)
    p.add_argument("--artifact-hard-max-bytes", type=int, default=4 * 1024 ** 3)
    p.add_argument("--artifact-reserve-bytes", type=int, default=256 * 1024 ** 2)
    p.add_argument("--vhdx-growth-hard-max-bytes", type=int, default=512 * 1024 ** 2)
    p.add_argument("--vhdx-reserve-bytes", type=int, default=64 * 1024 ** 2)
    p.add_argument("--vhdx-absolute-hard-max-bytes", type=int, default=None)
    p.add_argument("--stop-timeout-ms", type=int, default=10_000)
    p.add_argument("--rollback-timeout-ms", type=int, default=30_000)
    p.add_argument("--child-grace-ms", type=int, default=2_000)
    return p.parse_args()


def main(argv: Optional[list[str]] = None) -> int:
    args = build_args() if argv is None else build_args()
    # parse_args reads sys.argv; helper below allows explicit argv in tests.
    raise RuntimeError("unreachable")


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
            raise ConfigError(f"--cancel-file must not pre-exist: {cancel_file}")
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

    evidence = Evidence(log_dir)
    events: list[dict[str, Any]] = []
    peaks = Peaks()
    cancel_event = threading.Event()
    cancel_name = {"signal": None}

    def _signal_handler(signum: int, _frame: Any) -> None:
        cancel_name["signal"] = signal.Signals(signum).name
        cancel_event.set()

    old_int = signal.signal(signal.SIGINT, _signal_handler)
    old_term = signal.signal(signal.SIGTERM, _signal_handler)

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
        }
        if extra:
            summary.update(extra)
        write_json_atomic(log_dir / "summary.json", summary)
        write_json_atomic(state_file, {"finished": True, "summary": summary})
        with open(log_dir / "exit-code.txt", "w", encoding="utf-8") as fh:
            fh.write(f"{final_code}\n")
        evidence.event("finished", final_exit_code=final_code, status=summary["status"], primary_reason=primary_reason)
        evidence.close()
        try:
            signal.signal(signal.SIGINT, old_int)
            signal.signal(signal.SIGTERM, old_term)
        except Exception:
            pass
        print(json.dumps({"schema": SCHEMA, "status": summary["status"], "primary_reason": primary_reason, "exit_code": final_code, "log_dir": str(log_dir)}, ensure_ascii=False))
        return final_code

    try:
        # Preflight sample: establish baselines before child starts and enforce floors/reserves.
        pre_sample, baseline = take_sample(
            policy=policy, limits=limits, artifacts=artifact_paths, vhdx=vhdx_paths,
            baseline=None, seq=1, prev_start_mono=None,
        )
        pre_breaches = evaluate_metrics(pre_sample, limits)
        peaks.update(pre_sample)
        evidence.sample(pre_sample, pre_breaches)
        evidence.event("preflight", baseline={k: baseline[k] for k in ("free_bytes", "artifact_total_bytes")}, vhdx=baseline["vhdx"], breaches=pre_breaches)
        write_json_atomic(state_file, {"finished": False, "phase": "preflight", "baseline": baseline, "peaks": peaks.data, "last_sample": pre_sample})
        if pre_breaches:
            reason = f"threshold_preflight:{pre_breaches[0]['metric']}:{pre_breaches[0]['kind']}"
            child_info = {"pid": None, "started": False, "exit_code": None, "survivors": []}
            no_stop = run_hook("stop", None, limits.stop_timeout_ms, log_dir, policy.root)
            no_stop["executed"] = False
            no_stop["skipped_reason"] = "preflight_threshold_no_child"
            write_json_atomic(log_dir / "stop.json", no_stop)
            no_rb = run_hook("rollback", None, limits.rollback_timeout_ms, log_dir, policy.root)
            no_rb["executed"] = False
            no_rb["skipped_reason"] = "preflight_threshold_no_child"
            write_json_atomic(log_dir / "rollback.json", no_rb)
            return finish(primary_reason=reason, primary_code=EXIT_THRESHOLD, child_info=child_info, stop_result=no_stop, rollback_result=no_rb, final_sample=pre_sample, final_breaches=pre_breaches)

        child_out_path = log_dir / "child.stdout"
        child_err_path = log_dir / "child.stderr"
        child_out = open(child_out_path, "wb")
        child_err = open(child_err_path, "wb")
        child: Optional[subprocess.Popen[bytes]] = None
        try:
            child = subprocess.Popen(
                command, cwd=str(policy.root), stdin=subprocess.DEVNULL,
                stdout=child_out, stderr=child_err, start_new_session=True,
            )
        except OSError as exc:
            evidence.event("child_start_failed", error=str(exc))
            start_failure = {"pid": None, "started": False, "spawn_error": str(exc), "exit_code": None, "survivors": []}
            stop_result = run_hook("stop", stop_cmd, limits.stop_timeout_ms, log_dir, policy.root)
            rollback_result = run_hook("rollback", rollback_cmd, limits.rollback_timeout_ms, log_dir, policy.root)
            child_out.close(); child_err.close()
            return finish(primary_reason="child_start_failed", primary_code=EXIT_CHILD, child_info=start_failure, stop_result=stop_result, rollback_result=rollback_result, final_sample=pre_sample)

        evidence.event("child_started", pid=child.pid, command=command)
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
            "sample_count": 1,
            "final_monitor_error": None,
        }

        def set_abort_locked(reason: str, code: int) -> bool:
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
            while not shared["stop_event"].is_set():
                s_start = time.monotonic()
                try:
                    sample, _ = take_sample(
                        policy=policy, limits=limits, artifacts=artifact_paths, vhdx=vhdx_paths,
                        baseline=baseline, seq=seq, prev_start_mono=prev_start,
                    )
                except Exception as exc:  # monitoring failure: fail closed
                    with shared["lock"]:
                        shared["monitor_error"] = f"{type(exc).__name__}: {exc}"
                        set_abort_locked("monitor_error", EXIT_MONITOR)
                    evidence.event("monitor_error", error=f"{type(exc).__name__}: {exc}")
                    return
                breaches = evaluate_metrics(sample, limits)
                with shared["lock"]:
                    peaks.update(sample)
                    shared["last_sample"] = sample
                    shared["last_success_mono"] = time.monotonic()
                    shared["seq"] = seq
                    shared["sample_count"] += 1
                    try:
                        evidence.sample(sample, breaches)
                        write_json_atomic(state_file, {"finished": False, "phase": "running", "baseline": baseline, "peaks": peaks.data, "last_sample": sample})
                    except Exception as exc:
                        shared["monitor_error"] = f"evidence_write_error: {type(exc).__name__}: {exc}"
                        set_abort_locked("monitor_error", EXIT_MONITOR)
                        return
                    if breaches:
                        reason = f"threshold:{breaches[0]['metric']}:{breaches[0]['kind']}"
                        set_abort_locked(reason, EXIT_THRESHOLD)
                        evidence.event("threshold_breach", breaches=breaches, sample_seq=seq)
                        return
                    interval_recorded = sample.get("sample_interval_ms")
                    if interval_recorded is not None and float(interval_recorded) > float(MAX_SAMPLE_INTERVAL_MS):
                        set_abort_locked("monitor_interval_exceeded", EXIT_MONITOR)
                        evidence.event("monitor_interval_exceeded", sample_interval_ms=interval_recorded, max_ms=MAX_SAMPLE_INTERVAL_MS)
                        return
                prev_start = s_start
                seq += 1
                stop_wait = max(0.0, interval_s - (time.monotonic() - s_start))
                shared["stop_event"].wait(stop_wait)
            return

        monitor_thread = threading.Thread(target=monitor_loop, name="f-watchdog-monitor", daemon=True)
        monitor_thread.start()

        child_rc: Optional[int] = None
        loop_break = "child_exited"
        while True:
            if cancel_event.is_set():
                sig = cancel_name["signal"] or "signal"
                with shared["lock"]:
                    set_abort_locked(f"cancelled:{sig}", EXIT_CANCELLED)
                    if shared["abort_reason"] == f"cancelled:{sig}":
                        evidence.event("cancelled", signal=sig)
                loop_break = "abort"
                break
            if cancel_file is not None and cancel_file.exists():
                with shared["lock"]:
                    set_abort_locked("cancelled_by_file", EXIT_CANCELLED)
                    evidence.event("cancelled", cancel_file=str(cancel_file))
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
                with shared["lock"]:
                    set_abort_locked("monitor_stale", EXIT_MONITOR)
                    evidence.event("monitor_stale", last_success_age_ms=round((time.monotonic() - last_success) * 1000.0, 3))
                loop_break = "abort"
                break
            rc = child.poll()
            if rc is not None:
                child_rc = rc
                loop_break = "child_exited"
                break
            time.sleep(0.02)

        child_out.close(); child_err.close()
        evidence.event("loop_exit", reason=loop_break, child_poll=child.poll())
        # Stop monitor thread before taking the final sample.
        shared["stop_event"].set()
        monitor_thread.join(timeout=max(0.5, min(2.0, limits.max_sample_gap_ms / 1000.0)))
        monitor_alive = monitor_thread.is_alive()

        with shared["lock"]:
            abort_reason = shared["abort_reason"]
            abort_code = shared["abort_code"]
            monitor_error = shared["monitor_error"]
            last_sample = shared["last_sample"]

        final_sample = last_sample
        final_breaches: list[dict[str, Any]] = []
        primary_reason: Optional[str] = None
        primary_code: Optional[int] = None

        if monitor_alive:
            primary_reason = "monitor_thread_stalled"
            primary_code = EXIT_MONITOR
            monitor_error = monitor_error or "monitor thread did not stop within bound"
            evidence.event("monitor_stalled", detail=monitor_error)
        elif abort_reason is not None:
            primary_reason = abort_reason
            primary_code = int(abort_code)
        else:
            # Monitor stopped cleanly and no abort was raised. Take one final
            # synchronous sample after the child has exited.
            try:
                final_sample, _ = take_sample(
                    policy=policy, limits=limits, artifacts=artifact_paths, vhdx=vhdx_paths,
                    baseline=baseline, seq=int(shared["seq"]) + 1, prev_start_mono=None,
                )
                final_breaches = evaluate_metrics(final_sample, limits)
                peaks.update(final_sample)
                evidence.sample(final_sample, final_breaches)
                write_json_atomic(state_file, {"finished": False, "phase": "final_sample", "baseline": baseline, "peaks": peaks.data, "last_sample": final_sample})
                if final_breaches:
                    primary_reason = f"threshold_final:{final_breaches[0]['metric']}:{final_breaches[0]['kind']}"
                    primary_code = EXIT_THRESHOLD
                    evidence.event("threshold_breach", breaches=final_breaches, sample_seq=final_sample["seq"], phase="final")
                elif child_rc is None:
                    primary_reason = "child_exit_unknown"
                    primary_code = EXIT_CHILD
                elif child_rc != 0:
                    primary_reason = f"child_exit_{child_rc}"
                    primary_code = EXIT_CHILD
                else:
                    primary_reason = "completed"
                    primary_code = EXIT_OK
            except Exception as exc:
                monitor_error = f"final_sample_error: {type(exc).__name__}: {exc}"
                primary_reason = "monitor_error_final"
                primary_code = EXIT_MONITOR
                evidence.event("monitor_error", error=monitor_error, phase="final")

        assert primary_reason is not None and primary_code is not None

        # Normal success: child exited 0, monitoring healthy, no breach; no hooks.
        if primary_code == EXIT_OK:
            child_info = {
                "pid": child.pid, "started": True, "exit_code": child.poll(),
                "stop": None, "survivors": [],
            }
            evidence.event("child_exit", exit_code=child_rc, outcome="success")
            stop_result = {"kind": "stop", "configured": stop_cmd is not None, "executed": False, "skipped_reason": "success", "success": True}
            rollback_result = {"kind": "rollback", "configured": rollback_cmd is not None, "executed": False, "skipped_reason": "success", "success": True}
            write_json_atomic(log_dir / "stop.json", stop_result)
            write_json_atomic(log_dir / "rollback.json", rollback_result)
            return finish(primary_reason=primary_reason, primary_code=primary_code, child_info=child_info, stop_result=stop_result, rollback_result=rollback_result, final_sample=final_sample, final_breaches=final_breaches, monitor_error=monitor_error)

        # Abort/failure cleanup: stop child tree, then stop hook (in-distro work), then rollback hook.
        evidence.event("abort", reason=primary_reason, primary_exit_code=primary_code)
        child_info = {"pid": child.pid, "started": True, "initial_exit_code": child.poll()}
        stop_tree = terminate_child_process_tree(child, limits.child_grace_ms)
        child_info["stop"] = stop_tree
        child_info["exit_code"] = stop_tree.get("exit_code")
        child_info["survivors"] = stop_tree.get("survivors", [])
        evidence.event("child_stopped", stop=stop_tree)
        stop_result = run_hook("stop", stop_cmd, limits.stop_timeout_ms, log_dir, policy.root)
        evidence.event("stop_hook", result=stop_result)
        rollback_result = run_hook("rollback", rollback_cmd, limits.rollback_timeout_ms, log_dir, policy.root)
        evidence.event("rollback_hook", result=rollback_result)
        if monitor_error and primary_code == EXIT_MONITOR:
            primary_reason = primary_reason + f":{monitor_error}"
        return finish(
            primary_reason=primary_reason, primary_code=primary_code, child_info=child_info,
            stop_result=stop_result, rollback_result=rollback_result,
            final_sample=final_sample, final_breaches=final_breaches, monitor_error=monitor_error,
        )
    except Exception as exc:
        # Last-resort fail-closed evidence; never mask with success.
        try:
            evidence.event("fatal", error=f"{type(exc).__name__}: {exc}")
        except Exception:
            pass
        try:
            summary = {
                "schema": SCHEMA, "run_id": log_dir.name, "started_utc": started_utc,
                "finished_utc": utc_now(), "status": "fatal", "primary_reason": f"fatal:{type(exc).__name__}:{exc}",
                "primary_exit_code": EXIT_CONFIG, "final_exit_code": EXIT_CONFIG, "exit_code": EXIT_CONFIG,
                "peaks": peaks.data,
            }
            write_json_atomic(log_dir / "summary.json", summary)
            write_json_atomic(log_dir / "exit-code.txt", EXIT_CONFIG)
        except Exception:
            pass
        try:
            evidence.close()
        except Exception:
            pass
        print(f"FATAL: {type(exc).__name__}: {exc}", file=sys.stderr)
        return EXIT_CONFIG


if __name__ == "__main__":
    raise SystemExit(run_watchdog(parse_args(sys.argv[1:])))
