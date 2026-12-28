#!/usr/bin/env python3
"""Synthetic F:-only tests for f_only_watchdog.py.

No WSL, Docker, Podman, registry or C: access is used.  Every synthetic file,
process helper, log and timeseries lives under /mnt/f/_tmp.  Existing synthetic
run directories are intentionally retained as evidence.
"""

from __future__ import annotations

import importlib.util
import json
import os
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
WATCHDOG = HERE / "f_only_watchdog.py"
TEST_ROOT = Path("/mnt/f/_tmp/r8a-t3a-watchdog-tests")

CHILD_HELPER = r'''
import json, os, subprocess, sys, time
from pathlib import Path
run_dir = Path(sys.argv[1])
mode = sys.argv[2]
artifact_dir = Path(sys.argv[3]) if len(sys.argv) > 3 else None
payload_bytes = int(sys.argv[4]) if len(sys.argv) > 4 else 0
grandchild = subprocess.Popen(
    [sys.executable, "-c", "import time; time.sleep(120)"],
    stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
    start_new_session=True,
)
pids = {"child_pid": os.getpid(), "grandchild_pid": grandchild.pid}
tmp = run_dir / "child_pids.json.tmp"
tmp.write_text(json.dumps(pids), encoding="utf-8")
os.replace(tmp, run_dir / "child_pids.json")
(run_dir / "child_ready").write_text(str(os.getpid()), encoding="utf-8")
if mode == "artifact" and artifact_dir is not None and payload_bytes > 0:
    # Slow-enough single write to land below artifact hard max but above reserve.
    data = b"x" * payload_bytes
    with open(artifact_dir / "payload.bin", "wb") as fh:
        fh.write(data)
        fh.flush()
        os.fsync(fh.fileno())
elif mode == "vhdx" and payload_bytes > 0:
    # Append to the synthetic VHDX; caller passes the VHDX path as artifact_dir.
    with open(artifact_dir, "ab") as fh:
        fh.write(b"v" * payload_bytes)
        fh.flush()
        os.fsync(fh.fileno())
while True:
    time.sleep(0.2)
'''

STOP_HELPER = r'''
import json, os, signal, sys, time
from pathlib import Path
run_dir = Path(sys.argv[1])
pidfile = run_dir / "in_distro_pid.txt"
pid = int(pidfile.read_text(encoding="utf-8").strip())
def state(p):
    try:
        text = Path(f"/proc/{p}/stat").read_text()
        return text.rsplit(")", 1)[1].strip().split()[0]
    except Exception:
        return None
st = state(pid)
actions = []
if st is not None and st != "Z":
    try:
        os.kill(pid, signal.SIGTERM)
        actions.append("SIGTERM")
    except ProcessLookupError:
        pass
    deadline = time.monotonic() + 1.0
    while time.monotonic() < deadline:
        st = state(pid)
        if st is None or st == "Z":
            break
        time.sleep(0.02)
    if st is not None and st != "Z":
        try:
            os.kill(pid, signal.SIGKILL)
            actions.append("SIGKILL")
        except ProcessLookupError:
            pass
        time.sleep(0.1)
st = state(pid)
marker = {"pid": pid, "actions": actions, "state_after": st, "stopped": st is None or st == "Z"}
(run_dir / "stop_marker.json").write_text(json.dumps(marker), encoding="utf-8")
print("stop-hook", json.dumps(marker))
raise SystemExit(0 if marker["stopped"] else 9)
'''

ROLLBACK_HELPER = r'''
import json, sys, time
from pathlib import Path
run_dir = Path(sys.argv[1])
exit_code = int(sys.argv[2]) if len(sys.argv) > 2 else 0
marker = {"timestamp_mono": time.monotonic(), "run_dir": str(run_dir), "exit_code": exit_code}
(run_dir / "rollback_marker.json").write_text(json.dumps(marker), encoding="utf-8")
print("rollback-hook", json.dumps(marker))
raise SystemExit(exit_code)
'''


def load_module():
    spec = importlib.util.spec_from_file_location("f_only_watchdog_under_test", WATCHDOG)
    mod = importlib.util.module_from_spec(spec)
    assert spec.loader is not None
    sys.modules[spec.name] = mod
    spec.loader.exec_module(mod)
    return mod


def pid_running(pid: int) -> bool:
    try:
        text = Path(f"/proc/{pid}/stat").read_text(encoding="utf-8")
        state = text.rsplit(")", 1)[1].strip().split()[0]
        return state != "Z"
    except OSError:
        return False


def wait_for(pred, timeout: float = 15.0, interval: float = 0.05):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = pred()
        if value:
            return value
        time.sleep(interval)
    return None


class SyntheticBase(unittest.TestCase):
    def setUp(self):
        TEST_ROOT.mkdir(parents=True, exist_ok=True)
        self.base = Path(tempfile.mkdtemp(prefix="synthetic-", dir=str(TEST_ROOT)))
        self.run_dir = self.base / "run"
        self.run_dir.mkdir()
        self.artifact_dir = self.run_dir / "artifacts"
        self.artifact_dir.mkdir()
        (self.artifact_dir / "baseline.bin").write_bytes(b"b" * 1000)
        self.vhdx = self.run_dir / "synthetic.vhdx"
        self.vhdx.write_bytes(b"V" * 200_000)
        self.logs = self.base / "logs"
        (self.run_dir / "child_helper.py").write_text(CHILD_HELPER, encoding="utf-8")
        (self.run_dir / "stop_helper.py").write_text(STOP_HELPER, encoding="utf-8")
        (self.run_dir / "rollback_helper.py").write_text(ROLLBACK_HELPER, encoding="utf-8")
        self.in_proc = subprocess.Popen(
            [sys.executable, "-c", "import time; time.sleep(120)"],
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
        (self.run_dir / "in_distro_pid.txt").write_text(str(self.in_proc.pid), encoding="utf-8")

    def tearDown(self):
        # Reap only the synthetic helper process if a test failed before cleanup.
        if self.in_proc.poll() is None:
            self.in_proc.kill()
            try:
                self.in_proc.wait(timeout=2)
            except subprocess.TimeoutExpired:
                pass

    def watchdog_args(self, *, command, artifact_hard=50_000_000, artifact_reserve=1_000_000, vhdx_growth_hard=50_000_000, vhdx_reserve=1_000_000, rollback_exit=0, require_hooks=True, cancel_file=None, interval_ms=40, max_gap_ms=400):
        args = [
            sys.executable, str(WATCHDOG),
            "--f-root", "/mnt/f",
            "--log-dir", str(self.logs),
            "--interval-ms", str(interval_ms),
            "--max-sample-gap-ms", str(max_gap_ms),
            "--host-free-hard-floor-bytes", "0",
            "--host-free-reserve-bytes", "0",
            "--artifact-hard-max-bytes", str(artifact_hard),
            "--artifact-reserve-bytes", str(artifact_reserve),
            "--vhdx-growth-hard-max-bytes", str(vhdx_growth_hard),
            "--vhdx-reserve-bytes", str(vhdx_reserve),
            "--vhdx", str(self.vhdx),
            "--artifact", str(self.artifact_dir),
            "--command-json", json.dumps(command),
            "--stop-command-json", json.dumps([sys.executable, str(self.run_dir / "stop_helper.py"), str(self.run_dir)]),
            "--rollback-command-json", json.dumps([sys.executable, str(self.run_dir / "rollback_helper.py"), str(self.run_dir), str(rollback_exit)]),
            "--stop-timeout-ms", "5000",
            "--rollback-timeout-ms", "5000",
            "--child-grace-ms", "150",
        ]
        if require_hooks:
            args.append("--require-hooks")
        if cancel_file is not None:
            args.extend(["--cancel-file", str(cancel_file)])
        return args

    def child_command(self, mode="sleep", payload_bytes=0):
        return [
            sys.executable, str(self.run_dir / "child_helper.py"),
            str(self.run_dir), mode, str(self.artifact_dir), str(payload_bytes),
        ]

    def launch_watchdog(self, args):
        return subprocess.Popen(args, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)

    def read_json(self, name):
        return json.loads((self.logs / name).read_text(encoding="utf-8"))

    def assert_in_distro_stopped(self):
        try:
            self.in_proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            self.fail("in-distro synthetic process was not stopped")
        self.assertFalse(pid_running(self.in_proc.pid), "in-distro synthetic process still running")

    def assert_child_and_grandchild_stopped(self):
        pids = json.loads((self.run_dir / "child_pids.json").read_text(encoding="utf-8"))
        self.assertTrue(wait_for(lambda: not pid_running(pids["child_pid"]) and not pid_running(pids["grandchild_pid"]), timeout=5),
                        "child or grandchild still running")


class WatchdogTests(SyntheticBase):
    def test_unit_interval_limit_and_reserve_math(self):
        mod = load_module()
        limits = mod.Limits(interval_ms=1000, max_sample_gap_ms=1500)
        self.assertEqual(limits.interval_ms, 1000)
        # CLI-level validation rejects > 1000 ms.
        args = [
            sys.executable, str(WATCHDOG), "--log-dir", str(self.logs),
            "--interval-ms", "1001", "--vhdx", str(self.vhdx), "--artifact", str(self.artifact_dir),
            "--command-json", json.dumps([sys.executable, "-c", "pass"]),
        ]
        proc = subprocess.run(args, capture_output=True, text=True)
        self.assertEqual(proc.returncode, mod.EXIT_CONFIG, proc.stderr)
        self.assertIn("--interval-ms", proc.stderr)
        base = {
            "free_bytes": 5000,
            "artifact_total_bytes": 100,
            "artifact_new_bytes": 100,
            "vhdx": [{"path": "v", "size_bytes": 100, "growth_bytes": 0}],
        }
        lim = mod.Limits(
            interval_ms=100, max_sample_gap_ms=500,
            host_free_hard_floor_bytes=1000, host_free_reserve_bytes=200,
            artifact_hard_max_bytes=1000, artifact_reserve_bytes=100,
            vhdx_growth_hard_max_bytes=500, vhdx_reserve_bytes=50,
            vhdx_absolute_hard_max_bytes=1200,
        )
        self.assertEqual(mod.evaluate_metrics(base, lim), [])
        reserve = dict(base, free_bytes=1150)  # below floor+reserve(1200), above hard floor(1000)
        b = mod.evaluate_metrics(reserve, lim)
        self.assertEqual(b[0]["metric"], "host_free_bytes")
        self.assertEqual(b[0]["kind"], "reserve")
        hard = dict(base, free_bytes=999)
        self.assertEqual(mod.evaluate_metrics(hard, lim)[0]["kind"], "hard_floor")
        art_reserve = dict(base, artifact_total_bytes=901)
        b = mod.evaluate_metrics(art_reserve, lim)
        self.assertIn(("artifact_total_bytes", "reserve"), [(x["metric"], x["kind"]) for x in b])
        art_hard = dict(base, artifact_total_bytes=1001)
        self.assertIn(("artifact_total_bytes", "hard_max"), [(x["metric"], x["kind"]) for x in mod.evaluate_metrics(art_hard, lim)])
        vhdx_reserve = dict(base, vhdx=[{"path": "v", "size_bytes": 500, "growth_bytes": 451}])
        self.assertEqual(mod.evaluate_metrics(vhdx_reserve, lim)[0]["kind"], "reserve")
        vhdx_hard = dict(base, vhdx=[{"path": "v", "size_bytes": 501, "growth_bytes": 501}])
        self.assertEqual(mod.evaluate_metrics(vhdx_hard, lim)[0]["kind"], "hard_max")
        abs_reserve = dict(base, vhdx=[{"path": "v", "size_bytes": 1151, "growth_bytes": 1}])
        self.assertIn(("vhdx_size:v", "reserve"), [(x["metric"], x["kind"]) for x in mod.evaluate_metrics(abs_reserve, lim)])
        self.assertFalse(mod.is_monitor_stale(99.4, 99.0, lim))
        self.assertTrue(mod.is_monitor_stale(99.6, 99.0, lim))

    def test_threshold_reserve_aborts_stops_actual_processes_and_preserves_evidence(self):
        # 350 kB payload + 1 kB baseline > reserve trigger (300 kB) and < hard max (400 kB).
        args = self.watchdog_args(
            command=self.child_command("artifact", 350_000),
            artifact_hard=400_000, artifact_reserve=100_000,
        )
        proc = self.launch_watchdog(args)
        self.assertIsNotNone(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10), "child never started")
        self.assertIsNotNone(wait_for(lambda: (self.logs / "summary.json").exists(), timeout=15), "watchdog did not finish")
        out, err = proc.communicate(timeout=5)
        self.assertEqual(proc.returncode, 10, f"stdout={out} stderr={err}")
        summary = self.read_json("summary.json")
        self.assertEqual(summary["primary_exit_code"], 10)
        self.assertEqual(summary["final_exit_code"], 10)
        self.assertEqual(summary["status"], "threshold")
        self.assertIn("threshold", summary["primary_reason"])
        self.assertTrue(summary["peaks"]["artifact_total_peak_bytes"] > 300_000)
        self.assertTrue(summary["peaks"]["artifact_total_peak_bytes"] < 400_000,
                        "reserve must abort before hard max: %s" % summary["peaks"]["artifact_total_peak_bytes"])
        self.assertEqual((self.logs / "exit-code.txt").read_text().strip(), "10")
        self.assert_in_distro_stopped()
        self.assert_child_and_grandchild_stopped()
        self.assertTrue((self.run_dir / "stop_marker.json").exists())
        self.assertTrue((self.run_dir / "rollback_marker.json").exists())
        stop = self.read_json("stop.json")
        rollback = self.read_json("rollback.json")
        self.assertTrue(stop["executed"] and stop["success"] and stop["exit_code"] == 0)
        self.assertTrue(rollback["executed"] and rollback["success"] and rollback["exit_code"] == 0)
        self.assertTrue(Path(rollback["stdout_path"]).exists())
        self.assertTrue(Path(rollback["stderr_path"]).exists())
        samples = [json.loads(line) for line in (self.logs / "timeseries.jsonl").read_text().splitlines() if line.strip()]
        self.assertGreaterEqual(len(samples), 2)
        max_interval = max(float(s["sample_interval_ms"]) for s in samples if s["sample_interval_ms"] is not None)
        self.assertLessEqual(max_interval, 1000.0)
        self.assertTrue(any(s["breaches"] for s in samples), "breaching sample missing from timeseries")
        self.assertTrue((self.logs / "last-state.json").exists())

    def test_vhdx_growth_threshold_aborts_before_hard_max(self):
        payload = 270_000
        cmd = [
            sys.executable, str(self.run_dir / "child_helper.py"),
            str(self.run_dir), "vhdx", str(self.vhdx), str(payload),
        ]
        # Baseline 200,000 B; growth 270,000 B > reserve trigger (250,000) and < hard max (300,000).
        args = self.watchdog_args(command=cmd, vhdx_growth_hard=300_000, vhdx_reserve=50_000)
        proc = self.launch_watchdog(args)
        self.assertIsNotNone(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10), "child never started")
        self.assertIsNotNone(wait_for(lambda: (self.logs / "summary.json").exists(), timeout=15), "watchdog did not finish")
        out, err = proc.communicate(timeout=5)
        self.assertEqual(proc.returncode, 10, f"stdout={out} stderr={err}")
        summary = self.read_json("summary.json")
        self.assertEqual(summary["primary_exit_code"], 10)
        self.assertEqual(summary["status"], "threshold")
        self.assertIn("vhdx_growth", summary["primary_reason"])
        peak_growth = summary["peaks"]["vhdx_total_growth_peak_bytes"]
        self.assertGreater(peak_growth, 250_000)
        self.assertLess(peak_growth, 300_000)
        self.assertEqual(summary["peaks"]["vhdx"][str(self.vhdx)]["baseline_bytes"], 200_000)
        self.assert_in_distro_stopped()
        self.assert_child_and_grandchild_stopped()
        self.assertTrue(self.read_json("rollback.json")["executed"])

    def test_monitoring_loss_fails_closed_and_stops_processes(self):
        args = self.watchdog_args(command=self.child_command("sleep"))
        proc = self.launch_watchdog(args)
        self.assertIsNotNone(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10), "child never started")
        # Simulate loss of VHDX monitoring by renaming (not deleting) the synthetic file.
        moved = self.vhdx.with_name("synthetic.vhdx.moved")
        os.rename(self.vhdx, moved)
        self.assertIsNotNone(wait_for(lambda: (self.logs / "summary.json").exists(), timeout=15), "watchdog did not finish")
        out, err = proc.communicate(timeout=5)
        self.assertEqual(proc.returncode, 11, f"stdout={out} stderr={err}")
        summary = self.read_json("summary.json")
        self.assertEqual(summary["primary_exit_code"], 11)
        self.assertEqual(summary["final_exit_code"], 11)
        self.assertEqual(summary["status"], "monitor_failure")
        self.assertIsNotNone(summary["monitor_error"])
        self.assertIn("monitor", summary["monitor_error"].lower() + summary["primary_reason"].lower())
        self.assertEqual((self.logs / "exit-code.txt").read_text().strip(), "11")
        self.assertTrue(moved.exists(), "renamed synthetic VHDX evidence must be preserved")
        self.assert_in_distro_stopped()
        self.assert_child_and_grandchild_stopped()
        self.assertTrue(self.read_json("rollback.json")["executed"])
        self.assertTrue(self.read_json("stop.json")["executed"])
        events = [json.loads(line) for line in (self.logs / "events.jsonl").read_text().splitlines() if line.strip()]
        self.assertTrue(any(e["event"] == "monitor_error" for e in events))

    def test_cancellation_stops_processes_and_runs_rollback(self):
        args = self.watchdog_args(command=self.child_command("sleep"))
        proc = self.launch_watchdog(args)
        self.assertIsNotNone(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10), "child never started")
        self.assertIsNotNone(wait_for(lambda: (self.logs / "timeseries.jsonl").exists(), timeout=5), "no timeseries")
        proc.send_signal(signal.SIGTERM)
        out, err = proc.communicate(timeout=15)
        self.assertEqual(proc.returncode, 12, f"stdout={out} stderr={err}")
        summary = self.read_json("summary.json")
        self.assertEqual(summary["primary_exit_code"], 12)
        self.assertEqual(summary["final_exit_code"], 12)
        self.assertEqual(summary["status"], "cancelled")
        self.assertIn("cancelled", summary["primary_reason"])
        self.assertEqual((self.logs / "exit-code.txt").read_text().strip(), "12")
        self.assert_in_distro_stopped()
        self.assert_child_and_grandchild_stopped()
        self.assertTrue(self.read_json("rollback.json")["executed"])
        self.assertTrue(self.read_json("stop.json")["executed"])
        self.assertTrue((self.run_dir / "rollback_marker.json").exists())

    def test_rollback_failure_is_visible_in_final_exit_code(self):
        args = self.watchdog_args(command=self.child_command("sleep"), rollback_exit=7)
        proc = self.launch_watchdog(args)
        self.assertIsNotNone(wait_for(lambda: (self.run_dir / "child_ready").exists(), timeout=10), "child never started")
        proc.send_signal(signal.SIGTERM)
        out, err = proc.communicate(timeout=15)
        self.assertEqual(proc.returncode, 15, f"stdout={out} stderr={err}")
        summary = self.read_json("summary.json")
        self.assertEqual(summary["primary_exit_code"], 12)
        self.assertEqual(summary["final_exit_code"], 15)
        self.assertTrue(summary["rollback_failed"])
        rollback = self.read_json("rollback.json")
        self.assertTrue(rollback["executed"])
        self.assertEqual(rollback["exit_code"], 7)
        self.assertFalse(rollback["success"])
        self.assertIn("rollback-hook", Path(rollback["stdout_path"]).read_text(encoding="utf-8"))

    def test_success_does_not_invoke_abort_hooks(self):
        cmd = [sys.executable, "-c", "import time; time.sleep(0.15); print('bounded-ok')"]
        args = self.watchdog_args(command=cmd)
        proc = self.launch_watchdog(args)
        out, err = proc.communicate(timeout=10)
        self.assertEqual(proc.returncode, 0, f"stdout={out} stderr={err}")
        summary = self.read_json("summary.json")
        self.assertEqual(summary["status"], "success")
        self.assertEqual(summary["final_exit_code"], 0)
        self.assertFalse(summary["stop"]["executed"])
        self.assertFalse(summary["rollback"]["executed"])
        self.assertFalse((self.run_dir / "rollback_marker.json").exists())
        self.assertTrue((self.logs / "child.stdout").exists())
        self.assertIn("bounded-ok", (self.logs / "child.stdout").read_text(encoding="utf-8"))
        # Synthetic in-distro process was not touched because no abort occurred.
        self.assertIsNone(self.in_proc.poll())
        samples = [json.loads(line) for line in (self.logs / "timeseries.jsonl").read_text().splitlines() if line.strip()]
        max_interval = max(float(s["sample_interval_ms"]) for s in samples if s["sample_interval_ms"] is not None)
        self.assertLessEqual(max_interval, 1000.0)

    def test_child_failure_runs_cleanup_and_rolls_back(self):
        cmd = [sys.executable, "-c", "import sys; print('child-failed'); sys.exit(3)"]
        args = self.watchdog_args(command=cmd)
        proc = self.launch_watchdog(args)
        out, err = proc.communicate(timeout=10)
        self.assertEqual(proc.returncode, 13, f"stdout={out} stderr={err}")
        summary = self.read_json("summary.json")
        self.assertEqual(summary["primary_exit_code"], 13)
        self.assertEqual(summary["final_exit_code"], 13)
        self.assertIn("child-failed", (self.logs / "child.stdout").read_text(encoding="utf-8"))
        self.assert_in_distro_stopped()
        self.assertTrue(self.read_json("stop.json")["executed"])
        self.assertTrue(self.read_json("rollback.json")["executed"])


if __name__ == "__main__":
    unittest.main(verbosity=2)
