#!/usr/bin/env python3
"""Synthetic F:-only regression tests for PR #21 Closure #1.

No WSL/Docker/Podman/registry/C: action is executed.  All artifacts and mock
helpers live under /mnt/f/_tmp/r8a-t3a-watchdog-tests and retained as evidence.
"""

from __future__ import annotations

import json
import os
import signal
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
TEST_PATH_CLEANUP_EXACT_PATHS = (
    "/var/lib/harnessport/t3",
    "/var/lib/harnessport/t3-workspace",
    "/run/harnessport-t3",
)
WATCHDOG = HERE / "f_only_watchdog.py"
HOOKS = HERE / "t3_hooks.py"
RUNNER = HERE / "t3_stage_runner.py"
SUPERVISOR = HERE / "t3_supervisor.py"
TEST_ROOT = Path("/mnt/f/_tmp/r8a-t3a-watchdog-tests")


def pid_running(pid: int) -> bool:
    try:
        text = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8")
        state = text.rsplit(")", 1)[1].strip().split()[0]
        return state != "Z"
    except OSError:
        return False


def proc_starttime(pid: int) -> int:
    text = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8")
    return int(text.rsplit(")", 1)[1].strip().split()[19])


def wait_for(pred, timeout: float = 15.0, interval: float = 0.05):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = pred()
        if value:
            return value
        time.sleep(interval)
    return None


def write_json(path: Path, obj) -> None:
    tmp = path.with_name(path.name + f".tmp.{os.getpid()}.{time.monotonic_ns()}")
    tmp.write_text(json.dumps(obj), encoding="utf-8")
    os.replace(tmp, path)


CHILD_HELPER = r'''
import json, os, subprocess, sys, time
from pathlib import Path
run_dir = Path(sys.argv[1]); mode = sys.argv[2]
artifact = Path(sys.argv[3]) if len(sys.argv) > 3 else None
payload = int(sys.argv[4]) if len(sys.argv) > 4 else 0
detached = mode == "detached_exit"
grandchild = subprocess.Popen(
    [sys.executable, "-c", "import time; time.sleep(120)"],
    stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    start_new_session=detached,
)
pids = {"child_pid": os.getpid(), "grandchild_pid": grandchild.pid}
tmp = run_dir / "child_pids.json.tmp"
tmp.write_text(json.dumps(pids), encoding="utf-8")
os.replace(tmp, run_dir / "child_pids.json")
(run_dir / "child_ready").write_text(str(os.getpid()), encoding="utf-8")
if mode == "detached_exit":
    (run_dir / "child_detached_exit").write_text("1", encoding="utf-8")
    raise SystemExit(0)
if mode == "vhdx" and artifact is not None and payload > 0:
    with open(artifact, "ab") as fh:
        fh.write(b"v" * payload); fh.flush(); os.fsync(fh.fileno())
while True:
    time.sleep(0.2)
'''

HOOK_HELPER = r'''
import json, os, signal, sys, time
from pathlib import Path
run_dir = Path(sys.argv[1]); phase = sys.argv[2]; mode = sys.argv[3]
extra = sys.argv[4] if len(sys.argv) > 4 else None
extra2 = sys.argv[5] if len(sys.argv) > 5 else None
def stop_inproc():
    pfile = run_dir / "in_proc_pid.txt"
    if not pfile.exists():
        return None
    pid = int(pfile.read_text())
    info = {"pid": pid, "stopped": False}
    def alive():
        try:
            text = Path(f"/proc/{pid}/stat").read_text()
            return text.rsplit(")", 1)[1].strip().split()[0] != "Z"
        except OSError:
            return False
    if alive():
        try: os.kill(pid, signal.SIGTERM)
        except ProcessLookupError: pass
        deadline = time.monotonic() + 1.0
        while time.monotonic() < deadline and alive():
            time.sleep(0.02)
        if alive():
            try: os.kill(pid, signal.SIGKILL)
            except ProcessLookupError: pass
            time.sleep(0.1)
    info["stopped"] = not alive()
    return info
marker = {"phase": phase, "mode": mode, "time_mono": time.monotonic()}
if mode in ("normal", "vhdx-hide", "vhdx-spike", "fail", "sleep"):
    marker["in_proc"] = stop_inproc()
if mode == "vhdx-hide" and extra and extra2:
    p = Path(extra); away = Path(extra + ".away")
    os.replace(p, away)
    time.sleep(float(extra2))
    os.replace(away, p)
elif mode == "vhdx-spike" and extra and extra2:
    p = Path(extra); size0 = p.stat().st_size
    with open(p, "ab") as fh:
        fh.write(b"x" * int(extra2)); fh.flush(); os.fsync(fh.fileno())
    time.sleep(0.25)
    with open(p, "r+b") as fh:
        fh.truncate(size0); fh.flush(); os.fsync(fh.fileno())
(run_dir / f"{phase}.json").write_text(json.dumps(marker), encoding="utf-8")
if mode == "fail":
    raise SystemExit(9)
if mode == "sleep":
    time.sleep(30)
    raise SystemExit(0)
raise SystemExit(0)
'''

ORDER_HELPER = r'''
import json, sys, time
from pathlib import Path
path = Path(sys.argv[1]); label = sys.argv[2]
exit_code = int(sys.argv[3]) if len(sys.argv) > 3 and str(sys.argv[3]).lstrip("-").isdigit() else 0
sleep_ms = int(sys.argv[4]) if len(sys.argv) > 4 and str(sys.argv[4]).lstrip("-").isdigit() else 0
with open(path, "a", encoding="utf-8") as fh:
    fh.write(label + "\n"); fh.flush()
if sleep_ms > 0:
    time.sleep(sleep_ms / 1000.0)
raise SystemExit(exit_code)
'''

VERIFY_OWNER = r'''
import json, sys
from pathlib import Path
p = Path(sys.argv[1]); mode = sys.argv[2] if len(sys.argv) > 2 else "ok"
m = json.loads(p.read_text())
c = m["container"]
out = {
    "run_id": m["run_id"],
    "daemon": m["daemon"],
    "container_state": "present",
    "container_id": c["id"],
    "image_id": c["image_id"],
    "labels": c["labels"],
}
if mode == "mismatch":
    out["container_id"] = "0" * 64
elif mode == "wrong_daemon":
    out["daemon"] = {"id": "e" * 64, "endpoint": m["daemon"]["endpoint"]}
elif mode == "wrong_endpoint":
    out["daemon"] = {"id": m["daemon"]["id"], "endpoint": "unix:///run/harnessport-t3/other.sock"}
elif mode == "removed":
    out["container_state"] = "removed"
    out.pop("container_id", None); out.pop("image_id", None); out.pop("labels", None)
elif mode == "never_created":
    out["container_state"] = "never_created"
    out.pop("container_id", None); out.pop("image_id", None); out.pop("labels", None)
elif mode == "state_missing":
    out.pop("container_state", None)
print(json.dumps(out))
'''

WORKER = r'''
import sys, time
while True:
    time.sleep(1)
'''

WRAPPER = r'''
import importlib.util, os, signal, sys, time
from pathlib import Path
wd = sys.argv[1]; mode = sys.argv[2]; argv = sys.argv[3:]
spec = importlib.util.spec_from_file_location("wd_under_test", wd)
mod = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = mod
spec.loader.exec_module(mod)
if mode == "event_exception":
    orig = mod.Evidence.event
    def ev(self, kind, **fields):
        if kind == "child_started":
            time.sleep(0.3)
            raise OSError("injected event exception")
        return orig(self, kind, **fields)
    mod.Evidence.event = ev
elif mode == "blocked_writer":
    def blocked(self):
        time.sleep(60)
    mod.Evidence._writer = blocked
elif mode == "prestart_cancel":
    orig = mod.Evidence.event
    def ev2(self, kind, **fields):
        if kind == "preflight":
            os.kill(os.getpid(), signal.SIGTERM)
        return orig(self, kind, **fields)
    mod.Evidence.event = ev2
elif mode == "hook_hash_exception":
    def badsha(path):
        raise OSError("injected post-Popen hash exception")
    mod.sha256_file = badsha
elif mode == "hook_raise":
    def raising_hook(kind, *a, **k):
        raise RuntimeError(f"injected {kind} hook exception")
    mod.run_hook = raising_hook
raise SystemExit(mod.run_watchdog(mod.parse_args(argv)))
'''

RUNNER_STAGE = r'''
import os, subprocess, sys, time
from pathlib import Path
mode = sys.argv[1]
if mode == "append_vhdx":
    p = Path(sys.argv[2]); size = int(sys.argv[3]); sleep_ms = int(sys.argv[4]) if len(sys.argv) > 4 else 0
    with open(p, "ab") as fh:
        fh.write(b"z" * size); fh.flush(); os.fsync(fh.fileno())
    if sleep_ms: time.sleep(sleep_ms / 1000.0)
elif mode == "detached":
    run_dir = Path(sys.argv[2])
    p = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(120)"],
                         stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                         start_new_session=True)
    (run_dir / "stage_escaped_pid.txt").write_text(str(p.pid), encoding="utf-8")
elif mode == "sleep":
    time.sleep(int(sys.argv[2]) / 1000.0)
elif mode == "marker_present":
    import json as _json
    mp = Path(sys.argv[2])
    if not mp.exists():
        raise SystemExit(4)
    data = _json.loads(mp.read_text(encoding="utf-8"))
    if data.get("schema") != "r8a-t3-guest-restart/v1":
        raise SystemExit(5)
raise SystemExit(0)
'''

MOCK_WATCHDOG = r'''
import json, os, sys, time
from pathlib import Path
mode = sys.argv[1]; counter = Path(sys.argv[2]); hb = Path(sys.argv[3]); summary = Path(sys.argv[4]) if len(sys.argv) > 4 else None
with open(counter, "a", encoding="utf-8") as fh:
    fh.write("start\n")
if mode == "stale":
    hb.parent.mkdir(parents=True, exist_ok=True)
    hb.write_text(json.dumps({"schema": "r8a-t3-watchdog/v2", "pid": os.getpid(), "mono": time.monotonic(), "phase": "running", "child": None}), encoding="utf-8")
    time.sleep(60)
elif mode == "exit14":
    if summary is not None:
        summary.parent.mkdir(parents=True, exist_ok=True)
        summary.write_text(json.dumps({"final_exit_code": 14, "stop_failed": True, "rollback_failed": False}), encoding="utf-8")
    raise SystemExit(14)
elif mode == "exit11":
    if summary is not None:
        summary.parent.mkdir(parents=True, exist_ok=True)
        summary.write_text(json.dumps({"final_exit_code": 11, "stop_failed": False, "rollback_failed": False, "cleanup_verified": True, "stop": {"success": True}, "rollback": {"success": True}}), encoding="utf-8")
    raise SystemExit(11)
elif mode == "exit2_unverified":
    if summary is not None:
        summary.parent.mkdir(parents=True, exist_ok=True)
        summary.write_text(json.dumps({"final_exit_code": 2, "stop_failed": False, "rollback_failed": False, "cleanup_verified": False, "stop": None, "rollback": None}), encoding="utf-8")
    raise SystemExit(2)
'''

PROBE_HELPER = r'''
import json, sys, time
mode = sys.argv[1]
if mode == "ready":
    print(json.dumps({"ready": True, "guest_free_bytes": int(sys.argv[2]), "guest_run_bytes": int(sys.argv[3])}))
elif mode == "ready_then_change":
    print(json.dumps({"ready": True, "guest_free_bytes": int(sys.argv[2]), "guest_run_bytes": int(sys.argv[3])}))
elif mode == "not_ready":
    print(json.dumps({"ready": False, "error": "synthetic_not_ready"}))
elif mode == "statefile":
    from pathlib import Path
    # Read-only probe: only observes the synthetic state file; it must never
    # boot/start the distro or mutate state.
    print(Path(sys.argv[2]).read_text(encoding="utf-8"))
'''

SCENARIO_HELPER = r'''
import json, os, sys, time
from pathlib import Path
action = sys.argv[1]
def write_json_atomic(path, obj):
    tmp = path.with_name(path.name + f".tmp.{os.getpid()}.{time.monotonic_ns()}")
    tmp.write_text(json.dumps(obj), encoding="utf-8")
    os.replace(tmp, path)
if action == "r2":
    state = Path(sys.argv[2]); metrics = Path(sys.argv[3]); history = Path(sys.argv[4])
    with open(history, "a", encoding="utf-8") as fh: fh.write("r2-stopped\n")
    write_json_atomic(state, {"ready": False, "distro_state": "stopped", "error": "synthetic_restart_stopped"})
    time.sleep(0.6)
    write_json_atomic(state, {"ready": True, "guest_free_bytes": 8 * 1024 ** 3, "guest_run_bytes": 1000})
    deadline = time.monotonic() + 5.0
    ready = False
    while time.monotonic() < deadline:
        try:
            if json.loads(metrics.read_text(encoding="utf-8")).get("ready") is True:
                ready = True; break
        except Exception:
            pass
        time.sleep(0.04)
    if ready:
        # Allow the watchdog one or more monitor samples to consume ready=true
        # and complete the bounded R2 transition before R5 starts.
        time.sleep(0.6)
    with open(history, "a", encoding="utf-8") as fh:
        fh.write("r2-ready\n" if ready else "r2-timeout\n")
    if not ready:
        raise SystemExit(6)
elif action == "stop-guest":
    state = Path(sys.argv[2]); history = Path(sys.argv[3])
    with open(history, "a", encoding="utf-8") as fh: fh.write("r5-stopped\n")
    write_json_atomic(state, {"ready": False, "distro_state": "stopped", "error": "synthetic_final_stopped"})
elif action == "verify-stopped":
    state = Path(sys.argv[2])
    data = json.loads(state.read_text(encoding="utf-8"))
    if data.get("ready") is not False or data.get("distro_state") != "stopped":
        raise SystemExit(7)
else:
    raise SystemExit(8)
'''

SPAWN_DETACHED = r'''
import subprocess, sys
from pathlib import Path
pidfile = Path(sys.argv[1])
p = subprocess.Popen([sys.executable, "-c", "import time; time.sleep(120)"],
                     stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                     start_new_session=True)
pidfile.write_text(str(p.pid), encoding="utf-8")
'''


class ClosureBase(unittest.TestCase):
    def setUp(self):
        TEST_ROOT.mkdir(parents=True, exist_ok=True)
        self.base = Path(tempfile.mkdtemp(prefix="closure1-", dir=str(TEST_ROOT)))
        self.helpers = self.base / "helpers"
        self.helpers.mkdir()
        self.run_dir = self.base / "run"
        self.run_dir.mkdir()
        self.artifacts = self.run_dir / "artifacts"
        self.artifacts.mkdir()
        (self.artifacts / "baseline.bin").write_bytes(b"b" * 1000)
        self.vhdx = self.run_dir / "synthetic.vhdx"
        self.vhdx.write_bytes(b"V" * 200_000)
        self.logs = self.base / "logs"
        self._files = {
            "child_helper.py": CHILD_HELPER,
            "hook_helper.py": HOOK_HELPER,
            "order_helper.py": ORDER_HELPER,
            "verify_owner.py": VERIFY_OWNER,
            "worker.py": WORKER,
            "wrapper.py": WRAPPER,
            "runner_stage.py": RUNNER_STAGE,
            "mock_watchdog.py": MOCK_WATCHDOG,
            "probe_helper.py": PROBE_HELPER,
            "spawn_detached.py": SPAWN_DETACHED,
            "scenario_helper.py": SCENARIO_HELPER,
        }
        for name, text in self._files.items():
            (self.helpers / name).write_text(text, encoding="utf-8")
        self.in_proc = subprocess.Popen(
            [sys.executable, str(self.helpers / "worker.py"), str(self.run_dir)],
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
        (self.run_dir / "in_proc_pid.txt").write_text(str(self.in_proc.pid), encoding="utf-8")
        self.extra_procs = []

    def tearDown(self):
        for p in [self.in_proc] + self.extra_procs:
            if p.poll() is None:
                try:
                    os.killpg(p.pid, signal.SIGKILL)
                except OSError:
                    try:
                        p.kill()
                    except OSError:
                        pass
                try:
                    p.wait(timeout=2)
                except Exception:
                    pass

    def hook_argv(self, phase: str, mode: str, *extra: str) -> list[str]:
        return [sys.executable, str(self.helpers / "hook_helper.py"), str(self.run_dir), phase, mode, *[str(x) for x in extra]]

    def watchdog_args(self, *, command, stop_cmd=None, rollback_cmd=None, extra=None, logs=None, vhdx_path=None, artifact_path=None, guest_metrics=None, require_guest=False, vhdx_hard=50_000_000, vhdx_reserve=1_000_000, artifact_hard=50_000_000, artifact_reserve=1_000_000, interval_ms=40, max_gap_ms=400, stop_timeout_ms=3000, rollback_timeout_ms=5000, grace_ms=150, wrapper_mode=None):
        logs = logs or self.logs
        vhdx_path = vhdx_path or self.vhdx
        artifact_path = artifact_path or self.artifacts
        if stop_cmd is None:
            stop_cmd = self.hook_argv("stop", "normal")
        if rollback_cmd is None:
            rollback_cmd = self.hook_argv("rollback", "normal")
        args = [
            "--f-root", "/mnt/f",
            "--log-dir", str(logs),
            "--interval-ms", str(interval_ms),
            "--max-sample-gap-ms", str(max_gap_ms),
            "--host-free-hard-floor-bytes", "0",
            "--host-free-reserve-bytes", "0",
            "--artifact-hard-max-bytes", str(artifact_hard),
            "--artifact-reserve-bytes", str(artifact_reserve),
            "--vhdx-growth-hard-max-bytes", str(vhdx_hard),
            "--vhdx-reserve-bytes", str(vhdx_reserve),
            "--vhdx", str(vhdx_path),
            "--artifact", str(artifact_path),
            "--command-json", json.dumps(command),
            "--stop-command-json", json.dumps(stop_cmd),
            "--rollback-command-json", json.dumps(rollback_cmd),
            "--stop-timeout-ms", str(stop_timeout_ms),
            "--rollback-timeout-ms", str(rollback_timeout_ms),
            "--child-grace-ms", str(grace_ms),
            "--require-hooks",
        ]
        if guest_metrics is not None:
            args += ["--guest-metrics-file", str(guest_metrics)]
        if require_guest:
            args += ["--require-guest-metrics"]
        if extra:
            args += list(extra)
        if wrapper_mode is not None:
            args = [sys.executable, str(self.helpers / "wrapper.py"), str(WATCHDOG), wrapper_mode] + args
        else:
            args = [sys.executable, str(WATCHDOG)] + args
        return args

    def child_command(self, mode: str = "sleep", payload: int = 0) -> list[str]:
        return [sys.executable, str(self.helpers / "child_helper.py"), str(self.run_dir), mode, str(self.vhdx), str(payload)]

    def launch(self, args):
        return subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)

    def read_json(self, path: Path):
        return json.loads(path.read_text(encoding="utf-8"))

    def assert_inproc_stopped(self):
        try:
            self.in_proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.fail("synthetic in-proc process was not stopped")

    def assert_child_stopped(self):
        pids = self.read_json(self.run_dir / "child_pids.json")
        self.assertTrue(wait_for(lambda: not pid_running(pids["child_pid"]) and not pid_running(pids["grandchild_pid"]), timeout=5), "child or grandchild alive")

    def write_metrics(self, path: Path, ready: bool, free: int = 8 * 1024 ** 3, run_bytes: int = 1000, distro_state=None):
        payload = {"ready": ready, "observed_at": "synthetic", "probe_seq": 1}
        if ready:
            payload.update({"guest_free_bytes": free, "guest_run_bytes": run_bytes})
        else:
            payload["error"] = "synthetic_not_ready"
        if distro_state is not None:
            payload["distro_state"] = distro_state
        write_json(path, payload)

    def write_restart_marker(self, path: Path, request_id: str = "restart-1"):
        write_json(path, {
            "schema": "r8a-t3-guest-restart/v1",
            "run_id": self.base.name,
            "request_id": request_id,
            "declared_utc": "synthetic",
        })

    def write_terminal_marker(self, path: Path, request_id: str = "final-1", run_id: str | None = None, phase: str = "final_distro_termination"):
        write_json(path, {
            "schema": "r8a-t3-guest-terminal/v1",
            "run_id": run_id if run_id is not None else self.base.name,
            "request_id": request_id,
            "phase": phase,
            "declared_utc": "synthetic",
        })

    def terminal_extra(self, marker: Path, timeout_ms: int = 3000):
        return [
            "--run-id", self.base.name,
            "--guest-stop-marker", str(marker),
            "--guest-stop-timeout-ms", str(timeout_ms),
            "--guest-free-hard-floor-bytes", "1073741824", "--guest-free-reserve-bytes", "268435456",
            "--guest-growth-hard-max-bytes", "600000", "--guest-growth-reserve-bytes", "100000",
            "--guest-metrics-max-age-ms", "1200", "--guest-ready-grace-ms", "5000",
        ]

    def start_metric_updater(self, path: Path, ready: bool, *, free: int = 8 * 1024 ** 3, run_bytes: int = 1000, distro_state=None):
        stop = threading.Event()

        def _loop():
            while not stop.is_set():
                self.write_metrics(path, ready, free=free, run_bytes=run_bytes, distro_state=distro_state)
                time.sleep(0.04)

        th = threading.Thread(target=_loop, daemon=True)
        th.start()
        return stop, th

    def restart_extra(self, marker: Path, timeout_ms: int = 5000, max_count: int = 1):
        return [
            "--guest-free-hard-floor-bytes", "1073741824", "--guest-free-reserve-bytes", "268435456",
            "--guest-growth-hard-max-bytes", "600000", "--guest-growth-reserve-bytes", "100000",
            "--guest-metrics-max-age-ms", "1200", "--guest-ready-grace-ms", "5000",
            "--guest-restart-marker", str(marker),
            "--guest-restart-timeout-ms", str(timeout_ms),
            "--guest-restart-max-count", str(max_count),
        ]


    def make_supervisor_config(self, *, watchdog_argv, runner_dir=None, heartbeat_max_age_ms=300, probe_argv=None, emergency_stop=None, emergency_rollback=None, max_run_ms=None):
        run_dir = runner_dir or (self.base / "supervised-run")
        guard_dir = run_dir / "guard"
        hb_file = guard_dir / "heartbeat.json"
        summary_file = guard_dir / "summary.json"
        metrics = run_dir / "guest-metrics.json"
        probe_argv = probe_argv or [sys.executable, str(self.helpers / "probe_helper.py"), "ready", str(8 * 1024 ** 3), "1000"]
        emergency_stop = emergency_stop or [sys.executable, str(self.helpers / "order_helper.py"), str(run_dir / "emergency.log"), "emergency-stop"]
        emergency_rollback = emergency_rollback or [sys.executable, str(self.helpers / "order_helper.py"), str(run_dir / "emergency.log"), "emergency-rollback"]
        cfg = {
            "schema": "r8a-t3-supervisor/v1",
            "run_id": self.base.name,
            "run_dir": str(run_dir),
            "guard_dir": str(guard_dir),
            "heartbeat_max_age_ms": heartbeat_max_age_ms,
            "poll_interval_ms": 40,
            "watchdog": {"argv": watchdog_argv, "heartbeat_file": str(hb_file), "summary_file": str(summary_file)},
            "guest_probe": {"argv": probe_argv, "interval_ms": 80, "timeout_ms": 1000, "metrics_file": str(metrics), "read_only": True},
            "emergency": {"stop_argv": emergency_stop, "rollback_argv": emergency_rollback, "stop_timeout_ms": 3000, "rollback_timeout_ms": 3000},
        }
        if max_run_ms is not None:
            cfg["max_run_ms"] = max_run_ms
        path = self.base / "supervisor-config.json"
        path.write_text(json.dumps(cfg), encoding="utf-8")
        return path, run_dir, hb_file, summary_file, metrics


    def make_cleanup_root(self, name: str = "guest-root"):
        root = self.base / name
        for rel in ("var/lib/harnessport/t3", "var/lib/harnessport/t3-workspace", "run/harnessport-t3"):
            d = root / rel
            d.mkdir(parents=True, exist_ok=True)
            (d / "owned-file.txt").write_text("test-owned", encoding="utf-8")
        outside = self.base / f"{name}-outside-sentinel.txt"
        outside.write_text("must-stay", encoding="utf-8")
        return root, outside

    def cleanup_spec(self, root: Path) -> dict:
        return {"root": str(root), "paths": list(TEST_PATH_CLEANUP_EXACT_PATHS)}


class WatchdogClosure1Tests(ClosureBase):
    def test_event_exception_still_stops_child_and_hooks(self):
        args = self.watchdog_args(command=self.child_command("sleep"), wrapper_mode="event_exception")
        proc = self.launch(args)
        out, err = proc.communicate(timeout=15)
        self.assertNotEqual(proc.returncode, 2, f"fatal config handler used: {err}")
        self.assertIn(proc.returncode, (11, 14), f"out={out} err={err}")
        self.assert_child_stopped()
        self.assert_inproc_stopped()
        self.assertTrue((self.run_dir / "stop.json").exists())
        self.assertTrue((self.run_dir / "rollback.json").exists())

    def test_blocked_evidence_writer_does_not_block_cleanup(self):
        args = self.watchdog_args(command=self.child_command("sleep"), wrapper_mode="blocked_writer")
        proc = self.launch(args)
        self.assertTrue(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10), "child did not start")
        os.kill(proc.pid, signal.SIGTERM)
        out, err = proc.communicate(timeout=10)
        self.assertIn(proc.returncode, (12, 14), f"out={out} err={err}")
        self.assert_child_stopped()
        self.assert_inproc_stopped()
        self.assertTrue((self.run_dir / "stop.json").exists())
        self.assertTrue((self.run_dir / "rollback.json").exists())

    def test_hook_post_popen_exception_still_runs_rollback(self):
        args = self.watchdog_args(command=self.child_command("sleep"), wrapper_mode="hook_hash_exception")
        proc = self.launch(args)
        self.assertTrue(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10))
        os.kill(proc.pid, signal.SIGTERM)
        out, err = proc.communicate(timeout=12)
        self.assertEqual(proc.returncode, 14, f"out={out} err={err}")
        self.assert_child_stopped()
        self.assert_inproc_stopped()
        summary = self.read_json(self.logs / "summary.json")
        self.assertEqual(summary["primary_exit_code"], 12)
        self.assertTrue(summary["stop_failed"])
        self.assertTrue((self.run_dir / "rollback.json").exists())

    def test_cancel_before_popen_never_starts_child(self):
        args = self.watchdog_args(command=self.child_command("sleep"), wrapper_mode="prestart_cancel")
        proc = self.launch(args)
        out, err = proc.communicate(timeout=12)
        self.assertEqual(proc.returncode, 12, f"out={out} err={err}")
        self.assertFalse((self.run_dir / "child_ready").exists(), "child started despite pre-Popen cancel")
        self.assertFalse((self.run_dir / "child_pids.json").exists())
        self.assertTrue((self.run_dir / "stop.json").exists())
        self.assertTrue((self.run_dir / "rollback.json").exists())

    def test_success_with_detached_descendant_is_not_success(self):
        args = self.watchdog_args(command=self.child_command("detached_exit"))
        proc = self.launch(args)
        out, err = proc.communicate(timeout=15)
        self.assertEqual(proc.returncode, 13, f"out={out} err={err}")
        self.assert_child_stopped()
        self.assertTrue((self.run_dir / "stop.json").exists())
        self.assertTrue((self.run_dir / "rollback.json").exists())
        summary = self.read_json(self.logs / "summary.json")
        self.assertTrue(summary.get("escaped_stage_work"))
        self.assertNotEqual(summary["status"], "success")

    def test_stop_hook_nonzero_and_timeout_are_bounded(self):
        for mode, stop_timeout in (("fail", 3000), ("sleep", 300)):
            with self.subTest(mode=mode):
                logs = self.base / f"logs-{mode}"
                args = self.watchdog_args(
                    command=self.child_command("sleep"),
                    stop_cmd=self.hook_argv("stop", mode),
                    logs=logs,
                    stop_timeout_ms=stop_timeout,
                )
                proc = self.launch(args)
                self.assertTrue(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10))
                os.kill(proc.pid, signal.SIGTERM)
                t0 = time.monotonic()
                out, err = proc.communicate(timeout=10)
                elapsed = time.monotonic() - t0
                self.assertEqual(proc.returncode, 14, f"out={out} err={err}")
                self.assertLess(elapsed, 5.0)
                self.assert_child_stopped()
                self.assert_inproc_stopped()
                summary = self.read_json(logs / "summary.json")
                self.assertTrue(summary["stop_failed"])
                self.assertTrue((self.run_dir / "rollback.json").exists())
                if mode == "sleep":
                    self.assertTrue(summary["stop"]["timed_out"])
                # Clean child_ready between subtests so next wait is fresh.
                try:
                    (self.run_dir / "child_ready").unlink()
                except OSError:
                    pass

    def test_monitoring_continues_during_stop_and_rollback_hooks(self):
        # A VHDX spike inside the rollback hook is reverted before the final
        # sample; only active monitoring during the hook can observe it.
        args = self.watchdog_args(
            command=self.child_command("sleep"),
            rollback_cmd=self.hook_argv("rollback", "vhdx-spike", str(self.vhdx), "350000"),
            vhdx_hard=400_000, vhdx_reserve=100_000,
        )
        proc = self.launch(args)
        self.assertTrue(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10))
        os.kill(proc.pid, signal.SIGTERM)
        out, err = proc.communicate(timeout=15)
        self.assertEqual(proc.returncode, 10, f"out={out} err={err}")
        summary = self.read_json(self.logs / "summary.json")
        self.assertTrue(summary.get("cleanup_breaches"), "no cleanup breach recorded")
        self.assertIn("cleanup_threshold", summary["primary_reason"])
        self.assertTrue(any(b["metric"].startswith("vhdx_growth:") for b in summary.get("cleanup_breaches", [])))
        self.assert_child_stopped()
        self.assert_inproc_stopped()

    def test_guest_floor_breach_aborts_and_cleans(self):
        metrics = self.run_dir / "guest-metrics.json"
        self.write_metrics(metrics, True, free=8 * 1024 ** 3, run_bytes=1000)
        args = self.watchdog_args(
            command=self.child_command("sleep"),
            guest_metrics=metrics, require_guest=True,
            extra=["--guest-free-hard-floor-bytes", "1073741824", "--guest-free-reserve-bytes", "268435456", "--guest-metrics-max-age-ms", "3000"],
        )
        proc = self.launch(args)
        self.assertTrue(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10))
        # Fresh metrics update is made by the test (equivalent to external probe under RUN_DIR).
        deadline = time.monotonic() + 0.5
        while time.monotonic() < deadline:
            self.write_metrics(metrics, True, free=900_000_000, run_bytes=1000)
            time.sleep(0.05)
        out, err = proc.communicate(timeout=15)
        self.assertEqual(proc.returncode, 10, f"out={out} err={err}")
        summary = self.read_json(self.logs / "summary.json")
        self.assertIn("guest_free_bytes", summary["primary_reason"])
        self.assert_child_stopped()
        self.assert_inproc_stopped()
        self.assertTrue((self.run_dir / "rollback.json").exists())

    def test_guest_monitor_loss_aborts(self):
        metrics = self.run_dir / "guest-metrics.json"
        self.write_metrics(metrics, True, free=8 * 1024 ** 3, run_bytes=1000)
        args = self.watchdog_args(
            command=self.child_command("sleep"), guest_metrics=metrics, require_guest=True,
            extra=["--guest-free-hard-floor-bytes", "1073741824", "--guest-free-reserve-bytes", "268435456", "--guest-metrics-max-age-ms", "800"],
        )
        proc = self.launch(args)
        self.assertTrue(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10))
        # Let metrics go stale without touching the running child; monitoring must fail closed.
        out, err = proc.communicate(timeout=15)
        self.assertEqual(proc.returncode, 11, f"out={out} err={err}")
        self.assert_child_stopped()
        self.assert_inproc_stopped()
        self.assertTrue((self.run_dir / "rollback.json").exists())

    def test_guest_growth_is_cumulative_from_baseline(self):
        metrics = self.run_dir / "guest-metrics.json"
        self.write_metrics(metrics, True, free=8 * 1024 ** 3, run_bytes=1000)
        args = self.watchdog_args(
            command=self.child_command("sleep"), guest_metrics=metrics, require_guest=True,
            extra=[
                "--guest-free-hard-floor-bytes", "1073741824", "--guest-free-reserve-bytes", "268435456",
                "--guest-growth-hard-max-bytes", "500000", "--guest-growth-reserve-bytes", "100000",
                "--guest-metrics-max-age-ms", "3000",
            ],
        )
        proc = self.launch(args)
        self.assertTrue(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10))
        deadline = time.monotonic() + 0.5
        while time.monotonic() < deadline:
            self.write_metrics(metrics, True, free=8 * 1024 ** 3, run_bytes=1000 + 450_000)
            time.sleep(0.05)
        out, err = proc.communicate(timeout=15)
        self.assertEqual(proc.returncode, 10, f"out={out} err={err}")
        summary = self.read_json(self.logs / "summary.json")
        self.assertIn("guest_growth_bytes", summary["primary_reason"])
        self.assertGreater(summary["peaks"]["guest_growth_peak_bytes"], 400_000)

    def test_runner_stages_share_single_guard_baseline(self):
        # Two runner stages append to the same VHDX; baseline must stay at
        # preflight 200 kB so cumulative growth (not per-stage reset) trips.
        stage_cfg = self.run_dir / "stage-config.json"
        stage_cfg.write_text(json.dumps({
            "schema": "r8a-t3-stages/v1",
            "run_id": self.base.name,
            "run_dir": str(self.run_dir),
            "stages": [
                {"name": "stage-a", "argv": [sys.executable, str(self.helpers / "runner_stage.py"), "append_vhdx", str(self.vhdx), "180000", "50"], "timeout_ms": 5000},
                {"name": "stage-b", "argv": [sys.executable, str(self.helpers / "runner_stage.py"), "append_vhdx", str(self.vhdx), "180000", "50"], "timeout_ms": 5000},
            ],
        }), encoding="utf-8")
        cmd = [sys.executable, str(RUNNER), "--f-root", "/mnt/f", "--config", str(stage_cfg)]
        args = self.watchdog_args(command=cmd, vhdx_hard=300_000, vhdx_reserve=50_000)
        proc = self.launch(args)
        out, err = proc.communicate(timeout=15)
        self.assertEqual(proc.returncode, 10, f"out={out} err={err}")
        summary = self.read_json(self.logs / "summary.json")
        vhdx_peak = summary["peaks"]["vhdx"][str(self.vhdx)]
        self.assertEqual(vhdx_peak["baseline_bytes"], 200_000)
        self.assertGreater(vhdx_peak["growth_peak_bytes"], 300_000, "baseline reset between stages")
        self.assertTrue((self.run_dir / "rollback.json").exists())

    def test_runner_detached_stage_launcher_is_not_success(self):
        stage_cfg = self.run_dir / "stage-config.json"
        stage_cfg.write_text(json.dumps({
            "schema": "r8a-t3-stages/v1",
            "run_id": self.base.name,
            "run_dir": str(self.run_dir),
            "stages": [
                {"name": "detached", "argv": [sys.executable, str(self.helpers / "runner_stage.py"), "detached", str(self.run_dir)], "timeout_ms": 5000},
            ],
        }), encoding="utf-8")
        cmd = [sys.executable, str(RUNNER), "--f-root", "/mnt/f", "--config", str(stage_cfg)]
        args = self.watchdog_args(command=cmd)
        proc = self.launch(args)
        out, err = proc.communicate(timeout=15)
        self.assertEqual(proc.returncode, 13, f"out={out} err={err}")
        pid = int((self.run_dir / "stage_escaped_pid.txt").read_text())
        self.assertTrue(wait_for(lambda: not pid_running(pid), timeout=5), "detached stage process alive")
        self.assertTrue((self.run_dir / "rollback.json").exists())


    def test_monitoring_continues_during_stop_hook(self):
        args = self.watchdog_args(
            command=self.child_command("sleep"),
            stop_cmd=self.hook_argv("stop", "vhdx-spike", str(self.vhdx), "350000"),
            vhdx_hard=400_000, vhdx_reserve=100_000,
        )
        proc = self.launch(args)
        self.assertTrue(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10))
        os.kill(proc.pid, signal.SIGTERM)
        out, err = proc.communicate(timeout=15)
        self.assertEqual(proc.returncode, 10, f"out={out} err={err}")
        summary = self.read_json(self.logs / "summary.json")
        self.assertTrue(any("vhdx_growth" in b["metric"] for b in summary.get("cleanup_breaches", [])))
        self.assert_child_stopped()
        self.assert_inproc_stopped()

    def test_unit_allocated_vhdx_and_guest_metrics(self):
        import importlib.util
        spec = importlib.util.spec_from_file_location("wd_unit_alloc", WATCHDOG)
        mod = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = mod
        spec.loader.exec_module(mod)
        lim = mod.Limits(
            interval_ms=100, max_sample_gap_ms=500,
            host_free_hard_floor_bytes=0, host_free_reserve_bytes=0,
            artifact_hard_max_bytes=100000, artifact_reserve_bytes=1000,
            vhdx_growth_hard_max_bytes=1000, vhdx_reserve_bytes=100,
            guest_free_hard_floor_bytes=1000, guest_free_reserve_bytes=100,
            guest_growth_hard_max_bytes=500, guest_growth_reserve_bytes=50,
        )
        sample = {
            "free_bytes": 100000,
            "artifact_total_bytes": 100,
            "artifact_new_bytes": 100,
            "vhdx": [{"path": "v", "size_bytes": 100, "growth_bytes": 0, "allocated_growth_bytes": 950}],
            "guest": {"ready": True, "guest_free_bytes": 1050, "guest_run_bytes": 100, "guest_growth_bytes": 460},
        }
        b = mod.evaluate_metrics(sample, lim)
        metrics = {(x["metric"], x["kind"]) for x in b}
        self.assertIn(("vhdx_allocated_growth:v", "reserve"), metrics)
        self.assertIn(("guest_free_bytes", "reserve"), metrics)
        self.assertIn(("guest_growth_bytes", "reserve"), metrics)
        sample["vhdx"][0]["allocated_growth_bytes"] = 1001
        sample["guest"]["guest_free_bytes"] = 999
        sample["guest"]["guest_growth_bytes"] = 501
        b2 = {(x["metric"], x["kind"]) for x in mod.evaluate_metrics(sample, lim)}
        self.assertIn(("vhdx_allocated_growth:v", "hard_max"), b2)
        self.assertIn(("guest_free_bytes", "hard_floor"), b2)
        self.assertIn(("guest_growth_bytes", "hard_max"), b2)


    def test_guest_restart_ready_stopped_ready_preserves_baseline(self):
        metrics = self.run_dir / "guest-restart-metrics.json"
        marker = self.run_dir / "guest-restart.json"
        self.write_metrics(metrics, True, run_bytes=1000)
        args = self.watchdog_args(
            command=self.child_command("sleep"),
            guest_metrics=metrics, require_guest=True,
            extra=self.restart_extra(marker, timeout_ms=5000),
        )
        proc = self.launch(args)
        self.assertTrue(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10))
        self.write_restart_marker(marker)
        # Guest ready -> stopped (fresh ready=false, within declared transition) -> ready.
        stop_flag, th = self.start_metric_updater(metrics, False)
        time.sleep(0.35)
        stop_flag.set(); th.join(timeout=2)
        self.write_metrics(metrics, True, run_bytes=1000 + 450_000)
        deadline = time.monotonic() + 0.4
        while time.monotonic() < deadline:
            self.write_metrics(metrics, True, run_bytes=1000 + 450_000)
            time.sleep(0.05)
        os.kill(proc.pid, signal.SIGTERM)
        out, err = proc.communicate(timeout=15)
        self.assertEqual(proc.returncode, 12, f"out={out} err={err}")
        summary = self.read_json(self.logs / "summary.json")
        self.assertIsNone(summary.get("monitor_error"), summary)
        gr = summary["guest_restart"]
        self.assertEqual(gr["state"], "completed")
        self.assertEqual(gr["count"], 1)
        self.assertGreaterEqual(gr["transition_ready_false_samples"], 1)
        self.assertEqual(summary["last_sample"]["guest_baseline_run_bytes"], 1000)
        self.assertEqual(summary["peaks"]["guest_growth_peak_bytes"], 450_000)
        self.assert_child_stopped()
        self.assert_inproc_stopped()

    def test_host_monitoring_aborts_during_guest_restart_transition(self):
        metrics = self.run_dir / "guest-restart-host-metrics.json"
        marker = self.run_dir / "guest-restart-host.json"
        self.write_metrics(metrics, True, run_bytes=1000)
        args = self.watchdog_args(
            command=self.child_command("sleep"),
            guest_metrics=metrics, require_guest=True,
            extra=self.restart_extra(marker, timeout_ms=5000),
            vhdx_hard=400_000, vhdx_reserve=100_000,
        )
        proc = self.launch(args)
        self.assertTrue(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10))
        self.write_restart_marker(marker, "host-monitor-restart")
        stop_flag, th = self.start_metric_updater(metrics, False)
        try:
            time.sleep(0.15)
            with open(self.vhdx, "ab") as fh:
                fh.write(b"h" * 350_000); fh.flush(); os.fsync(fh.fileno())
            out, err = proc.communicate(timeout=15)
        finally:
            stop_flag.set(); th.join(timeout=2)
        self.assertEqual(proc.returncode, 10, f"out={out} err={err}")
        summary = self.read_json(self.logs / "summary.json")
        self.assertIn("vhdx_growth", summary["primary_reason"])
        self.assertEqual(summary["cleanup_hardest_breach"]["kind"], "reserve")
        self.assertEqual(summary["guest_restart"]["count"], 1)
        self.assertEqual(summary["guest_restart"]["state"], "in_progress")
        self.assert_child_stopped()
        self.assert_inproc_stopped()

    def test_guest_restart_timeout_fails_closed(self):
        metrics = self.run_dir / "guest-restart-timeout-metrics.json"
        marker = self.run_dir / "guest-restart-timeout.json"
        self.write_metrics(metrics, True, run_bytes=1000)
        args = self.watchdog_args(
            command=self.child_command("sleep"),
            guest_metrics=metrics, require_guest=True,
            extra=self.restart_extra(marker, timeout_ms=250),
        )
        proc = self.launch(args)
        self.assertTrue(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10))
        self.write_restart_marker(marker, "timeout-restart")
        stop_flag, th = self.start_metric_updater(metrics, False)
        try:
            out, err = proc.communicate(timeout=15)
        finally:
            stop_flag.set(); th.join(timeout=2)
        self.assertEqual(proc.returncode, 11, f"out={out} err={err}")
        summary = self.read_json(self.logs / "summary.json")
        self.assertIn("guest_restart_timeout", summary["primary_reason"])
        self.assertEqual(summary["guest_restart"]["state"], "in_progress")
        self.assert_child_stopped()
        self.assert_inproc_stopped()

    def test_guest_restart_late_readiness_fails_closed(self):
        metrics = self.run_dir / "guest-restart-late-metrics.json"
        marker = self.run_dir / "guest-restart-late.json"
        self.write_metrics(metrics, True, run_bytes=1000)
        # Interval 300 ms > timeout 150 ms: after the transition starts with an
        # unready sample, the next sample is ready=true but after the deadline.
        args = self.watchdog_args(
            command=self.child_command("sleep"),
            guest_metrics=metrics, require_guest=True,
            interval_ms=300, max_gap_ms=600,
            extra=self.restart_extra(marker, timeout_ms=150),
        )
        proc = self.launch(args)
        self.assertTrue(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10))
        self.write_restart_marker(marker, "late-restart")
        self.write_metrics(metrics, False)
        events = self.logs / "events.jsonl"
        self.assertTrue(wait_for(lambda: events.exists() and '"event":"guest_restart_started"' in events.read_text(encoding="utf-8"), timeout=8), "restart transition did not start")
        # Provide ready=true promptly, but the monitor's next sample occurs
        # only after the 150 ms deadline.  This must still fail closed.
        stop_flag, th = self.start_metric_updater(metrics, True, run_bytes=1000)
        try:
            out, err = proc.communicate(timeout=15)
        finally:
            stop_flag.set(); th.join(timeout=2)
        self.assertEqual(proc.returncode, 11, f"out={out} err={err}")
        summary = self.read_json(self.logs / "summary.json")
        self.assertIn("guest_restart_timeout", summary["primary_reason"])
        self.assertEqual(summary["guest_restart"]["state"], "in_progress")
        self.assertNotEqual(summary["guest_restart"]["state"], "completed")
        self.assert_child_stopped()
        self.assert_inproc_stopped()

    def test_guest_ready_loss_without_restart_marker_still_fails(self):
        metrics = self.run_dir / "guest-loss-metrics.json"
        marker = self.run_dir / "guest-restart-unused.json"
        self.write_metrics(metrics, True, run_bytes=1000)
        args = self.watchdog_args(
            command=self.child_command("sleep"),
            guest_metrics=metrics, require_guest=True,
            extra=self.restart_extra(marker, timeout_ms=5000),
        )
        proc = self.launch(args)
        self.assertTrue(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10))
        stop_flag, th = self.start_metric_updater(metrics, False)
        try:
            out, err = proc.communicate(timeout=15)
        finally:
            stop_flag.set(); th.join(timeout=2)
        self.assertEqual(proc.returncode, 11, f"out={out} err={err}")
        summary = self.read_json(self.logs / "summary.json")
        self.assertIn("guest_metrics_lost_after_ready", summary["primary_reason"])
        self.assertEqual(summary["guest_restart"]["count"], 0)
        self.assert_child_stopped()
        self.assert_inproc_stopped()

    def test_runner_declares_guest_restart_marker_before_stage(self):
        marker = self.run_dir / "runner-guest-restart.json"
        stage_cfg = self.run_dir / "stage-restart-config.json"
        stage_cfg.write_text(json.dumps({
            "schema": "r8a-t3-stages/v1",
            "run_id": self.base.name,
            "run_dir": str(self.run_dir),
            "stages": [{
                "name": "restart-stub",
                "argv": [sys.executable, str(self.helpers / "runner_stage.py"), "marker_present", str(marker)],
                "timeout_ms": 3000,
                "guest_restart_marker": str(marker),
            }],
        }), encoding="utf-8")
        res = subprocess.run([sys.executable, str(RUNNER), "--f-root", "/mnt/f", "--config", str(stage_cfg)], capture_output=True, text=True, timeout=15)
        self.assertEqual(res.returncode, 0, res.stderr + res.stdout)
        data = self.read_json(marker)
        self.assertEqual(data["schema"], "r8a-t3-guest-restart/v1")
        self.assertEqual(data["run_id"], self.base.name)


class Closure2WatchdogTests(ClosureBase):
    def test_initial_reserve_breach_then_transient_hard_spike_in_hooks_no_pass(self):
        # Initial reserve breach aborts; during stop hook a transient hard-limit
        # spike is reverted before the final sample.  The continuing monitor
        # must record a cleanup sample and the hardest (hard_max) breach.
        args = self.watchdog_args(
            command=self.child_command("sleep"),
            stop_cmd=self.hook_argv("stop", "vhdx-spike", str(self.vhdx), "200000"),
            vhdx_hard=400_000, vhdx_reserve=100_000,
            stop_timeout_ms=3000, rollback_timeout_ms=5000,
        )
        proc = self.launch(args)
        self.assertTrue(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10))
        with open(self.vhdx, "ab") as fh:
            fh.write(b"r" * 310_000); fh.flush(); os.fsync(fh.fileno())
        out, err = proc.communicate(timeout=15)
        self.assertEqual(proc.returncode, 10, f"out={out} err={err}")
        summary = self.read_json(self.logs / "summary.json")
        self.assertNotEqual(summary["status"], "success")
        self.assertGreaterEqual(summary.get("cleanup_sample_count", 0), 1)
        self.assertIn("cleanup_threshold", summary["primary_reason"])
        self.assertIn("hard_max", summary["primary_reason"])
        self.assertEqual(summary["cleanup_hardest_breach"]["kind"], "hard_max")
        self.assertTrue(any(b["kind"] == "hard_max" for b in summary.get("cleanup_breaches", [])))
        self.assertTrue(any(b["kind"] == "reserve" for b in summary.get("cleanup_breaches", [])), "transient hard spike should also have initial reserve abort record")
        self.assert_child_stopped()
        self.assert_inproc_stopped()

    def test_guest_monitor_failure_keeps_host_sampling_in_cleanup(self):
        metrics = self.run_dir / "guest-loss-host-metrics.json"
        self.write_metrics(metrics, True, run_bytes=1000)
        args = self.watchdog_args(
            command=self.child_command("sleep"),
            stop_cmd=self.hook_argv("stop", "vhdx-spike", str(self.vhdx), "450000"),
            guest_metrics=metrics, require_guest=True,
            vhdx_hard=400_000, vhdx_reserve=100_000,
            stop_timeout_ms=3000, rollback_timeout_ms=5000,
            extra=["--guest-free-hard-floor-bytes", "1073741824", "--guest-free-reserve-bytes", "268435456",
                   "--guest-growth-hard-max-bytes", "600000", "--guest-growth-reserve-bytes", "100000",
                   "--guest-metrics-max-age-ms", "1200", "--guest-ready-grace-ms", "5000"],
        )
        proc = self.launch(args)
        self.assertTrue(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10))
        metrics.unlink()
        out, err = proc.communicate(timeout=15)
        self.assertEqual(proc.returncode, 11, f"out={out} err={err}")
        summary = self.read_json(self.logs / "summary.json")
        self.assertGreaterEqual(summary.get("cleanup_sample_count", 0), 1)
        self.assertTrue(any(b["kind"] == "hard_max" for b in summary.get("cleanup_breaches", [])), f"host sampling stopped after guest loss: {summary.get('cleanup_breaches')}")
        self.assertEqual(summary["cleanup_hardest_breach"]["kind"], "hard_max")
        self.assertIn("guest_metrics_degraded", summary["primary_reason"])
        self.assertNotEqual(summary["status"], "success")
        ts_text = (self.logs / "timeseries.jsonl").read_text(encoding="utf-8")
        self.assertIn('"degraded_channels"', ts_text)
        self.assertIn('"channel":"guest_metrics"', ts_text)
        self.assert_child_stopped()
        self.assert_inproc_stopped()

    def test_guest_terminal_requires_verified_stopped_state(self):
        metrics = self.run_dir / "terminal-unverified-metrics.json"
        marker = self.run_dir / "terminal-unverified.json"
        self.write_metrics(metrics, True, run_bytes=1000)
        args = self.watchdog_args(
            command=self.child_command("sleep"), guest_metrics=metrics, require_guest=True,
            extra=self.terminal_extra(marker, timeout_ms=3000),
        )
        proc = self.launch(args)
        self.assertTrue(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10))
        self.write_terminal_marker(marker)
        stop_flag, th = self.start_metric_updater(metrics, False)
        try:
            out, err = proc.communicate(timeout=15)
        finally:
            stop_flag.set(); th.join(timeout=2)
        self.assertEqual(proc.returncode, 11, f"out={out} err={err}")
        summary = self.read_json(self.logs / "summary.json")
        self.assertIn("guest_terminal_stopped_unverified", summary["primary_reason"])
        self.assertNotEqual(summary["guest_terminal"]["state"], "verified_stopped")
        self.assert_child_stopped()
        self.assert_inproc_stopped()

    def test_guest_terminal_timeout_fails_closed(self):
        metrics = self.run_dir / "terminal-timeout-metrics.json"
        marker = self.run_dir / "terminal-timeout.json"
        self.write_metrics(metrics, True, run_bytes=1000)
        args = self.watchdog_args(
            command=self.child_command("sleep"), guest_metrics=metrics, require_guest=True,
            extra=self.terminal_extra(marker, timeout_ms=250),
        )
        proc = self.launch(args)
        self.assertTrue(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10))
        self.write_terminal_marker(marker)
        stop_flag, th = self.start_metric_updater(metrics, True, run_bytes=1000)
        try:
            out, err = proc.communicate(timeout=15)
        finally:
            stop_flag.set(); th.join(timeout=2)
        self.assertEqual(proc.returncode, 11, f"out={out} err={err}")
        summary = self.read_json(self.logs / "summary.json")
        self.assertIn("guest_terminal_timeout", summary["primary_reason"])
        self.assertEqual(summary["guest_terminal"]["state"], "in_progress")
        self.assert_child_stopped()
        self.assert_inproc_stopped()

    def test_guest_terminal_invalid_marker_fails_closed(self):
        metrics = self.run_dir / "terminal-invalid-metrics.json"
        marker = self.run_dir / "terminal-invalid.json"
        self.write_metrics(metrics, True, run_bytes=1000)
        args = self.watchdog_args(
            command=self.child_command("sleep"), guest_metrics=metrics, require_guest=True,
            extra=self.terminal_extra(marker, timeout_ms=3000),
        )
        proc = self.launch(args)
        self.assertTrue(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10))
        self.write_terminal_marker(marker, run_id="wrong-run-id")
        stop_flag, th = self.start_metric_updater(metrics, False, distro_state="stopped")
        try:
            out, err = proc.communicate(timeout=15)
        finally:
            stop_flag.set(); th.join(timeout=2)
        self.assertEqual(proc.returncode, 11, f"out={out} err={err}")
        summary = self.read_json(self.logs / "summary.json")
        self.assertIn("guest_terminal_marker_invalid", summary["primary_reason"])
        self.assert_child_stopped()
        self.assert_inproc_stopped()

    def test_guest_terminal_early_during_restart_fails_closed(self):
        metrics = self.run_dir / "terminal-early-metrics.json"
        restart_marker = self.run_dir / "terminal-early-restart.json"
        terminal_marker = self.run_dir / "terminal-early-stop.json"
        self.write_metrics(metrics, True, run_bytes=1000)
        args = self.watchdog_args(
            command=self.child_command("sleep"), guest_metrics=metrics, require_guest=True,
            extra=self.restart_extra(restart_marker, timeout_ms=5000) + self.terminal_extra(terminal_marker, timeout_ms=3000),
        )
        proc = self.launch(args)
        self.assertTrue(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10))
        self.write_restart_marker(restart_marker, "r2-early")
        stop_flag, th = self.start_metric_updater(metrics, False, distro_state="stopped")
        try:
            events = self.logs / "events.jsonl"
            self.assertTrue(wait_for(lambda: events.exists() and '"event":"guest_restart_started"' in events.read_text(encoding="utf-8"), timeout=8), "R2 restart did not start")
            self.write_terminal_marker(terminal_marker, "r5-early")
            out, err = proc.communicate(timeout=15)
        finally:
            stop_flag.set(); th.join(timeout=2)
        self.assertEqual(proc.returncode, 11, f"out={out} err={err}")
        summary = self.read_json(self.logs / "summary.json")
        self.assertIn("guest_terminal_early_during_restart", summary["primary_reason"])
        self.assert_child_stopped()
        self.assert_inproc_stopped()

    def test_host_vhdx_channel_loss_recorded_unknown_and_cleanup_continues(self):
        # Guest stays healthy; VHDX disappears only during the stop hook.  The
        # sample records an explicit unknown VHDX channel, cleanup monitor error
        # is fail-closed, and other channels/samples continue.
        args = self.watchdog_args(
            command=self.child_command("sleep"), guest_metrics=None,
            stop_cmd=self.hook_argv("stop", "vhdx-hide", str(self.vhdx), "0.35"),
            vhdx_hard=400_000, vhdx_reserve=100_000,
            stop_timeout_ms=3000, rollback_timeout_ms=5000,
        )
        proc = self.launch(args)
        self.assertTrue(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10))
        os.kill(proc.pid, signal.SIGTERM)
        out, err = proc.communicate(timeout=15)
        self.assertEqual(proc.returncode, 11, f"out={out} err={err}")
        summary = self.read_json(self.logs / "summary.json")
        self.assertNotEqual(summary["status"], "success")
        self.assertGreaterEqual(summary.get("cleanup_sample_count", 0), 1)
        self.assertIn("channel_degraded:vhdx:unknown", summary["primary_reason"])
        ts_text = (self.logs / "timeseries.jsonl").read_text(encoding="utf-8")
        self.assertIn('"channel":"vhdx"', ts_text)
        self.assertIn('"vhdx_total_bytes":null', ts_text)
        self.assert_child_stopped()
        self.assert_inproc_stopped()

    def test_guest_terminal_unverified_after_child_exit0_never_passes(self):
        metrics = self.run_dir / "terminal-exit0-metrics.json"
        marker = self.run_dir / "terminal-exit0.json"
        started = self.run_dir / "exit0_child_started"
        self.write_metrics(metrics, True, run_bytes=1000)
        cmd = [sys.executable, "-c", f"import pathlib,time; pathlib.Path({str(started)!r}).write_text('x'); time.sleep(0.5)"]
        args = self.watchdog_args(
            command=cmd, guest_metrics=metrics, require_guest=True,
            extra=self.terminal_extra(marker, timeout_ms=300),
        )
        proc = self.launch(args)
        self.assertTrue(wait_for(lambda: started.exists(), timeout=10))
        self.write_terminal_marker(marker)
        stop_flag, th = self.start_metric_updater(metrics, True, run_bytes=1000)
        try:
            out, err = proc.communicate(timeout=15)
        finally:
            stop_flag.set(); th.join(timeout=2)
        self.assertEqual(proc.returncode, 11, f"out={out} err={err}")
        summary = self.read_json(self.logs / "summary.json")
        self.assertNotEqual(summary["status"], "success")
        self.assertIn("guest_terminal_timeout", summary["primary_reason"])
        self.assertNotEqual(summary["guest_terminal"]["state"], "verified_stopped")
        self.assertTrue(summary.get("cleanup_verified"))
        self.assert_inproc_stopped()

    def test_fatal_cleanup_exception_is_not_claimed_complete(self):
        args = self.watchdog_args(command=self.child_command("sleep"), wrapper_mode="hook_raise")
        proc = self.launch(args)
        self.assertTrue(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10))
        os.kill(proc.pid, signal.SIGTERM)
        out, err = proc.communicate(timeout=15)
        self.assertIn(proc.returncode, (14, 15), f"out={out} err={err}")
        summary = self.read_json(self.logs / "summary.json")
        self.assertFalse(summary.get("cleanup_verified"), f"fatal cleanup claimed verified: {summary}")
        self.assertTrue(summary.get("stop_failed"), summary)
        self.assertTrue(summary.get("rollback_failed"), summary)
        self.assertFalse(summary["stop"]["success"])
        self.assertFalse(summary["rollback"]["success"])
        self.assertTrue(summary.get("fatal_cleanup_errors"), summary)
        self.assertFalse(summary.get("fatal_cleanup_executed"))
        self.assert_child_stopped()


class HooksClosure1Tests(ClosureBase):
    def make_hook_config(self, *, stop_api=None, stop_owned=None, rollback_cleanup=None, path_cleanup=None, rollback_stages=None, rollback_terminate=None, ownership_mode="ok", stop_require=True, preserve_commands=None, container_id=None):
        cid = container_id if container_id is not None else "a" * 64
        manifest = self.run_dir / "ownership-manifest.json"
        manifest.write_text(json.dumps({
            "schema": "r8a-t3-ownership/v2",
            "run_id": self.base.name,
            "daemon": {"id": "d" * 64, "endpoint": "unix:///run/harnessport-t3/docker.sock"},
            "container": {"id": cid, "image_id": "sha256:" + "b" * 64, "labels": {"harnessport.owner": "core", "harnessport.sandbox": self.base.name}},
        }), encoding="utf-8")
        verify_cmd = [sys.executable, str(self.helpers / "verify_owner.py"), str(manifest), ownership_mode]
        stop_cfg = {
            "api_stop_commands": stop_api or [],
            "owned_processes": stop_owned or [],
            "timeout_ms": 5000,
        }
        preserve_cmds = preserve_commands if preserve_commands is not None else [[sys.executable, str(self.helpers / "order_helper.py"), str(self.run_dir / "order.log"), "preserve"]]
        rollback_cfg = {
            "preserve_evidence_commands": preserve_cmds,
            "cleanup_commands": rollback_cleanup if rollback_cleanup is not None else [],
            "test_path_cleanup": path_cleanup,
            "stop_stages": rollback_stages or [],
            "terminate_commands": rollback_terminate or [],
            "stage_timeout_ms": 3000,
            "cleanup_timeout_ms": 3000,
            "terminate_timeout_ms": 3000,
            "require_stop_confirmation": stop_require,
        }
        cfg = {
            "schema": "r8a-t3-hooks/v1",
            "run_id": self.base.name,
            "run_marker": str(self.run_dir),
            "run_dir": str(self.run_dir),
            "ownership": {"manifest_path": str(manifest), "verify_command": verify_cmd, "verify_timeout_ms": 3000},
            "stop": stop_cfg,
            "rollback": rollback_cfg,
        }
        path = self.run_dir / "hooks-config.json"
        path.write_text(json.dumps(cfg), encoding="utf-8")
        return path, cfg

    def run_hook(self, config: Path, hook: str):
        return subprocess.run(
            [sys.executable, str(HOOKS), hook, "--f-root", "/mnt/f", "--config", str(config)],
            capture_output=True, text=True, timeout=30,
        )

    def order_lines(self) -> list[str]:
        p = self.run_dir / "order.log"
        return p.read_text(encoding="utf-8").splitlines() if p.exists() else []

    def test_stop_ownership_validation_kills_only_owned_process(self):
        pid = self.in_proc.pid
        st = proc_starttime(pid)
        valid = [{"pid": pid, "starttime": st, "cmdline_contains": [str(self.run_dir)]}]
        cfg, _ = self.make_hook_config(stop_owned=valid)
        res = self.run_hook(cfg, "stop")
        self.assertEqual(res.returncode, 0, res.stderr + res.stdout)
        self.assertFalse(pid_running(pid))
        status = self.read_json(self.run_dir / "stop-status.json")
        self.assertTrue(status["success"] and status["stop_confirmed"])
        # A mismatched starttime must not signal the new synthetic worker.
        worker = subprocess.Popen([sys.executable, str(self.helpers / "worker.py"), str(self.run_dir)], stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, start_new_session=True)
        self.extra_procs.append(worker)
        wrong = [{"pid": worker.pid, "starttime": st, "cmdline_contains": [str(self.run_dir)]}]
        cfg2, _ = self.make_hook_config(stop_owned=wrong)
        res2 = self.run_hook(cfg2, "stop")
        self.assertEqual(res2.returncode, 1)
        self.assertTrue(pid_running(worker.pid), "unowned process was signalled despite starttime mismatch")
        status2 = self.read_json(self.run_dir / "stop-status.json")
        self.assertFalse(status2["success"])
        # Valid PID/starttime/cmdline but wrong cgroup scope must also fail closed.
        good_st = proc_starttime(worker.pid)
        wrong_scope = [{"pid": worker.pid, "starttime": good_st, "cmdline_contains": [str(self.run_dir)], "scope": "definitely-not-current-cgroup-scope"}]
        cfg3, _ = self.make_hook_config(stop_owned=wrong_scope)
        res3 = self.run_hook(cfg3, "stop")
        self.assertEqual(res3.returncode, 1)
        self.assertTrue(pid_running(worker.pid), "unowned process signalled despite scope mismatch")

    def test_rollback_ordering_and_stop_cleanup_separation(self):
        verify_ok = [sys.executable, str(self.helpers / "order_helper.py"), str(self.run_dir / "order.log"), "verify-placeholder", "0"]
        # verify command for each stage must succeed; using /bin/true keeps order log clean.
        stage_verify = ["/bin/true"]
        stage = lambda name: {
            "name": name,
            "owned_processes": [],
            "verify_ownership_command": stage_verify,
            "commands": [[sys.executable, str(self.helpers / "order_helper.py"), str(self.run_dir / "order.log"), name]],
            "timeout_ms": 3000,
        }
        order = str(self.run_dir / "order.log")
        cfg, _ = self.make_hook_config(
            stop_api=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "stop-api"]],
            rollback_cleanup=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "cleanup-container-image"]],
            rollback_stages=[stage("harnessportd"), stage("dockerd"), stage("containerd")],
            rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "terminate-distro"]],
        )
        stop = self.run_hook(cfg, "stop")
        self.assertEqual(stop.returncode, 0, stop.stderr + stop.stdout)
        rb = self.run_hook(cfg, "rollback")
        self.assertEqual(rb.returncode, 0, rb.stderr + rb.stdout)
        self.assertEqual(self.order_lines(), [
            "stop-api", "preserve", "cleanup-container-image",
            "harnessportd", "dockerd", "containerd", "terminate-distro",
        ])
        status = self.read_json(self.run_dir / "rollback-status.json")
        self.assertTrue(status["success"])
        self.assertEqual(status["cleanup_skipped_reason"], None)

    def test_rollback_skips_cleanup_when_stop_not_confirmed(self):
        order = str(self.run_dir / "order.log")
        stage = {
            "name": "harnessportd", "owned_processes": [], "verify_ownership_command": ["/bin/true"],
            "commands": [[sys.executable, str(self.helpers / "order_helper.py"), str(order), "harnessportd"]],
            "timeout_ms": 3000,
        }
        cfg, _ = self.make_hook_config(
            stop_api=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "stop-api-fail", "9"]],
            rollback_cleanup=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "cleanup-MUST-NOT-RUN"]],
            rollback_stages=[stage],
            rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "terminate"]],
        )
        stop = self.run_hook(cfg, "stop")
        self.assertEqual(stop.returncode, 1)
        self.assertIn("stop-api-fail", self.order_lines())
        rb = self.run_hook(cfg, "rollback")
        self.assertEqual(rb.returncode, 1)
        lines = self.order_lines()
        self.assertIn("preserve", lines)
        self.assertNotIn("cleanup-MUST-NOT-RUN", lines)
        self.assertIn("harnessportd", lines)
        self.assertIn("terminate", lines)
        status = self.read_json(self.run_dir / "rollback-status.json")
        self.assertEqual(status["cleanup_skipped_reason"], "stop_not_confirmed")
        self.assertIn("owned_container_or_image_cleanup_skipped", status["residuals"])
        self.assertFalse(status["success"])

    def test_rollback_skips_cleanup_when_ownership_mismatch(self):
        order = str(self.run_dir / "order.log")
        cfg, _ = self.make_hook_config(
            ownership_mode="mismatch",
            rollback_cleanup=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "cleanup-MUST-NOT-RUN"]],
            rollback_stages=[{"name": "dockerd", "owned_processes": [], "verify_ownership_command": ["/bin/true"],
                              "commands": [[sys.executable, str(self.helpers / "order_helper.py"), str(order), "dockerd"]], "timeout_ms": 3000}],
            rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "terminate"]],
        )
        rb = self.run_hook(cfg, "rollback")
        self.assertEqual(rb.returncode, 1)
        lines = self.order_lines()
        self.assertIn("preserve", lines)
        self.assertNotIn("cleanup-MUST-NOT-RUN", lines)
        self.assertIn("dockerd", lines)
        self.assertIn("terminate", lines)
        status = self.read_json(self.run_dir / "rollback-status.json")
        self.assertIn("ownership_uncertain", status["cleanup_skipped_reason"])
        self.assertIn("owned_container_or_image_cleanup_skipped", status["residuals"])

    def test_stage_command_timeout_is_bounded_and_reports_residual(self):
        order = str(self.run_dir / "order.log")
        cfg, _ = self.make_hook_config(
            stop_require=False,
            rollback_stages=[{
                "name": "harnessportd", "owned_processes": [], "verify_ownership_command": ["/bin/true"],
                "commands": [[sys.executable, str(self.helpers / "order_helper.py"), str(order), "harnessportd-slow", "0", "5000"]],
                "timeout_ms": 200,
            }],
            rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "terminate"]],
        )
        t0 = time.monotonic()
        rb = self.run_hook(cfg, "rollback")
        elapsed = time.monotonic() - t0
        self.assertEqual(rb.returncode, 1)
        self.assertLess(elapsed, 4.0)
        self.assertIn("preserve", self.order_lines())
        self.assertIn("terminate", self.order_lines())
        status = self.read_json(self.run_dir / "rollback-status.json")
        self.assertIn("stage_harnessportd_command_failed", status["residuals"])


    def test_rollback_preserve_failure_inhibits_all_deletion_but_runs_safe_stop(self):
        order = str(self.run_dir / "order.log")
        cleanup_root, cleanup_outside = self.make_cleanup_root()
        cfg, _ = self.make_hook_config(
            preserve_commands=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "preserve-fail", "9"]],
            rollback_cleanup=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "cleanup-MUST-NOT-RUN"]],
            path_cleanup=self.cleanup_spec(cleanup_root),
            rollback_stages=[{"name": "harnessportd", "owned_processes": [], "verify_ownership_command": ["/bin/true"],
                              "commands": [[sys.executable, str(self.helpers / "order_helper.py"), str(order), "harnessportd"]]}],
            rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "terminate"]],
        )
        rb = self.run_hook(cfg, "rollback")
        self.assertEqual(rb.returncode, 1)
        lines = self.order_lines()
        self.assertIn("preserve-fail", lines)
        self.assertNotIn("cleanup-MUST-NOT-RUN", lines)
        self.assertIn("harnessportd", lines)
        self.assertIn("terminate", lines)
        self.assertTrue((cleanup_root / "var/lib/harnessport/t3/owned-file.txt").exists())
        self.assertTrue(cleanup_outside.exists())
        status = self.read_json(self.run_dir / "rollback-status.json")
        self.assertEqual(status["cleanup_skipped_reason"], "evidence_preservation_failed")
        self.assertFalse(status["success"])
        self.assertIn("owned_container_or_image_cleanup_skipped", status["residuals"])
        self.assertTrue(any(r.startswith("test_path_cleanup_skipped:") for r in status["residuals"]))

    def test_rollback_wrong_daemon_skips_all_deletion_but_runs_safe_stop(self):
        order = str(self.run_dir / "order.log")
        cleanup_root, cleanup_outside = self.make_cleanup_root()
        cfg, _ = self.make_hook_config(
            ownership_mode="wrong_daemon",
            rollback_cleanup=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "cleanup-MUST-NOT-RUN"]],
            path_cleanup=self.cleanup_spec(cleanup_root),
            rollback_stages=[{"name": "harnessportd", "owned_processes": [], "verify_ownership_command": ["/bin/true"],
                              "commands": [[sys.executable, str(self.helpers / "order_helper.py"), str(order), "harnessportd"]]}],
            rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "terminate"]],
        )
        self.assertEqual(self.run_hook(cfg, "stop").returncode, 1)
        rb = self.run_hook(cfg, "rollback")
        self.assertEqual(rb.returncode, 1)
        lines = self.order_lines()
        self.assertNotIn("cleanup-MUST-NOT-RUN", lines)
        self.assertIn("harnessportd", lines)
        self.assertIn("terminate", lines)
        self.assertTrue((cleanup_root / "var/lib/harnessport/t3/owned-file.txt").exists())
        self.assertTrue(cleanup_outside.exists())
        status = self.read_json(self.run_dir / "rollback-status.json")
        self.assertIn("ownership_uncertain", status["cleanup_skipped_reason"])
        self.assertFalse(status["success"])

    def test_rollback_partial_container_id_skips_all_deletion(self):
        order = str(self.run_dir / "order.log")
        cleanup_root, cleanup_outside = self.make_cleanup_root()
        cfg, _ = self.make_hook_config(
            container_id="a" * 12,
            preserve_commands=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "preserve"]],
            rollback_cleanup=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "cleanup-MUST-NOT-RUN"]],
            path_cleanup=self.cleanup_spec(cleanup_root),
            rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "terminate"]],
        )
        self.assertEqual(self.run_hook(cfg, "stop").returncode, 1)
        rb = self.run_hook(cfg, "rollback")
        self.assertEqual(rb.returncode, 1)
        lines = self.order_lines()
        self.assertNotIn("cleanup-MUST-NOT-RUN", lines)
        self.assertIn("terminate", lines)
        self.assertTrue((cleanup_root / "var/lib/harnessport/t3/owned-file.txt").exists())
        self.assertTrue(cleanup_outside.exists())
        status = self.read_json(self.run_dir / "rollback-status.json")
        self.assertIn("manifest_invalid", status["cleanup_skipped_reason"])
        self.assertIn("full 64-hex", status["cleanup_skipped_reason"])
        self.assertFalse(status["success"])

    def test_rollback_stale_stop_record_skips_all_deletion(self):
        order = str(self.run_dir / "order.log")
        cleanup_root, cleanup_outside = self.make_cleanup_root()
        cfg, _ = self.make_hook_config(
            stop_api=[["/bin/true"]],
            rollback_cleanup=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "cleanup-MUST-NOT-RUN"]],
            path_cleanup=self.cleanup_spec(cleanup_root),
            rollback_stages=[{"name": "harnessportd", "owned_processes": [], "verify_ownership_command": ["/bin/true"],
                              "commands": [[sys.executable, str(self.helpers / "order_helper.py"), str(order), "harnessportd"]]}],
            rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "terminate"]],
        )
        self.assertEqual(self.run_hook(cfg, "stop").returncode, 0)
        # Stale record from a different run (matching schema is not enough).
        write_json(self.run_dir / "stop-status.json", {
            "schema": "r8a-t3-stop-status/v1", "hook": "stop", "run_id": "other-run",
            "success": True, "stop_confirmed": True, "finished_utc": "2026-01-01T00:00:00.000000Z",
        })
        rb = self.run_hook(cfg, "rollback")
        self.assertEqual(rb.returncode, 1)
        lines = self.order_lines()
        self.assertNotIn("cleanup-MUST-NOT-RUN", lines)
        self.assertIn("harnessportd", lines)
        self.assertIn("terminate", lines)
        self.assertTrue((cleanup_root / "var/lib/harnessport/t3/owned-file.txt").exists())
        self.assertTrue(cleanup_outside.exists())
        status = self.read_json(self.run_dir / "rollback-status.json")
        self.assertEqual(status["cleanup_skipped_reason"], "stop_not_confirmed")
        self.assertIn("stop_status_invalid:run_id_mismatch", status["errors"])
        self.assertTrue(any(r.startswith("test_path_cleanup_skipped:") for r in status["residuals"]))

    def test_rollback_stale_stop_schema_skips_all_deletion(self):
        order = str(self.run_dir / "order.log")
        cfg, _ = self.make_hook_config(
            stop_api=[["/bin/true"]],
            rollback_cleanup=[[sys.executable, str(self.helpers / "order_helper.py"), order, "cleanup-MUST-NOT-RUN"]],
            rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), order, "terminate"]],
        )
        self.assertEqual(self.run_hook(cfg, "stop").returncode, 0)
        write_json(self.run_dir / "stop-status.json", {
            "schema": "r8a-t3-stop-status/v2", "hook": "stop", "run_id": self.base.name,
            "success": True, "stop_confirmed": True, "finished_utc": "2026-01-01T00:00:00.000000Z",
        })
        rb = self.run_hook(cfg, "rollback")
        self.assertEqual(rb.returncode, 1)
        self.assertNotIn("cleanup-MUST-NOT-RUN", self.order_lines())
        self.assertIn("terminate", self.order_lines())
        status = self.read_json(self.run_dir / "rollback-status.json")
        self.assertEqual(status["cleanup_skipped_reason"], "stop_not_confirmed")
        self.assertIn("stop_status_invalid:schema_mismatch", status["errors"])

    def test_rollback_verified_already_removed_does_not_repeat_delete(self):
        order = str(self.run_dir / "order.log")
        cfg, _ = self.make_hook_config(
            ownership_mode="removed",
            rollback_cleanup=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "cleanup-MUST-NOT-RUN"]],
            rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "terminate"]],
        )
        self.assertEqual(self.run_hook(cfg, "stop").returncode, 0)
        rb = self.run_hook(cfg, "rollback")
        self.assertEqual(rb.returncode, 0, self.read_json(self.run_dir / "rollback-status.json"))
        lines = self.order_lines()
        self.assertNotIn("cleanup-MUST-NOT-RUN", lines)
        self.assertIn("preserve", lines)
        self.assertIn("terminate", lines)
        status = self.read_json(self.run_dir / "rollback-status.json")
        self.assertTrue(status["success"])
        self.assertEqual(status["cleanup_not_needed"], "removed")
        self.assertFalse(status["residuals"])

    def test_rollback_verified_never_created_skips_delete(self):
        order = str(self.run_dir / "order.log")
        cfg, _ = self.make_hook_config(
            ownership_mode="never_created",
            rollback_cleanup=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "cleanup-MUST-NOT-RUN"]],
            rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "terminate"]],
        )
        self.assertEqual(self.run_hook(cfg, "stop").returncode, 0)
        rb = self.run_hook(cfg, "rollback")
        self.assertEqual(rb.returncode, 0, self.read_json(self.run_dir / "rollback-status.json"))
        self.assertNotIn("cleanup-MUST-NOT-RUN", self.order_lines())
        status = self.read_json(self.run_dir / "rollback-status.json")
        self.assertEqual(status["cleanup_not_needed"], "never_created")
        self.assertTrue(status["success"])

    def test_stop_hook_rejects_noop_stop_and_accepts_explicit_verified_absent_state(self):
        cfg, _ = self.make_hook_config()
        res = self.run_hook(cfg, "stop")
        self.assertEqual(res.returncode, 1)
        status = self.read_json(self.run_dir / "stop-status.json")
        self.assertFalse(status["success"])
        self.assertFalse(status["stop_confirmed"])
        self.assertIn("stop_no_operation_configured_or_verified_absent_state", status["errors"])
        for state in ("removed", "never_created"):
            cfg_state, _ = self.make_hook_config(ownership_mode=state)
            res_state = self.run_hook(cfg_state, "stop")
            self.assertEqual(res_state.returncode, 0, res_state.stderr + res_state.stdout)
            state_status = self.read_json(self.run_dir / "stop-status.json")
            self.assertTrue(state_status["success"])
            self.assertTrue(state_status["stop_confirmed"])
            self.assertEqual(state_status["verified_no_resource"], state)

    def test_rollback_rejects_stop_confirmation_false_bypass_with_missing_or_failed_stop(self):
        for idx, stop_run in enumerate(("missing", "failed")):
            order = str(self.run_dir / f"order-stop-false-{idx}.log")
            cleanup_root, cleanup_outside = self.make_cleanup_root(f"guest-root-stop-false-{idx}")
            sentinel = cleanup_root / "var/lib/harnessport/t3/owned-file.txt"
            stop_api = None if stop_run == "missing" else [
                [sys.executable, str(self.helpers / "order_helper.py"), order, "stop-api-fail", "9"]]
            cfg, _ = self.make_hook_config(
                stop_api=stop_api,
                stop_require=False,
                rollback_cleanup=[[sys.executable, str(self.helpers / "order_helper.py"), order, "cleanup-MUST-NOT-RUN"]],
                path_cleanup=self.cleanup_spec(cleanup_root),
                rollback_stages=[{"name": "harnessportd", "owned_processes": [], "verify_ownership_command": ["/bin/true"],
                                  "commands": [[sys.executable, str(self.helpers / "order_helper.py"), order, "harnessportd"]]}],
                rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), order, "terminate"]],
            )
            if stop_run == "failed":
                self.assertEqual(self.run_hook(cfg, "stop").returncode, 1)
            rb = self.run_hook(cfg, "rollback")
            self.assertEqual(rb.returncode, 1)
            lines = Path(order).read_text(encoding="utf-8").splitlines() if Path(order).exists() else []
            self.assertNotIn("cleanup-MUST-NOT-RUN", lines)
            self.assertIn("harnessportd", lines)
            self.assertIn("terminate", lines)
            self.assertTrue(sentinel.exists(), f"path sentinel deleted for stop_run={stop_run}")
            self.assertTrue(cleanup_outside.exists())
            status = self.read_json(self.run_dir / "rollback-status.json")
            self.assertFalse(status["success"])
            self.assertEqual(status["cleanup_skipped_reason"], "require_stop_confirmation_false_forbidden")
            self.assertIn("config_require_stop_confirmation_false_forbidden", status["errors"])
            self.assertIn("config_require_stop_confirmation_false_forbidden", status["residuals"])

    def test_rollback_rejects_missing_preserve_commands_for_path_deletion(self):
        order = str(self.run_dir / "order.log")
        cleanup_root, cleanup_outside = self.make_cleanup_root()
        sentinel = cleanup_root / "var/lib/harnessport/t3/owned-file.txt"
        cfg, _ = self.make_hook_config(
            stop_api=[["/bin/true"]],
            preserve_commands=[],
            path_cleanup=self.cleanup_spec(cleanup_root),
            rollback_stages=[{"name": "harnessportd", "owned_processes": [], "verify_ownership_command": ["/bin/true"],
                              "commands": [[sys.executable, str(self.helpers / "order_helper.py"), order, "harnessportd"]]}],
            rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), order, "terminate"]],
        )
        self.assertEqual(self.run_hook(cfg, "stop").returncode, 0)
        rb = self.run_hook(cfg, "rollback")
        self.assertEqual(rb.returncode, 1)
        lines = self.order_lines()
        self.assertIn("harnessportd", lines)
        self.assertIn("terminate", lines)
        self.assertTrue(sentinel.exists(), "test path deleted without preserve commands")
        self.assertTrue(cleanup_outside.exists())
        status = self.read_json(self.run_dir / "rollback-status.json")
        self.assertFalse(status["success"])
        self.assertEqual(status["cleanup_skipped_reason"], "preserve_evidence_not_configured")
        self.assertIn("preserve_evidence_commands_missing", status["errors"])
        phase = next(p for p in status["phases"] if p["name"] == "test_path_cleanup")
        self.assertEqual(phase["skipped_reason"], "preserve_evidence_not_configured")
        self.assertFalse(phase["success"])

    def test_rollback_rejects_missing_or_noop_daemon_confirmations_for_deletion(self):
        stage_variants = [
            [],
            [{"name": "harnessportd", "owned_processes": [], "verify_ownership_command": ["/bin/true"],
              "commands": []}],
            [{"name": "harnessportd", "owned_processes": [], "verify_ownership_command": [],
              "commands": [[sys.executable, str(self.helpers / "order_helper.py"), str(self.run_dir / "order.log"), "harnessportd"]]}],
        ]
        for idx, stages in enumerate(stage_variants):
            order = str(self.run_dir / f"order-daemon-gate-{idx}.log")
            cleanup_root, cleanup_outside = self.make_cleanup_root(f"guest-root-daemon-gate-{idx}")
            sentinel = cleanup_root / "var/lib/harnessport/t3/owned-file.txt"
            cfg, _ = self.make_hook_config(
                stop_api=[["/bin/true"]],
                rollback_cleanup=[[sys.executable, str(self.helpers / "order_helper.py"), order, "cleanup-MUST-NOT-RUN"]],
                path_cleanup=self.cleanup_spec(cleanup_root),
                rollback_stages=stages,
                rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), order, "terminate"]],
            )
            self.assertEqual(self.run_hook(cfg, "stop").returncode, 0)
            rb = self.run_hook(cfg, "rollback")
            self.assertEqual(rb.returncode, 1)
            lines = Path(order).read_text(encoding="utf-8").splitlines() if Path(order).exists() else []
            self.assertNotIn("cleanup-MUST-NOT-RUN", lines, f"cleanup ran for stages={stages}")
            self.assertIn("terminate", lines)
            self.assertTrue(sentinel.exists(), f"path sentinel deleted for stages={stages}")
            self.assertTrue(cleanup_outside.exists())
            status = self.read_json(self.run_dir / "rollback-status.json")
            self.assertFalse(status["success"])
            self.assertTrue(
                status["cleanup_skipped_reason"] in ("daemon_stages_not_configured", "daemon_stages_unconfirmed"),
                status["cleanup_skipped_reason"],
            )
            self.assertTrue(any(e.startswith("daemon_stage") for e in status["errors"]), status["errors"])
            phase = next(p for p in status["phases"] if p["name"] == "test_path_cleanup")
            self.assertFalse(phase["success"])

    def test_rollback_rejects_invalid_stage_commands_before_cleanup(self):
        order = str(self.run_dir / "order.log")
        cleanup_root, cleanup_outside = self.make_cleanup_root()
        sentinel = cleanup_root / "var/lib/harnessport/t3/owned-file.txt"
        cfg, _ = self.make_hook_config(
            stop_api=[["/bin/true"]],
            rollback_cleanup=[[sys.executable, str(self.helpers / "order_helper.py"), order, "cleanup-MUST-NOT-RUN"]],
            path_cleanup=self.cleanup_spec(cleanup_root),
            rollback_stages=[{"name": "harnessportd", "owned_processes": [], "verify_ownership_command": ["/bin/true"],
                              "commands": [[]], "timeout_ms": 3000}],
            rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), order, "terminate"]],
        )
        self.assertEqual(self.run_hook(cfg, "stop").returncode, 0)
        rb = self.run_hook(cfg, "rollback")
        self.assertEqual(rb.returncode, 1)
        lines = self.order_lines()
        self.assertNotIn("cleanup-MUST-NOT-RUN", lines)
        self.assertIn("preserve", lines)
        self.assertIn("terminate", lines)
        self.assertTrue(sentinel.exists(), "test path deleted despite invalid stage commands")
        self.assertTrue(cleanup_outside.exists())
        status = self.read_json(self.run_dir / "rollback-status.json")
        self.assertFalse(status["success"])
        self.assertEqual(status["cleanup_skipped_reason"], "daemon_stages_unconfirmed")
        self.assertIn("daemon_stage_harnessportd_commands_invalid", status["errors"])
        self.assertTrue(any("commands_invalid" in e for e in status["daemon_preflight"][0]["errors"]), status["daemon_preflight"])
        phase = next(p for p in status["phases"] if p["name"] == "test_path_cleanup")
        self.assertFalse(phase["success"])

    def test_rollback_rejects_failed_stage_ownership_verify_before_cleanup(self):
        order = str(self.run_dir / "order.log")
        cleanup_root, cleanup_outside = self.make_cleanup_root()
        sentinel = cleanup_root / "var/lib/harnessport/t3/owned-file.txt"
        cfg, _ = self.make_hook_config(
            stop_api=[["/bin/true"]],
            rollback_cleanup=[[sys.executable, str(self.helpers / "order_helper.py"), order, "cleanup-MUST-NOT-RUN"]],
            path_cleanup=self.cleanup_spec(cleanup_root),
            rollback_stages=[{"name": "harnessportd", "owned_processes": [], "verify_ownership_command": ["/bin/false"],
                              "commands": [[sys.executable, str(self.helpers / "order_helper.py"), order, "harnessportd-MUST-NOT-RUN"]]}],
            rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), order, "terminate"]],
        )
        self.assertEqual(self.run_hook(cfg, "stop").returncode, 0)
        rb = self.run_hook(cfg, "rollback")
        self.assertEqual(rb.returncode, 1)
        lines = self.order_lines()
        self.assertNotIn("cleanup-MUST-NOT-RUN", lines)
        self.assertNotIn("harnessportd-MUST-NOT-RUN", lines)
        self.assertIn("preserve", lines)
        self.assertIn("terminate", lines)
        self.assertTrue(sentinel.exists(), "test path deleted despite failed stage ownership verify")
        self.assertTrue(cleanup_outside.exists())
        status = self.read_json(self.run_dir / "rollback-status.json")
        self.assertFalse(status["success"])
        self.assertEqual(status["cleanup_skipped_reason"], "daemon_stages_unconfirmed")
        self.assertIn("daemon_stage_harnessportd_ownership_unconfirmed", status["errors"])
        preflight = status["daemon_preflight"][0]
        self.assertFalse(preflight["success"])
        self.assertFalse(preflight["verify"]["success"])
        self.assertNotEqual(preflight["verify"]["exit_code"], 0)
        phase = next(p for p in status["phases"] if p["name"] == "test_path_cleanup")
        self.assertFalse(phase["success"])

    def test_rollback_rejects_invalid_fixed_path_cleanup_config(self):
        cleanup_root, cleanup_outside = self.make_cleanup_root()
        sentinel = cleanup_root / "var/lib/harnessport/t3/owned-file.txt"
        bad_specs = [
            {"root": str(cleanup_root), "paths": ["/var/lib/harnessport/t3/*"]},
            {"root": str(cleanup_root), "paths": ["/var/lib/docker"]},
            {"root": str(cleanup_root), "paths": ["/var/lib/harnessport"]},
            {"root": str(cleanup_root), "paths": ["/var/lib/harnessport/t3/../docker"]},
            {"root": str(cleanup_root), "paths": ["var/lib/harnessport/t3"]},
            {"root": "relative-root", "paths": list(TEST_PATH_CLEANUP_EXACT_PATHS)},
            {"root": str(cleanup_root), "paths": list(TEST_PATH_CLEANUP_EXACT_PATHS),
             "commands": [["/bin/rm", "-rf", "/var/lib/harnessport/t3"]]},
        ]
        for idx, bad in enumerate(bad_specs):
            order = self.run_dir / f"bad-path-order-{idx}.log"
            cfg, _ = self.make_hook_config(
                path_cleanup=bad,
                rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "terminate"]],
            )
            rb = self.run_hook(cfg, "rollback")
            self.assertEqual(rb.returncode, 1, f"bad path cleanup spec accepted: {bad}")
            self.assertFalse(order.exists(), f"terminate command ran for rejected spec {bad}")
            self.assertTrue(sentinel.exists(), f"sentinel deleted for rejected spec {bad}")
            self.assertTrue(cleanup_outside.exists())
            status = self.read_json(self.run_dir / "rollback-status.json")
            self.assertFalse(status["success"])
            self.assertTrue(any("test_path_cleanup" in e for e in status["errors"]), status["errors"])

    def test_rollback_fixed_path_cleanup_removes_exact_paths_after_daemons(self):
        order = str(self.run_dir / "order.log")
        cleanup_root, cleanup_outside = self.make_cleanup_root()
        cfg, _ = self.make_hook_config(
            stop_api=[["/bin/true"]],
            rollback_cleanup=[[sys.executable, str(self.helpers / "order_helper.py"), order, "cleanup-container"]],
            path_cleanup=self.cleanup_spec(cleanup_root),
            rollback_stages=[{"name": "harnessportd", "owned_processes": [], "verify_ownership_command": ["/bin/true"],
                              "commands": [[sys.executable, str(self.helpers / "order_helper.py"), order, "harnessportd"]]}],
            rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), order, "terminate"]],
        )
        self.assertEqual(self.run_hook(cfg, "stop").returncode, 0)
        rb = self.run_hook(cfg, "rollback")
        self.assertEqual(rb.returncode, 0, self.read_json(self.run_dir / "rollback-status.json"))
        for rel in TEST_PATH_CLEANUP_EXACT_PATHS:
            self.assertFalse((cleanup_root / rel.lstrip("/")).exists(), f"test path not removed: {rel}")
        self.assertTrue(cleanup_outside.exists(), "outside sentinel deleted")
        status = self.read_json(self.run_dir / "rollback-status.json")
        self.assertTrue(status["success"])
        phase = next(p for p in status["phases"] if p["name"] == "test_path_cleanup")
        self.assertEqual(phase["operation"], "fixed_exact_paths")
        self.assertTrue(phase["success"])
        self.assertEqual(sorted(phase["report"]["removed"]), sorted(TEST_PATH_CLEANUP_EXACT_PATHS))
        names = [p["name"] for p in status["phases"]]
        self.assertLess(names.index("harnessportd"), names.index("test_path_cleanup"))
        self.assertLess(names.index("test_path_cleanup"), names.index("terminate_daemon_and_distro_last"))
        self.assertEqual(self.order_lines(), ["preserve", "cleanup-container", "harnessportd", "terminate"])

    def test_fixed_path_cleanup_refuses_symlinks_without_traversal(self):
        import importlib.util
        spec = importlib.util.spec_from_file_location("t3_hooks_path_cleanup_test", HOOKS)
        mod = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = mod
        spec.loader.exec_module(mod)
        # Case 1: target root itself is a symlink to an outside directory.
        actual = self.base / "outside-actual"
        actual.mkdir()
        (actual / "victim.txt").write_text("keep", encoding="utf-8")
        root1, _ = self.make_cleanup_root("guest-root-link")
        target1 = root1 / "var/lib/harnessport/t3"
        import shutil
        shutil.rmtree(target1)
        target1.symlink_to(actual, target_is_directory=True)
        report1 = mod.cleanup_exact_test_paths(root1, list(TEST_PATH_CLEANUP_EXACT_PATHS))
        self.assertFalse(report1["success"])
        self.assertTrue(any("symlink_refused" in e for e in report1["errors"]), report1["errors"])
        self.assertTrue((actual / "victim.txt").exists(), "symlink target traversed/deleted")
        # Case 2: a symlink entry inside a target directory is refused (no traversal).
        root2, outside2 = self.make_cleanup_root("guest-root-entry-link")
        link2 = root2 / "var/lib/harnessport/t3/evil-link"
        outside_dir = self.base / "outside-dir2"
        outside_dir.mkdir()
        (outside_dir / "victim2.txt").write_text("keep", encoding="utf-8")
        link2.symlink_to(outside_dir, target_is_directory=True)
        report2 = mod.cleanup_exact_test_paths(root2, list(TEST_PATH_CLEANUP_EXACT_PATHS))
        self.assertFalse(report2["success"])
        self.assertTrue(any("symlink_refused" in e for e in report2["errors"]), report2["errors"])
        self.assertTrue((outside_dir / "victim2.txt").exists(), "symlink entry target deleted")
        self.assertTrue(outside2.exists())

    def test_fixed_path_cleanup_refuses_mount_crossings(self):
        import importlib.util
        spec = importlib.util.spec_from_file_location("t3_hooks_mount_test", HOOKS)
        mod = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = mod
        spec.loader.exec_module(mod)
        root, outside = self.make_cleanup_root()
        sentinel = root / "var/lib/harnessport/t3/owned-file.txt"
        mounted = root / "var/lib/harnessport/t3/docker data"
        mounted.mkdir()
        encoded = str(mounted).replace(" ", "\\040")
        mountinfo = self.base / "synthetic-mountinfo"
        mountinfo.write_text(
            "1 0 0:1 / / rw - ext4 none rw\n"
            f"2 1 0:2 / {encoded} rw - tmpfs none rw\n",
            encoding="utf-8",
        )
        report = mod.cleanup_exact_test_paths(root, list(TEST_PATH_CLEANUP_EXACT_PATHS), mountinfo_path=mountinfo)
        self.assertFalse(report["success"])
        self.assertTrue(any("mount_refused" in e for e in report["errors"]), report["errors"])
        self.assertIn(str(mounted), report["mount_crossings"])
        self.assertTrue(sentinel.exists(), "cleanup deleted target despite mount below it")
        self.assertTrue(outside.exists())
        # Exact target itself as a mountpoint and unavailable mountinfo both fail closed.
        exact_info = self.base / "synthetic-mountinfo-exact"
        exact_info.write_text(
            f"1 0 0:1 / / rw - ext4 none rw\n2 1 0:2 / {root / 'run/harnessport-t3'} rw - tmpfs none rw\n",
            encoding="utf-8",
        )
        report2 = mod.cleanup_exact_test_paths(root, list(TEST_PATH_CLEANUP_EXACT_PATHS), mountinfo_path=exact_info)
        self.assertFalse(report2["success"])
        self.assertTrue(any("mount_refused" in e for e in report2["errors"]), report2["errors"])
        self.assertTrue(sentinel.exists())
        report3 = mod.cleanup_exact_test_paths(
            root, list(TEST_PATH_CLEANUP_EXACT_PATHS), mountinfo_path=self.base / "missing-mountinfo"
        )
        self.assertFalse(report3["success"])
        self.assertTrue(any("mountinfo_unavailable" in e for e in report3["errors"]), report3["errors"])
        self.assertTrue(sentinel.exists())

    def test_fixed_path_cleanup_rejects_malformed_mountinfo(self):
        import importlib.util
        spec = importlib.util.spec_from_file_location("t3_hooks_mount_parse_test", HOOKS)
        mod = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = mod
        spec.loader.exec_module(mod)
        root, outside = self.make_cleanup_root()
        sentinel = root / "var/lib/harnessport/t3/owned-file.txt"
        malformed_records = [
            "1 0 0:1 / /",  # advisor example: 5 fields, no options/separator/fstype
            "1 0 0:1 / / rw - ext4 none",  # missing super options
            "1 0 0:1 / / rw ext4 none rw",  # missing "-" separator
            "1 0 bad / / rw - ext4 none rw",  # invalid major:minor
            "x 0 0:1 / / rw - ext4 none rw",  # invalid mount id
            "1 0 0:1 / relative rw - ext4 none rw",  # relative mountpoint
            "1 0 0:1 / / rw - ext4 none rw extra",  # extra post-separator field
            "1 0 0:1 / / rw - ext4 none rw\n1 0 0:1 / /",  # mixed valid + truncated
            "1 0 0:1 / / rw - ext4 none rw\n1 0 0:1 / /bad\\999 rw - ext4 none rw",  # invalid escape
            "1 0 0:1 / / rw - ext4 src\x00name rw",  # NUL in mount source
            "1 0 0:1 / / rw\x00 - ext4 none rw",  # NUL in options
            "1 0 0:1 / / rw - ext\x004 none rw",  # NUL in fstype
        ]
        malformed_path = self.base / "malformed-mountinfo"
        for idx, content in enumerate(malformed_records):
            malformed_path.write_text(content + "\n", encoding="utf-8")
            report = mod.cleanup_exact_test_paths(
                root, list(TEST_PATH_CLEANUP_EXACT_PATHS), mountinfo_path=malformed_path
            )
            self.assertFalse(report["success"], f"malformed record accepted: {content!r}")
            self.assertTrue(
                any("mountinfo_malformed" in e or "mountinfo_invalid" in e or "mountinfo_nul_byte" in e for e in report["errors"]),
                f"wrong error for {content!r}: {report['errors']}",
            )
            self.assertTrue(sentinel.exists(), f"target deleted for malformed record {idx}")
            self.assertTrue(outside.exists())

    def test_rollback_symlink_path_cleanup_fails_closed_and_terminate_runs(self):
        order = str(self.run_dir / "order.log")
        cleanup_root, cleanup_outside = self.make_cleanup_root()
        outside_dir = self.base / "symlink-outside-dir"
        outside_dir.mkdir()
        (outside_dir / "victim.txt").write_text("keep", encoding="utf-8")
        target = cleanup_root / "var/lib/harnessport/t3"
        (target / "evil-link").symlink_to(outside_dir, target_is_directory=True)
        cfg, _ = self.make_hook_config(
            stop_api=[["/bin/true"]],
            path_cleanup=self.cleanup_spec(cleanup_root),
            rollback_stages=[{"name": "harnessportd", "owned_processes": [], "verify_ownership_command": ["/bin/true"],
                              "commands": [[sys.executable, str(self.helpers / "order_helper.py"), order, "harnessportd"]]}],
            rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), order, "terminate"]],
        )
        self.assertEqual(self.run_hook(cfg, "stop").returncode, 0)
        rb = self.run_hook(cfg, "rollback")
        self.assertEqual(rb.returncode, 1)
        self.assertTrue((outside_dir / "victim.txt").exists(), "symlink target deleted")
        self.assertTrue(cleanup_outside.exists())
        self.assertIn("terminate", self.order_lines())
        status = self.read_json(self.run_dir / "rollback-status.json")
        self.assertFalse(status["success"])
        self.assertIn("test_path_cleanup_failed", status["residuals"])
        phase = next(p for p in status["phases"] if p["name"] == "test_path_cleanup")
        self.assertFalse(phase["success"])
        self.assertTrue(any("symlink_refused" in e for e in phase["report"]["errors"]), phase["report"])

    def test_rollback_path_cleanup_requires_stop_confirmation(self):
        order = str(self.run_dir / "order.log")
        cleanup_root, cleanup_outside = self.make_cleanup_root()
        cfg, _ = self.make_hook_config(
            stop_api=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "stop-api-fail", "9"]],
            rollback_cleanup=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "cleanup-MUST-NOT-RUN"]],
            path_cleanup=self.cleanup_spec(cleanup_root),
            rollback_stages=[{"name": "harnessportd", "owned_processes": [], "verify_ownership_command": ["/bin/true"],
                              "commands": [[sys.executable, str(self.helpers / "order_helper.py"), str(order), "harnessportd"]]}],
            rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), str(order), "terminate"]],
        )
        self.assertEqual(self.run_hook(cfg, "stop").returncode, 1)
        rb = self.run_hook(cfg, "rollback")
        self.assertEqual(rb.returncode, 1)
        lines = self.order_lines()
        self.assertIn("stop-api-fail", lines)
        self.assertNotIn("cleanup-MUST-NOT-RUN", lines)
        self.assertIn("harnessportd", lines)
        self.assertIn("terminate", lines)
        self.assertTrue((cleanup_root / "var/lib/harnessport/t3/owned-file.txt").exists())
        self.assertTrue(cleanup_outside.exists())
        status = self.read_json(self.run_dir / "rollback-status.json")
        self.assertEqual(status["cleanup_skipped_reason"], "stop_not_confirmed")
        self.assertTrue(any(r.startswith("test_path_cleanup_skipped:") for r in status["residuals"]))


class SupervisorClosure1Tests(ClosureBase):
    def test_supervisor_heartbeat_loss_runs_emergency_once_and_does_not_restart(self):
        run_dir = self.base / "supervised-run"
        counter = self.base / "watchdog-start-count.txt"
        hb_file = run_dir / "guard" / "heartbeat.json"
        summary_file = run_dir / "guard" / "summary.json"
        wd_argv = [sys.executable, str(self.helpers / "mock_watchdog.py"), "stale", str(counter), str(hb_file), str(summary_file)]
        cfg, run_dir, hb, summ, metrics = self.make_supervisor_config(watchdog_argv=wd_argv, runner_dir=run_dir, heartbeat_max_age_ms=300)
        res = subprocess.run([sys.executable, str(SUPERVISOR), "--f-root", "/mnt/f", "--config", str(cfg)], capture_output=True, text=True, timeout=20)
        self.assertEqual(res.returncode, 16, res.stderr + res.stdout)
        summary = self.read_json(run_dir / "supervisor-status.json")
        self.assertEqual(summary["emergency_trigger"], "watchdog_heartbeat_loss_or_hang")
        self.assertFalse(summary["restarted_watchdog"])
        self.assertEqual(counter.read_text().splitlines(), ["start"], "watchdog was restarted")
        em = (run_dir / "emergency.log").read_text().splitlines()
        self.assertEqual(em, ["emergency-stop", "emergency-rollback"])
        self.assertTrue((run_dir / "supervisor" / "supervisor-emergency-stop.json").exists())
        self.assertTrue((run_dir / "supervisor" / "supervisor-emergency-rollback.json").exists())
        self.assertTrue((run_dir / "supervisor-status.json").exists())

    def test_supervisor_propagates_watchdog_guest_monitor_failure_without_emergency(self):
        run_dir = self.base / "supervised-run"
        guard_dir = run_dir / "guard"
        hb_file = guard_dir / "heartbeat.json"
        summary_file = guard_dir / "summary.json"
        metrics = run_dir / "guest-metrics.json"
        stop_marker_phase = "stop"
        # Use a raw order helper as watchdog hooks; watchdog requires hooks to
        # finish; write markers under the run root (created by supervisor).
        stop_hook = [sys.executable, str(self.helpers / "order_helper.py"), str(run_dir / "hook-orders.log"), "watchdog-stop"]
        rollback_hook = [sys.executable, str(self.helpers / "order_helper.py"), str(run_dir / "hook-orders.log"), "watchdog-rollback"]
        artifact_dir = self.artifacts  # exists before supervisor creates run_dir? self.artifacts is under self.run_dir, not supervised run
        wd_argv = [
            sys.executable, str(WATCHDOG),
            "--f-root", "/mnt/f",
            "--log-dir", str(guard_dir),
            "--interval-ms", "40", "--max-sample-gap-ms", "400",
            "--host-free-hard-floor-bytes", "0", "--host-free-reserve-bytes", "0",
            "--artifact-hard-max-bytes", "50000000", "--artifact-reserve-bytes", "1000000",
            "--vhdx-growth-hard-max-bytes", "50000000", "--vhdx-reserve-bytes", "1000000",
            "--vhdx", str(self.vhdx), "--artifact", str(self.run_dir / "artifacts"),
            "--command-json", json.dumps([sys.executable, str(self.helpers / "child_helper.py"), str(run_dir), "sleep"]),
            "--stop-command-json", json.dumps(stop_hook),
            "--rollback-command-json", json.dumps(rollback_hook),
            "--stop-timeout-ms", "3000", "--rollback-timeout-ms", "3000", "--child-grace-ms", "150",
            "--require-hooks",
            "--guest-metrics-file", str(metrics), "--require-guest-metrics",
            "--guest-ready-grace-ms", "150",
            "--guest-free-hard-floor-bytes", "1073741824", "--guest-free-reserve-bytes", "268435456",
            "--guest-metrics-max-age-ms", "1000",
        ]
        # child_helper writes child_ready under its run_dir argument (would be
        # supervised run_dir, which exists after supervisor creates it).
        probe_argv = [sys.executable, str(self.helpers / "probe_helper.py"), "not_ready"]
        cfg, run_dir, hb, summ, metrics = self.make_supervisor_config(
            watchdog_argv=wd_argv, runner_dir=run_dir, heartbeat_max_age_ms=3000,
            probe_argv=probe_argv,
        )
        res = subprocess.run([sys.executable, str(SUPERVISOR), "--f-root", "/mnt/f", "--config", str(cfg)], capture_output=True, text=True, timeout=20)
        self.assertEqual(res.returncode, 11, res.stderr + res.stdout)
        notes = (run_dir / "hook-orders.log").read_text().splitlines()
        self.assertEqual(notes, ["watchdog-stop", "watchdog-rollback"])
        summary = self.read_json(run_dir / "supervisor-status.json")
        self.assertIsNone(summary["emergency_trigger"])
        self.assertEqual(summary["watchdog_exit_code"], 11)
        self.assertFalse((run_dir / "emergency.log").exists(), "supervisor emergency hooks ran for a clean watchdog failure")


    def test_supervisor_emergency_reports_residuals_and_does_not_restart(self):
        run_dir = self.base / "supervised-run"
        counter = self.base / "watchdog-start-count.txt"
        hb_file = run_dir / "guard" / "heartbeat.json"
        summary_file = run_dir / "guard" / "summary.json"
        residual_pid_file = run_dir / "residual_pid.txt"
        wd_argv = [sys.executable, str(self.helpers / "mock_watchdog.py"), "stale", str(counter), str(hb_file), str(summary_file)]
        emergency_stop = [sys.executable, str(self.helpers / "spawn_detached.py"), str(residual_pid_file)]
        cfg, run_dir, hb, summ, metrics = self.make_supervisor_config(
            watchdog_argv=wd_argv, runner_dir=run_dir, heartbeat_max_age_ms=300, emergency_stop=emergency_stop,
        )
        res = subprocess.run([sys.executable, str(SUPERVISOR), "--f-root", "/mnt/f", "--config", str(cfg)], capture_output=True, text=True, timeout=20)
        self.assertEqual(res.returncode, 16, res.stderr + res.stdout)
        summary = self.read_json(run_dir / "supervisor-status.json")
        self.assertFalse(summary["restarted_watchdog"])
        self.assertEqual(counter.read_text().splitlines(), ["start"])
        self.assertTrue(summary["residuals"], "residual descendant was not reported")
        pid = int(residual_pid_file.read_text())
        if pid_running(pid):
            os.kill(pid, signal.SIGKILL)
        self.assertIn(pid, [r["pid"] for r in summary["residuals"]])


class Closure2SupervisorTests(ClosureBase):
    def test_supervisor_probe_errors_are_not_observed_stopped(self):
        import importlib.util
        if str(HERE) not in sys.path:
            sys.path.insert(0, str(HERE))
        spec = importlib.util.spec_from_file_location("t3_supervisor_under_test", SUPERVISOR)
        mod = importlib.util.module_from_spec(spec)
        sys.modules[spec.name] = mod
        spec.loader.exec_module(mod)
        metrics = self.base / "probe-error-metrics.json"
        failing = mod.GuestProbe([sys.executable, "-c", "import sys; sys.exit(3)"], 50, 500, metrics, self.run_dir)
        failing.probe_once()
        data = self.read_json(metrics)
        self.assertIs(data["ready"], False)
        self.assertEqual(data["error"], "probe_exit_3")
        self.assertNotIn("distro_state", data)
        state_file = self.base / "probe-stopped-state.json"
        write_json(state_file, {"ready": False, "distro_state": "stopped", "error": "observed_stopped"})
        metrics2 = self.base / "probe-stopped-metrics.json"
        stopped = mod.GuestProbe([sys.executable, str(self.helpers / "probe_helper.py"), "statefile", str(state_file)], 50, 500, metrics2, self.run_dir)
        stopped.probe_once()
        data2 = self.read_json(metrics2)
        self.assertIs(data2["ready"], False)
        self.assertEqual(data2["distro_state"], "stopped")

    def test_supervisor_requires_read_only_probe_contract(self):
        run_dir = self.base / "supervised-run"
        wd_argv = [sys.executable, str(self.helpers / "mock_watchdog.py"), "exit2_unverified", str(self.base / "c.txt"),
                   str(run_dir / "guard" / "heartbeat.json"), str(run_dir / "guard" / "summary.json")]
        cfg, run_dir, hb, summ, metrics = self.make_supervisor_config(watchdog_argv=wd_argv, runner_dir=run_dir)
        raw = json.loads(cfg.read_text(encoding="utf-8"))
        raw["guest_probe"].pop("read_only", None)
        cfg.write_text(json.dumps(raw), encoding="utf-8")
        res = subprocess.run([sys.executable, str(SUPERVISOR), "--f-root", "/mnt/f", "--config", str(cfg)], capture_output=True, text=True, timeout=20)
        self.assertEqual(res.returncode, 16, res.stderr + res.stdout)
        self.assertIn("guest_probe.read_only must be true", res.stderr)

    def test_supervisor_rejects_matching_exit2_with_unverified_cleanup(self):
        run_dir = self.base / "supervised-run"
        counter = self.base / "watchdog-start-count.txt"
        hb_file = run_dir / "guard" / "heartbeat.json"
        summary_file = run_dir / "guard" / "summary.json"
        wd_argv = [sys.executable, str(self.helpers / "mock_watchdog.py"), "exit2_unverified", str(counter), str(hb_file), str(summary_file)]
        cfg, run_dir, hb, summ, metrics = self.make_supervisor_config(watchdog_argv=wd_argv, runner_dir=run_dir)
        res = subprocess.run([sys.executable, str(SUPERVISOR), "--f-root", "/mnt/f", "--config", str(cfg)], capture_output=True, text=True, timeout=20)
        self.assertEqual(res.returncode, 16, res.stderr + res.stdout)
        summary = self.read_json(run_dir / "supervisor-status.json")
        self.assertFalse(summary["watchdog_cleanup_verified"])
        self.assertIn("watchdog_abnormal_exit:2", summary["emergency_trigger"])
        self.assertIn("cleanup_unverified", summary["emergency_trigger"])
        em = (run_dir / "emergency.log").read_text().splitlines()
        self.assertEqual(em, ["emergency-stop", "emergency-rollback"])
        self.assertFalse(summary["restarted_watchdog"])

    def test_full_supervisor_watchdog_runner_hooks_normal_r5_cycle(self):
        run_dir = self.base / "supervised-run"
        hook_cfg = self.base / "hook-config.json"
        stage_cfg = self.base / "stage-config.json"
        manifest = self.base / "ownership-manifest.json"
        state_file = self.base / "probe-state.json"
        history = self.base / "probe-history.log"
        order = str(self.base / "order.log")
        wd_hooks = str(self.base / "watchdog-hooks.log")
        emergency = self.base / "emergency.log"
        cleanup_root, cleanup_outside = self.make_cleanup_root()
        run_id = self.base.name
        write_json(state_file, {"ready": True, "guest_free_bytes": 8 * 1024 ** 3, "guest_run_bytes": 1000})
        write_json(manifest, {
            "schema": "r8a-t3-ownership/v2",
            "run_id": run_id,
            "daemon": {"id": "d" * 64, "endpoint": "unix:///run/harnessport-t3/docker.sock"},
            "container": {"id": "a" * 64, "image_id": "sha256:" + "b" * 64,
                          "labels": {"harnessport.owner": "core", "harnessport.sandbox": run_id}},
        })
        write_json(hook_cfg, {
            "schema": "r8a-t3-hooks/v1",
            "run_id": run_id,
            "run_marker": "e2e-run-marker-" + run_id,
            "run_dir": str(run_dir),
            "ownership": {
                "manifest_path": str(manifest),
                "verify_command": [sys.executable, str(self.helpers / "verify_owner.py"), str(manifest), "ok"],
                "verify_timeout_ms": 3000,
            },
            "stop": {
                "api_stop_commands": [[sys.executable, str(self.helpers / "order_helper.py"), str(order), "stop-api"]],
                "owned_processes": [], "timeout_ms": 5000,
            },
            "rollback": {
                "preserve_evidence_commands": [[sys.executable, str(self.helpers / "order_helper.py"), str(order), "preserve"]],
                "cleanup_commands": [[sys.executable, str(self.helpers / "order_helper.py"), str(order), "cleanup-container"]],
                "test_path_cleanup": self.cleanup_spec(cleanup_root),
                "stop_stages": [{
                    "name": "harnessportd", "owned_processes": [], "verify_ownership_command": ["/bin/true"],
                    "commands": [[sys.executable, str(self.helpers / "order_helper.py"), str(order), "harnessportd"]],
                }],
                "terminate_commands": [[sys.executable, str(self.helpers / "scenario_helper.py"), "stop-guest", str(state_file), str(history)]],
                "verify_terminated_commands": [[sys.executable, str(self.helpers / "scenario_helper.py"), "verify-stopped", str(state_file)]],
                "guest_stop_marker": str(run_dir / "guest-terminal.marker"),
                "stage_timeout_ms": 3000, "cleanup_timeout_ms": 3000, "terminate_timeout_ms": 3000,
                "require_stop_confirmation": True,
            },
        })
        write_json(stage_cfg, {
            "schema": "r8a-t3-stages/v1",
            "run_id": run_id,
            "run_dir": str(run_dir),
            "stages": [
                {"name": "r2-restart", "argv": [sys.executable, str(self.helpers / "scenario_helper.py"), "r2", str(state_file), str(run_dir / "guest-metrics.json"), str(history)],
                 "timeout_ms": 10000, "guest_restart_marker": str(run_dir / "guest-restart.marker")},
                {"name": "r5-stop", "argv": [sys.executable, str(HOOKS), "stop", "--f-root", "/mnt/f", "--config", str(hook_cfg)], "timeout_ms": 10000},
                {"name": "r5-rollback", "argv": [sys.executable, str(HOOKS), "rollback", "--f-root", "/mnt/f", "--config", str(hook_cfg)], "timeout_ms": 10000},
            ],
        })
        guard_dir = run_dir / "guard"
        wd_argv = [
            sys.executable, str(WATCHDOG), "--f-root", "/mnt/f", "--log-dir", str(guard_dir),
            "--interval-ms", "40", "--max-sample-gap-ms", "400",
            "--host-free-hard-floor-bytes", "0", "--host-free-reserve-bytes", "0",
            "--artifact-hard-max-bytes", "50000000", "--artifact-reserve-bytes", "1000000",
            "--vhdx-growth-hard-max-bytes", "50000000", "--vhdx-reserve-bytes", "1000000",
            "--vhdx", str(self.vhdx), "--artifact", str(self.artifacts),
            "--command-json", json.dumps([sys.executable, str(RUNNER), "--f-root", "/mnt/f", "--config", str(stage_cfg)]),
            "--stop-command-json", json.dumps([sys.executable, str(self.helpers / "order_helper.py"), str(wd_hooks), "watchdog-stop"]),
            "--rollback-command-json", json.dumps([sys.executable, str(self.helpers / "order_helper.py"), str(wd_hooks), "watchdog-rollback"]),
            "--stop-timeout-ms", "3000", "--rollback-timeout-ms", "3000", "--child-grace-ms", "150", "--require-hooks",
            "--guest-metrics-file", str(run_dir / "guest-metrics.json"), "--require-guest-metrics",
            "--guest-free-hard-floor-bytes", "1073741824", "--guest-free-reserve-bytes", "268435456",
            "--guest-growth-hard-max-bytes", "600000", "--guest-growth-reserve-bytes", "100000",
            "--guest-metrics-max-age-ms", "1200", "--guest-ready-grace-ms", "5000",
            "--guest-restart-marker", str(run_dir / "guest-restart.marker"),
            "--guest-restart-timeout-ms", "4000", "--guest-restart-max-count", "1",
            "--run-id", run_id,
            "--guest-stop-marker", str(run_dir / "guest-terminal.marker"), "--guest-stop-timeout-ms", "5000",
        ]
        cfg, run_dir, hb, summ, metrics = self.make_supervisor_config(
            watchdog_argv=wd_argv, runner_dir=run_dir,
            probe_argv=[sys.executable, str(self.helpers / "probe_helper.py"), "statefile", str(state_file)],
            emergency_stop=[sys.executable, str(self.helpers / "order_helper.py"), str(emergency), "emergency-stop"],
            emergency_rollback=[sys.executable, str(self.helpers / "order_helper.py"), str(emergency), "emergency-rollback"],
        )
        res = subprocess.run([sys.executable, str(SUPERVISOR), "--f-root", "/mnt/f", "--config", str(cfg)], capture_output=True, text=True, timeout=40)
        self.assertEqual(res.returncode, 0, f"stdout={res.stdout}\nstderr={res.stderr}\nsummary={self.read_json(run_dir / 'supervisor-status.json') if (run_dir / 'supervisor-status.json').exists() else None}")
        sup = self.read_json(run_dir / "supervisor-status.json")
        self.assertIsNone(sup["emergency_trigger"])
        self.assertEqual(sup["final_exit_code"], 0)
        self.assertTrue(sup["watchdog_cleanup_verified"])
        self.assertEqual(sup["residuals"], [])
        self.assertFalse(emergency.exists(), "supervisor emergency hooks ran on normal R5 cycle")
        self.assertFalse(Path(wd_hooks).exists(), "watchdog abort hooks ran/repeated teardown on success")
        wd_summary = self.read_json(guard_dir / "summary.json")
        self.assertEqual(wd_summary["final_exit_code"], 0)
        self.assertEqual(wd_summary["status"], "success")
        self.assertTrue(wd_summary["cleanup_verified"])
        self.assertEqual(wd_summary["guest_restart"]["state"], "completed")
        self.assertEqual(wd_summary["guest_restart"]["count"], 1)
        self.assertEqual(wd_summary["guest_terminal"]["state"], "verified_stopped")
        self.assertEqual(wd_summary["guest_terminal"]["count"], 1)
        self.assertFalse(wd_summary["stop"]["executed"])
        self.assertEqual(wd_summary["stop"]["skipped_reason"], "success")
        self.assertFalse(wd_summary["rollback"]["executed"])
        stage_results = self.read_json(run_dir / "stage-results.json")
        self.assertTrue(stage_results["success"])
        self.assertEqual([s["name"] for s in stage_results["stages"]], ["r2-restart", "r5-stop", "r5-rollback"])
        hook_rollback = self.read_json(run_dir / "rollback-status.json")
        self.assertTrue(hook_rollback["success"])
        self.assertFalse(hook_rollback["residuals"])
        for rel in TEST_PATH_CLEANUP_EXACT_PATHS:
            self.assertFalse((cleanup_root / rel.lstrip("/")).exists(), f"E2E test path not removed: {rel}")
        self.assertTrue(cleanup_outside.exists(), "E2E outside sentinel deleted")
        cleanup_phase = next(p for p in hook_rollback["phases"] if p["name"] == "test_path_cleanup")
        self.assertEqual(cleanup_phase["operation"], "fixed_exact_paths")
        self.assertTrue(cleanup_phase["success"])
        self.assertEqual(sorted(cleanup_phase["report"]["removed"]), sorted(TEST_PATH_CLEANUP_EXACT_PATHS))
        hist = history.read_text(encoding="utf-8").splitlines()
        self.assertEqual(hist, ["r2-stopped", "r2-ready", "r5-stopped"])
        # Exact hook order: stop, preserve, container cleanup, daemon stage;
        # fixed path cleanup executes in-process afterward with no external argv.
        self.assertEqual(Path(order).read_text(encoding="utf-8").splitlines(), [
            "stop-api", "preserve", "cleanup-container", "harnessportd",
        ])


if __name__ == "__main__":
    unittest.main(verbosity=2)
