#!/usr/bin/env python3
"""F:-only bounded stage runner (watchdog child; dry-run/mocks only in T3a).

Runs a configured ordered list of stage argv arrays without a shell.  Each
stage has a hard timeout; timeout/nonzero stops the remaining stages.  The
runner sets PR_SET_CHILD_SUBREAPER so detached/reparented stage descendants are
detected and stopped, and exits nonzero if any work escaped, so the watchdog
never mistakes a launcher exit 0 for a clean run.

No WSL/Docker/Podman/registry call is made by this script; stage argv and all
logs/config live under --f-root (`/mnt/f`).
"""

from __future__ import annotations

import argparse
import json
import os
import re
import signal
import subprocess
import sys
import time
from pathlib import Path
from typing import Any, Optional

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))
import f_only_watchdog as fw  # noqa: E402
from t3_hooks import HookError, read_json_file, resolve_under_f, utc_now  # noqa: E402

STAGE_NAME_RE = re.compile(r"^[A-Za-z0-9][A-Za-z0-9._-]{0,63}$")


def load_stage_config(config_path: Path, f_root: Path) -> dict[str, Any]:
    cfg_path = resolve_under_f(f_root, str(config_path), "stage config", must_exist=True)
    cfg = read_json_file(cfg_path, "stage config")
    if not isinstance(cfg, dict) or cfg.get("schema") != "r8a-t3-stages/v1":
        raise HookError("stage config schema must be r8a-t3-stages/v1")
    if not isinstance(cfg.get("run_id"), str) or not cfg["run_id"]:
        raise HookError("run_id must be non-empty string")
    run_dir = resolve_under_f(f_root, str(cfg.get("run_dir", "")), "run_dir", must_exist=True, want_dir=True)
    cfg["_run_dir"] = run_dir
    stages = cfg.get("stages")
    if not isinstance(stages, list) or not stages:
        raise HookError("stages must be a non-empty list")
    seen = set()
    normalized = []
    for idx, stage in enumerate(stages):
        if not isinstance(stage, dict):
            raise HookError(f"stages[{idx}] must be an object")
        name = stage.get("name")
        if not isinstance(name, str) or not STAGE_NAME_RE.match(name) or name in seen:
            raise HookError(f"stages[{idx}].name invalid/duplicate")
        seen.add(name)
        argv = stage.get("argv")
        if not isinstance(argv, list) or not argv or not all(isinstance(x, str) and x != "" for x in argv):
            raise HookError(f"stages[{idx}].argv must be non-empty argv array")
        timeout_ms = stage.get("timeout_ms", 120_000)
        if not isinstance(timeout_ms, int) or isinstance(timeout_ms, bool) or timeout_ms <= 0:
            raise HookError(f"stages[{idx}].timeout_ms must be positive integer")
        marker_raw = stage.get("guest_restart_marker")
        marker_path = None
        if marker_raw is not None:
            marker_path = resolve_under_f(f_root, str(marker_raw), f"stages[{idx}].guest_restart_marker", must_exist=False)
            if marker_path.exists():
                raise HookError(f"stages[{idx}].guest_restart_marker must not pre-exist: {marker_path}")
        normalized.append({"name": name, "argv": argv, "timeout_ms": timeout_ms, "_guest_restart_marker": marker_path})
    cfg["_stages"] = normalized
    return cfg


def terminate_group(proc: subprocess.Popen[bytes], grace_s: float = 0.5) -> None:
    if proc.poll() is not None:
        return
    try:
        os.killpg(int(proc.pid), signal.SIGTERM)
    except OSError:
        pass
    try:
        proc.wait(timeout=grace_s)
        return
    except subprocess.TimeoutExpired:
        pass
    try:
        os.killpg(int(proc.pid), signal.SIGKILL)
    except OSError:
        pass
    try:
        proc.wait(timeout=1.0)
    except subprocess.TimeoutExpired:
        try:
            os.kill(int(proc.pid), signal.SIGKILL)
        except OSError:
            pass


def run_runner(args: argparse.Namespace) -> int:
    f_root = Path(args.f_root).resolve(strict=True)
    if not f_root.is_dir():
        raise HookError("f_root is not a directory")
    cfg = load_stage_config(Path(args.config), f_root)
    run_dir: Path = cfg["_run_dir"]
    stages = cfg["_stages"]
    if args.dry_run:
        print(json.dumps({
            "schema": "r8a-t3-stages/v1",
            "dry_run": True,
            "run_id": cfg["run_id"],
            "run_dir": str(run_dir),
            "stages": [s["name"] for s in stages],
            "guest_restart_markers": [str(s["_guest_restart_marker"]) for s in stages if s["_guest_restart_marker"] is not None],
        }, ensure_ascii=False))
        return 0

    fw.enable_child_subreaper()
    baseline = {pid: st for pid, st in fw.collect_descendants(os.getpid())}
    results: list[dict[str, Any]] = []
    failed = False
    started_utc = utc_now()
    t_all = time.monotonic()
    for stage in stages:
        name = stage["name"]
        argv = stage["argv"]
        timeout_ms = stage["timeout_ms"]
        out_path = run_dir / f"stage-{name}.stdout"
        err_path = run_dir / f"stage-{name}.stderr"
        rec: dict[str, Any] = {
            "name": name,
            "argv": argv,
            "timeout_ms": timeout_ms,
            "started_utc": utc_now(),
            "finished_utc": None,
            "duration_ms": None,
            "exit_code": None,
            "timed_out": False,
            "success": False,
            "stdout_path": str(out_path),
            "stderr_path": str(err_path),
            "errors": [],
            "escaped_processes": [],
            "guest_restart_marker": str(stage["_guest_restart_marker"]) if stage["_guest_restart_marker"] is not None else None,
        }
        proc = None
        marker = stage.get("_guest_restart_marker")
        try:
            if marker is not None:
                # Declare the approved bounded guest restart transition before
                # the stage can terminate the distro.  The watchdog keeps all
                # host/VHDX/artifact monitoring and the original budget
                # baseline; it only permits guest ready=false within the
                # configured deadline/count.  A stage may declare one marker.
                if marker.exists():
                    raise HookError(f"guest_restart_marker already exists: {marker}")
                fw.write_json_atomic(marker, {
                    "schema": "r8a-t3-guest-restart/v1",
                    "run_id": cfg["run_id"],
                    "request_id": f"{cfg['run_id']}:{name}",
                    "declared_utc": utc_now(),
                })
            with open(out_path, "wb") as out_fh, open(err_path, "wb") as err_fh:
                try:
                    proc = subprocess.Popen(
                        argv, cwd=str(run_dir), stdin=subprocess.DEVNULL,
                        stdout=out_fh, stderr=err_fh, start_new_session=True,
                    )
                except OSError as exc:
                    rec["errors"].append(f"spawn_failed:{type(exc).__name__}:{exc}")
                    rec["exit_code"] = 127
                else:
                    try:
                        rec["exit_code"] = proc.wait(timeout=timeout_ms / 1000.0)
                    except subprocess.TimeoutExpired:
                        rec["timed_out"] = True
                        terminate_group(proc)
                        rec["exit_code"] = proc.poll()
                        rec["errors"].append(f"stage_timeout_{timeout_ms}ms")
        except Exception as exc:
            rec["errors"].append(f"stage_io_error:{type(exc).__name__}:{exc}")
            if proc is not None:
                terminate_group(proc)
                rec["exit_code"] = proc.poll()
        finally:
            if proc is not None and proc.poll() is None:
                terminate_group(proc)
                rec["exit_code"] = proc.poll()
            escaped_pairs = [(pid, st) for pid, st in fw.collect_descendants(os.getpid()) if pid not in baseline]
            if escaped_pairs:
                rec["escaped_processes"] = [{"pid": p, "starttime": st} for p, st in escaped_pairs]
                stopped = fw.stop_owned_pids(escaped_pairs, 1000)
                rec["escaped_stop"] = stopped
                if not stopped["stopped"]:
                    rec["errors"].append("escaped_stage_processes_remaining")
                else:
                    rec["errors"].append("escaped_stage_processes_stopped")
        rec["finished_utc"] = utc_now()
        rec["duration_ms"] = None
        rec["success"] = rec["exit_code"] == 0 and not rec["timed_out"] and not rec["errors"]
        results.append(rec)
        fw.safe_write_json(run_dir / "stage-results.json", {
            "schema": "r8a-t3-stage-results/v1",
            "run_id": cfg["run_id"],
            "started_utc": started_utc,
            "stages": results,
            "finished": False,
        })
        if not rec["success"]:
            failed = True
            break
    fw.safe_write_json(run_dir / "stage-results.json", {
        "schema": "r8a-t3-stage-results/v1",
        "run_id": cfg["run_id"],
        "started_utc": started_utc,
        "finished_utc": utc_now(),
        "duration_ms": round((time.monotonic() - t_all) * 1000.0, 3),
        "stages": results,
        "finished": True,
        "success": not failed,
    })
    print(json.dumps({"schema": "r8a-t3-stages/v1", "run_id": cfg["run_id"], "success": not failed, "stages": [{"name": r["name"], "success": r["success"], "exit_code": r["exit_code"]} for r in results]}, ensure_ascii=False))
    return 0 if not failed else 1


def build_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    p = argparse.ArgumentParser(description="F:-only bounded stage runner for R8a T3 (dry-run/mocks only)")
    p.add_argument("--f-root", default="/mnt/f")
    p.add_argument("--config", required=True)
    p.add_argument("--dry-run", action="store_true")
    return p.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    try:
        args = build_args(argv)
        return run_runner(args)
    except Exception as exc:
        print(json.dumps({"schema": "r8a-t3-stages/v1", "error": f"{type(exc).__name__}: {exc}"}, ensure_ascii=False), file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
