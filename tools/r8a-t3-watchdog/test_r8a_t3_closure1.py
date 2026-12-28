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
exit_code = int(sys.argv[3]) if len(sys.argv) > 3 else 0
sleep_ms = int(sys.argv[4]) if len(sys.argv) > 4 else 0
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
out = {"run_id": m["run_id"], "container_id": c["id"], "image_id": c["image_id"], "labels": c["labels"]}
if mode == "mismatch":
    out["container_id"] = "someone-elses-container"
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
        summary.write_text(json.dumps({"final_exit_code": 11, "stop_failed": False, "rollback_failed": False}), encoding="utf-8")
    raise SystemExit(11)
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

    def write_metrics(self, path: Path, ready: bool, free: int = 8 * 1024 ** 3, run_bytes: int = 1000):
        payload = {"ready": ready, "observed_at": "synthetic", "probe_seq": 1}
        if ready:
            payload.update({"guest_free_bytes": free, "guest_run_bytes": run_bytes})
        else:
            payload["error"] = "synthetic_not_ready"
        write_json(path, payload)

    def write_restart_marker(self, path: Path, request_id: str = "restart-1"):
        write_json(path, {
            "schema": "r8a-t3-guest-restart/v1",
            "run_id": self.base.name,
            "request_id": request_id,
            "declared_utc": "synthetic",
        })

    def start_metric_updater(self, path: Path, ready: bool, *, free: int = 8 * 1024 ** 3, run_bytes: int = 1000):
        stop = threading.Event()

        def _loop():
            while not stop.is_set():
                self.write_metrics(path, ready, free=free, run_bytes=run_bytes)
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
        self.assertIn("vhdx_growth", summary["primary_reason"])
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


class HooksClosure1Tests(ClosureBase):
    def make_hook_config(self, *, stop_api=None, stop_owned=None, rollback_cleanup=None, rollback_stages=None, rollback_terminate=None, ownership_mode="ok", stop_require=True):
        manifest = self.run_dir / "ownership-manifest.json"
        manifest.write_text(json.dumps({
            "schema": "r8a-t3-ownership/v1",
            "run_id": self.base.name,
            "container": {"id": "cid-owned-1", "image_id": "sha256:img-owned-1", "labels": {"harnessport.owner": "core", "harnessport.sandbox": self.base.name}},
        }), encoding="utf-8")
        verify_cmd = [sys.executable, str(self.helpers / "verify_owner.py"), str(manifest), ownership_mode]
        stop_cfg = {
            "api_stop_commands": stop_api or [],
            "owned_processes": stop_owned or [],
            "timeout_ms": 5000,
        }
        rollback_cfg = {
            "preserve_evidence_commands": [[sys.executable, str(self.helpers / "order_helper.py"), str(self.run_dir / "order.log"), "preserve"]],
            "cleanup_commands": rollback_cleanup if rollback_cleanup is not None else [],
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
            stop_api=[[sys.executable, str(self.helpers / "order_helper.py"), order, "stop-api"]],
            rollback_cleanup=[[sys.executable, str(self.helpers / "order_helper.py"), order, "cleanup-container-image"]],
            rollback_stages=[stage("harnessportd"), stage("dockerd"), stage("containerd")],
            rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), order, "terminate-distro"]],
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
            "commands": [[sys.executable, str(self.helpers / "order_helper.py"), order, "harnessportd"]],
            "timeout_ms": 3000,
        }
        cfg, _ = self.make_hook_config(
            stop_api=[[sys.executable, str(self.helpers / "order_helper.py"), order, "stop-api-fail", "9"]],
            rollback_cleanup=[[sys.executable, str(self.helpers / "order_helper.py"), order, "cleanup-MUST-NOT-RUN"]],
            rollback_stages=[stage],
            rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), order, "terminate"]],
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
            stop_require=False,
            ownership_mode="mismatch",
            rollback_cleanup=[[sys.executable, str(self.helpers / "order_helper.py"), order, "cleanup-MUST-NOT-RUN"]],
            rollback_stages=[{"name": "dockerd", "owned_processes": [], "verify_ownership_command": ["/bin/true"],
                              "commands": [[sys.executable, str(self.helpers / "order_helper.py"), order, "dockerd"]], "timeout_ms": 3000}],
            rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), order, "terminate"]],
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
                "commands": [[sys.executable, str(self.helpers / "order_helper.py"), order, "harnessportd-slow", "0", "5000"]],
                "timeout_ms": 200,
            }],
            rollback_terminate=[[sys.executable, str(self.helpers / "order_helper.py"), order, "terminate"]],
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


class SupervisorClosure1Tests(ClosureBase):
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
            "guest_probe": {"argv": probe_argv, "interval_ms": 80, "timeout_ms": 1000, "metrics_file": str(metrics)},
            "emergency": {"stop_argv": emergency_stop, "rollback_argv": emergency_rollback, "stop_timeout_ms": 3000, "rollback_timeout_ms": 3000},
        }
        if max_run_ms is not None:
            cfg["max_run_ms"] = max_run_ms
        path = self.base / "supervisor-config.json"
        path.write_text(json.dumps(cfg), encoding="utf-8")
        return path, run_dir, hb_file, summary_file, metrics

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


if __name__ == "__main__":
    unittest.main(verbosity=2)
