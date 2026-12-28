#!/usr/bin/env python3
"""F:-only outer supervisor for R8a T3 (dry-run/mocks only in T3a).

Responsibilities beyond the watchdog:
- create the new run root, launch the watchdog with a separate new guard-log
  subdirectory (so run artifacts such as the binary copy exist before the guard
  baseline while the guard log dir remains new);
- run an independent guest metrics probe loop (argv configured by the approved
  run config; mocks only in T3a) writing a fresh F:-local snapshot, including
  ready=false heartbeats while the future distro is not yet available;
- independently monitor the watchdog heartbeat file and process liveness; on
  heartbeat loss/hang or watchdog stop/rollback failure, terminate only the
  watchdog/known child processes, invoke bounded emergency stop and rollback
  hooks once, report residuals and never restart blindly.

This script performs no WSL/Docker/Podman/registry/C: action itself.
"""

from __future__ import annotations

import argparse
import json
import os
import signal
import subprocess
import sys
import threading
import time
from pathlib import Path
from typing import Any, Optional

HERE = Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))
import f_only_watchdog as fw  # noqa: E402
from t3_hooks import HookError, read_json_file, resolve_under_f, utc_now  # noqa: E402

MAX_HEARTBEAT_BYTES = 64 * 1024
MAX_PROBE_OUTPUT_BYTES = 64 * 1024


def validate_argv(value: Any, label: str) -> list[str]:
    if not isinstance(value, list) or not value or not all(isinstance(x, str) and x != "" for x in value):
        raise HookError(f"{label} must be a non-empty argv array")
    return value


def load_supervisor_config(config_path: Path, f_root: Path) -> dict[str, Any]:
    cfg_path = resolve_under_f(f_root, str(config_path), "supervisor config", must_exist=True)
    cfg = read_json_file(cfg_path, "supervisor config")
    if not isinstance(cfg, dict) or cfg.get("schema") != "r8a-t3-supervisor/v1":
        raise HookError("supervisor config schema must be r8a-t3-supervisor/v1")
    if not isinstance(cfg.get("run_id"), str) or not cfg["run_id"]:
        raise HookError("run_id must be non-empty string")
    run_dir = resolve_under_f(f_root, str(cfg.get("run_dir", "")), "run_dir", must_exist=False)
    if run_dir.exists():
        raise HookError(f"run_dir must not exist before run: {run_dir}")
    guard_dir = resolve_under_f(f_root, str(cfg.get("guard_dir", "")), "guard_dir", must_exist=False)
    if guard_dir.exists():
        raise HookError(f"guard_dir must not exist before run: {guard_dir}")
    try:
        common = os.path.commonpath([str(run_dir), str(guard_dir)])
    except ValueError as exc:
        raise HookError("guard_dir must be under run_dir") from exc
    if common != str(run_dir) or guard_dir == run_dir:
        raise HookError("guard_dir must be a strict subdirectory of run_dir")
    cfg["_run_dir"] = run_dir
    cfg["_guard_dir"] = guard_dir
    hb = cfg.get("heartbeat_max_age_ms", 3000)
    poll = cfg.get("poll_interval_ms", 100)
    max_run = cfg.get("max_run_ms", None)
    for name, val in (("heartbeat_max_age_ms", hb), ("poll_interval_ms", poll)):
        if not isinstance(val, int) or isinstance(val, bool) or val <= 0:
            raise HookError(f"{name} must be positive integer")
    if max_run is not None and (not isinstance(max_run, int) or isinstance(max_run, bool) or max_run <= 0):
        raise HookError("max_run_ms must be positive integer when present")
    cfg["_heartbeat_max_age_ms"] = hb
    cfg["_poll_interval_ms"] = poll
    cfg["_max_run_ms"] = max_run
    wd = cfg.get("watchdog")
    if not isinstance(wd, dict):
        raise HookError("watchdog section missing")
    cfg["watchdog_argv"] = validate_argv(wd.get("argv"), "watchdog.argv")
    cfg["heartbeat_file"] = resolve_under_f(f_root, str(wd.get("heartbeat_file", "")), "watchdog.heartbeat_file", must_exist=False)
    cfg["summary_file"] = resolve_under_f(f_root, str(wd.get("summary_file", "")), "watchdog.summary_file", must_exist=False)
    gp = cfg.get("guest_probe")
    if not isinstance(gp, dict):
        raise HookError("guest_probe section missing")
    cfg["guest_probe_argv"] = validate_argv(gp.get("argv"), "guest_probe.argv")
    if gp.get("read_only") is not True:
        raise HookError("guest_probe.read_only must be true; the probe must never start/boot a stopped distro or mutate it")
    gp_interval = gp.get("interval_ms", 250)
    gp_timeout = gp.get("timeout_ms", 1000)
    for name, val in (("guest_probe.interval_ms", gp_interval), ("guest_probe.timeout_ms", gp_timeout)):
        if not isinstance(val, int) or isinstance(val, bool) or val <= 0:
            raise HookError(f"{name} must be positive integer")
    cfg["guest_probe_interval_ms"] = gp_interval
    cfg["guest_probe_timeout_ms"] = gp_timeout
    cfg["guest_metrics_file"] = resolve_under_f(f_root, str(gp.get("metrics_file", "")), "guest_probe.metrics_file", must_exist=False)
    em = cfg.get("emergency")
    if not isinstance(em, dict):
        raise HookError("emergency section missing")
    cfg["emergency_stop_argv"] = validate_argv(em.get("stop_argv"), "emergency.stop_argv")
    cfg["emergency_rollback_argv"] = validate_argv(em.get("rollback_argv"), "emergency.rollback_argv")
    for name in ("stop_timeout_ms", "rollback_timeout_ms"):
        val = em.get(name, 30_000)
        if not isinstance(val, int) or isinstance(val, bool) or val <= 0:
            raise HookError(f"emergency.{name} must be positive integer")
    cfg["emergency_stop_timeout_ms"] = int(em.get("stop_timeout_ms", 30_000))
    cfg["emergency_rollback_timeout_ms"] = int(em.get("rollback_timeout_ms", 30_000))
    return cfg


def read_heartbeat(path: Path) -> Optional[dict[str, Any]]:
    try:
        st = os.lstat(path)
        if st.st_size > MAX_HEARTBEAT_BYTES or not os.path.isfile(path):
            return None
        data = json.loads(path.read_text(encoding="utf-8"))
        return data if isinstance(data, dict) else None
    except Exception:
        return None


class GuestProbe:
    def __init__(self, argv: list[str], interval_ms: int, timeout_ms: int, metrics_file: Path, work_dir: Path):
        self.argv = argv
        self.interval_s = max(0.05, interval_ms / 1000.0)
        self.timeout_s = max(0.05, timeout_ms / 1000.0)
        self.metrics_file = metrics_file
        self.work_dir = work_dir
        self._stop = threading.Event()
        self._lock = threading.Lock()
        self._proc: Optional[subprocess.Popen[bytes]] = None
        self._seq = 0
        self._thread: Optional[threading.Thread] = None
        self.last_status: dict[str, Any] = {"ready": False, "error": "not_run"}

    def _write_metrics(self, payload: dict[str, Any]) -> None:
        with self._lock:
            self._seq += 1
            payload = dict(payload)
            payload["observed_at"] = utc_now()
            payload["probe_seq"] = self._seq
            self.last_status = payload
            try:
                fw.write_json_atomic(self.metrics_file, payload)
            except Exception as exc:
                self.last_status = {"ready": False, "error": f"metrics_write_error:{type(exc).__name__}:{exc}"}

    def probe_once(self) -> None:
        if self._stop.is_set():
            return
        proc: Optional[subprocess.Popen[bytes]] = None
        try:
            proc = subprocess.Popen(
                self.argv, cwd=str(self.work_dir), stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True,
            )
            with self._lock:
                self._proc = proc
            try:
                out, err = proc.communicate(timeout=self.timeout_s)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(int(proc.pid), signal.SIGTERM)
                except OSError:
                    pass
                try:
                    out, err = proc.communicate(timeout=0.5)
                except subprocess.TimeoutExpired:
                    try:
                        os.killpg(int(proc.pid), signal.SIGKILL)
                    except OSError:
                        pass
                    try:
                        out, err = proc.communicate(timeout=1.0)
                    except subprocess.TimeoutExpired:
                        out, err = b"", b""
                self._write_metrics({"ready": False, "error": "probe_timeout"})
                return
            if proc.returncode != 0:
                self._write_metrics({"ready": False, "error": f"probe_exit_{proc.returncode}"})
                return
            if len(out) > MAX_PROBE_OUTPUT_BYTES:
                self._write_metrics({"ready": False, "error": "probe_output_too_large"})
                return
            data = json.loads(out.decode("utf-8"))
            if not isinstance(data, dict) or not isinstance(data.get("ready"), bool):
                self._write_metrics({"ready": False, "error": "probe_schema_invalid"})
                return
            distro_state = data.get("distro_state")
            if distro_state is not None and distro_state not in ("running", "stopped", "starting", "unknown"):
                self._write_metrics({"ready": False, "error": "probe_fields_invalid"})
                return
            if data["ready"]:
                free = data.get("guest_free_bytes")
                run_bytes = data.get("guest_run_bytes")
                if not isinstance(free, int) or isinstance(free, bool) or free < 0 or not isinstance(run_bytes, int) or isinstance(run_bytes, bool) or run_bytes < 0:
                    self._write_metrics({"ready": False, "error": "probe_fields_invalid"})
                    return
                if distro_state is not None and distro_state != "running":
                    self._write_metrics({"ready": False, "error": "probe_fields_invalid"})
                    return
                payload: dict[str, Any] = {"ready": True, "guest_free_bytes": free, "guest_run_bytes": run_bytes}
                if isinstance(data.get("guest_used_bytes"), int):
                    payload["guest_used_bytes"] = int(data["guest_used_bytes"])
                if distro_state is not None:
                    payload["distro_state"] = distro_state
                self._write_metrics(payload)
            else:
                payload = {"ready": False, "error": str(data.get("error", "probe_not_ready"))}
                # Only an explicit probe-reported stopped state may authorize the
                # R5 terminal transition.  Timeouts/nonzero/parse errors and
                # arbitrary ready=false errors never carry distro_state.
                if distro_state is not None:
                    payload["distro_state"] = distro_state
                self._write_metrics(payload)
        except Exception as exc:
            self._write_metrics({"ready": False, "error": f"probe_error:{type(exc).__name__}:{exc}"})
        finally:
            with self._lock:
                if self._proc is proc:
                    self._proc = None

    def _run(self) -> None:
        while not self._stop.is_set():
            self.probe_once()
            self._stop.wait(self.interval_s)

    def start(self) -> None:
        # One synchronous probe establishes a fresh ready=false or ready=true
        # snapshot before the watchdog preflight.
        self.probe_once()
        self._thread = threading.Thread(target=self._run, name="r8a-guest-probe", daemon=True)
        self._thread.start()

    def stop(self, timeout: float = 1.0) -> None:
        self._stop.set()
        with self._lock:
            proc = self._proc
        if proc is not None and proc.poll() is None:
            try:
                os.killpg(int(proc.pid), signal.SIGTERM)
            except OSError:
                pass
            try:
                proc.wait(timeout=0.5)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(int(proc.pid), signal.SIGKILL)
                except OSError:
                    pass
                try:
                    proc.wait(timeout=0.5)
                except subprocess.TimeoutExpired:
                    pass
        if self._thread is not None:
            self._thread.join(timeout=timeout)


def cleanup_summary_verified(summary: Optional[dict[str, Any]]) -> tuple[bool, Optional[str]]:
    if not isinstance(summary, dict):
        return False, "summary_missing"
    if summary.get("cleanup_verified") is not True:
        return False, "cleanup_not_verified"
    stop = summary.get("stop")
    rollback = summary.get("rollback")
    if not isinstance(stop, dict) or stop.get("success") is not True:
        return False, "stop_not_verified"
    if not isinstance(rollback, dict) or rollback.get("success") is not True:
        return False, "rollback_not_verified"
    if summary.get("stop_failed") or summary.get("rollback_failed"):
        return False, "cleanup_failed_flags"
    return True, None


def run_supervisor(args: argparse.Namespace) -> int:
    f_root = Path(args.f_root).resolve(strict=True)
    if not f_root.is_dir():
        raise HookError("f_root is not a directory")
    cfg = load_supervisor_config(Path(args.config), f_root)
    run_dir: Path = cfg["_run_dir"]
    guard_dir: Path = cfg["_guard_dir"]
    supervisor_dir = run_dir / "supervisor"
    try:
        run_dir.mkdir(parents=False, exist_ok=False)
        supervisor_dir.mkdir(parents=False, exist_ok=False)
    except OSError as exc:
        raise HookError(f"cannot create run/supervisor dirs: {exc}") from exc
    started_utc = utc_now()
    started_mono = time.monotonic()
    fw.enable_child_subreaper()
    baseline_desc = {pid: st for pid, st in fw.collect_descendants(os.getpid())}

    probe = GuestProbe(
        cfg["guest_probe_argv"], cfg["guest_probe_interval_ms"], cfg["guest_probe_timeout_ms"],
        cfg["guest_metrics_file"], run_dir,
    )
    probe.start()

    watchdog_out = open(supervisor_dir / "watchdog.stdout", "wb")
    watchdog_err = open(supervisor_dir / "watchdog.stderr", "wb")
    watchdog_proc: Optional[subprocess.Popen[bytes]] = None
    emergency_trigger: Optional[str] = None
    emergency_results: dict[str, Any] = {}
    residuals: list[dict[str, Any]] = []
    watchdog_rc: Optional[int] = None
    watchdog_summary: Optional[dict[str, Any]] = None
    heartbeat_state = {"last_mono": None, "last_file_mtime": None, "age_ms": None, "pid_match": False}
    final_code = fw.EXIT_CONFIG
    try:
        watchdog_proc = subprocess.Popen(
            cfg["watchdog_argv"], cwd=str(run_dir), stdin=subprocess.DEVNULL,
            stdout=watchdog_out, stderr=watchdog_err, start_new_session=True,
        )
        last_hb_mono: Optional[float] = None
        hang = False
        while True:
            rc = watchdog_proc.poll()
            if rc is not None:
                watchdog_rc = rc
                break
            now = time.monotonic()
            hb = read_heartbeat(cfg["heartbeat_file"])
            hb_ok = False
            if isinstance(hb, dict):
                hb_mono = hb.get("mono")
                if isinstance(hb_mono, (int, float)) and isinstance(hb.get("pid"), int) and hb.get("pid") == watchdog_proc.pid:
                    age_ms = max(0.0, (now - float(hb_mono)) * 1000.0)
                    heartbeat_state["age_ms"] = round(age_ms, 3)
                    heartbeat_state["pid_match"] = True
                    if age_ms <= cfg["_heartbeat_max_age_ms"]:
                        hb_ok = True
                        last_hb_mono = hb_mono
            if not hb_ok:
                if last_hb_mono is None:
                    age_since_start_ms = (now - started_mono) * 1000.0
                    if age_since_start_ms > cfg["_heartbeat_max_age_ms"]:
                        hang = True
                elif (now - float(last_hb_mono)) * 1000.0 > cfg["_heartbeat_max_age_ms"]:
                    hang = True
            if cfg["_max_run_ms"] is not None and (now - started_mono) * 1000.0 > cfg["_max_run_ms"]:
                hang = True
                emergency_trigger = "supervisor_max_run_exceeded"
            if hang:
                emergency_trigger = emergency_trigger or "watchdog_heartbeat_loss_or_hang"
                # Boundedly stop only our watchdog process group and its known
                # heartbeat child (PID + starttime validated).
                last_hb = read_heartbeat(cfg["heartbeat_file"])
                child_known: Optional[tuple[int, int]] = None
                if isinstance(last_hb, dict) and isinstance(last_hb.get("child"), dict):
                    cp = last_hb["child"].get("pid")
                    cst = last_hb["child"].get("starttime")
                    if isinstance(cp, int) and isinstance(cst, int) and fw.proc_is_alive(cp, cst):
                        child_known = (cp, cst)
                try:
                    os.killpg(int(watchdog_proc.pid), signal.SIGTERM)
                except OSError:
                    pass
                try:
                    watchdog_proc.wait(timeout=1.0)
                except subprocess.TimeoutExpired:
                    try:
                        os.killpg(int(watchdog_proc.pid), signal.SIGKILL)
                    except OSError:
                        pass
                    try:
                        watchdog_proc.wait(timeout=1.0)
                    except subprocess.TimeoutExpired:
                        pass
                watchdog_rc = watchdog_proc.poll()
                stop_info: list[dict[str, Any]] = []
                if child_known is not None:
                    owned = fw.stop_owned_pids([child_known], 1500)
                    stop_info.append({"child": {"pid": child_known[0], "starttime": child_known[1]}, "stop": owned})
                # Also handle descendants that reparented to our subreaper.
                stage_desc = [(p, st) for p, st in fw.collect_descendants(os.getpid()) if p not in baseline_desc and (watchdog_proc is None or p != watchdog_proc.pid)]
                if stage_desc:
                    owned2 = fw.stop_owned_pids(stage_desc, 1500)
                    stop_info.append({"descendants": [{"pid": p, "starttime": st} for p, st in stage_desc], "stop": owned2})
                emergency_results["watchdog_stop"] = stop_info
                break
            time.sleep(max(0.02, cfg["_poll_interval_ms"] / 1000.0))

        # Read watchdog summary if available; decide whether a fallback hook pass is needed.
        try:
            wd_summary = read_json_file(cfg["summary_file"], "watchdog summary") if cfg["summary_file"].exists() else None
        except Exception:
            wd_summary = None
        watchdog_summary = wd_summary if isinstance(wd_summary, dict) else None
        if emergency_trigger is None:
            abnormal = watchdog_rc is None or watchdog_rc in (fw.EXIT_STOP_FAILED, fw.EXIT_ROLLBACK_FAILED)
            cleanup_verified, cleanup_reason = cleanup_summary_verified(watchdog_summary)
            if watchdog_summary is None or watchdog_summary.get("final_exit_code") != watchdog_rc:
                abnormal = True
                cleanup_reason = cleanup_reason or "summary_exit_mismatch"
            elif not cleanup_verified:
                abnormal = True
            if watchdog_summary and (watchdog_summary.get("stop_failed") or watchdog_summary.get("rollback_failed")):
                abnormal = True
            if abnormal:
                emergency_trigger = f"watchdog_abnormal_exit:{watchdog_rc}" + (f":cleanup_unverified:{cleanup_reason}" if cleanup_reason else "")

        if emergency_trigger is not None:
            safe_dir = supervisor_dir
            # One bounded emergency pass: stop then rollback; never restart watchdog.
            em_stop = fw.run_hook("supervisor-emergency-stop", cfg["emergency_stop_argv"], cfg["emergency_stop_timeout_ms"], safe_dir, run_dir)
            em_rb = fw.run_hook("supervisor-emergency-rollback", cfg["emergency_rollback_argv"], cfg["emergency_rollback_timeout_ms"], safe_dir, run_dir)
            emergency_results["stop"] = em_stop
            emergency_results["rollback"] = em_rb
            final_code = fw.EXIT_SUPERVISOR
        else:
            final_code = int(watchdog_rc if watchdog_rc is not None else fw.EXIT_SUPERVISOR)

        # Stop guest probe and report any remaining supervised descendants.
        probe.stop(timeout=1.0)
        time.sleep(0.05)
        remaining = []
        for pid, st in fw.collect_descendants(os.getpid()):
            if pid not in baseline_desc:
                if watchdog_proc is not None and pid == watchdog_proc.pid and watchdog_proc.poll() is not None:
                    continue
                remaining.append({"pid": pid, "starttime": st})
        residuals.extend(remaining)
        if residuals and final_code == fw.EXIT_OK:
            final_code = fw.EXIT_SUPERVISOR
        summary = {
            "schema": "r8a-t3-supervisor-status/v1",
            "run_id": cfg["run_id"],
            "started_utc": started_utc,
            "finished_utc": utc_now(),
            "duration_ms": round((time.monotonic() - started_mono) * 1000.0, 3),
            "run_dir": str(run_dir),
            "guard_dir": str(guard_dir),
            "watchdog_pid": watchdog_proc.pid if watchdog_proc is not None else None,
            "watchdog_exit_code": watchdog_rc,
            "watchdog_summary_present": watchdog_summary is not None,
            "watchdog_final_exit_code": watchdog_summary.get("final_exit_code") if watchdog_summary else None,
            "watchdog_cleanup_verified": cleanup_summary_verified(watchdog_summary)[0],
            "heartbeat_monitoring": heartbeat_state,
            "emergency_trigger": emergency_trigger,
            "emergency": emergency_results,
            "guest_probe_last": probe.last_status,
            "residuals": residuals,
            "final_exit_code": final_code,
            "restarted_watchdog": False,
        }
        fw.safe_write_json(run_dir / "supervisor-status.json", summary)
        print(json.dumps({"schema": "r8a-t3-supervisor/v1", "run_id": cfg["run_id"], "final_exit_code": final_code, "emergency_trigger": emergency_trigger, "residuals": residuals}, ensure_ascii=False))
        return final_code
    finally:
        try:
            probe.stop(timeout=1.0)
        except Exception:
            pass
        try:
            watchdog_out.close()
            watchdog_err.close()
        except Exception:
            pass
        # If an unexpected supervisor error left our watchdog child alive, stop
        # only that child group bounded; hooks are not blindly restarted.
        if watchdog_proc is not None and watchdog_proc.poll() is None:
            try:
                os.killpg(int(watchdog_proc.pid), signal.SIGTERM)
            except OSError:
                pass
            try:
                watchdog_proc.wait(timeout=1.0)
            except subprocess.TimeoutExpired:
                try:
                    os.killpg(int(watchdog_proc.pid), signal.SIGKILL)
                except OSError:
                    pass


def build_args(argv: Optional[list[str]] = None) -> argparse.Namespace:
    p = argparse.ArgumentParser(description="F:-only outer supervisor for R8a T3 (dry-run/mocks only)")
    p.add_argument("--f-root", default="/mnt/f")
    p.add_argument("--config", required=True)
    return p.parse_args(argv)


def main(argv: Optional[list[str]] = None) -> int:
    try:
        args = build_args(argv)
        return run_supervisor(args)
    except Exception as exc:
        print(json.dumps({"schema": "r8a-t3-supervisor/v1", "error": f"{type(exc).__name__}: {exc}"}, ensure_ascii=False), file=sys.stderr)
        return fw.EXIT_SUPERVISOR


if __name__ == "__main__":
    raise SystemExit(main())
