"""Exercise the external controller without access to a machine or power port."""
import importlib.util
import io
from pathlib import Path
import subprocess as sp
import tempfile
import unittest
from unittest.mock import patch, call


spec = importlib.util.spec_from_file_location(
    "lab", Path(__file__).resolve().parents[1] / "lab-power-loss.py"
)
lab = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lab)


class LabTests(unittest.TestCase):
    request = ["jit", "replace", "a" * 32]

    @patch.object(lab.time, "sleep")
    @patch.object(lab, "power")
    @patch.object(lab, "remote")
    def test_waits_for_reboot_and_verifies_once(self, remote, power, sleep):
        remote.side_effect = ["old", sp.CalledProcessError(255, "ssh"), "old", "new", "new"]
        lab.run_case({}, self.request)
        self.assertEqual(power.call_args_list, [call({}, "check"), call({}, "cycle")])
        remote.assert_called_with({}, "verify", self.request, "new")

    @patch.object(lab, "power")
    @patch.object(lab, "remote", side_effect=RuntimeError("not acknowledged"))
    def test_write_failure_never_cuts_power(self, remote, power):
        with self.assertRaisesRegex(RuntimeError, "not acknowledged"):
            lab.run_case({}, self.request)
        power.assert_called_once_with({}, "check")

    @patch.object(lab.time, "sleep")
    @patch.object(lab.time, "monotonic", side_effect=[0, 1, 301])
    @patch.object(lab, "power")
    @patch.object(lab, "remote", return_value="old")
    def test_same_boot_is_not_a_pass(self, remote, power, clock, sleep):
        with self.assertRaises(TimeoutError):
            lab.run_case({}, self.request)
        self.assertEqual(power.call_count, 2)

    @patch.object(lab, "run_case")
    @patch.object(lab, "identity", return_value="a" * 32)
    def test_local_or_mismatched_machine_never_armed(self, identity, run):
        with tempfile.TemporaryDirectory() as root:
            config = Path(root) / "lab.json"
            config.write_text(lab.json.dumps({"machine": "a" * 32}))
            for arm in ["a" * 32, "b" * 32]:
                with patch.object(lab.sys, "argv", ["lab", "run", str(config), "--arm", arm]):
                    with self.assertRaisesRegex(RuntimeError, "refusing"):
                        lab.main()
        run.assert_not_called()

    @patch.object(lab.sp, "run")
    def test_prior_acknowledgement_cannot_trigger_cycle(self, execute):
        execute.return_value.stdout = lab.json.dumps(
            {"phase": "write", "token": "b" * 32, "boot": str(lab.uuid.uuid4())})
        config = dict(checkout="/work", host="test", machine="dedicated", volume="test", run="run")
        with patch.object(lab, "power") as power:
            with self.assertRaisesRegex(RuntimeError, "wrong response"):
                lab.run_case(config, self.request)
            power.assert_called_once_with(config, "check")

    @patch.object(lab.sp, "run")
    @patch.object(lab.sp, "check_output", return_value="other")
    def test_wrong_outlet_stops_before_ssh_and_cycle(self, output, execute):
        config = {"driver": "/test/driver", "machine": "lab"}
        with self.assertRaisesRegex(RuntimeError, "controller identity mismatch"):
            lab.run_case(config, self.request)
        output.assert_called_once_with([Path("/test/driver"), "check", "lab"], timeout=60, text=True)
        execute.assert_not_called()

    @patch.object(lab, "exercise")
    @patch.object(lab, "identity", return_value="lab")
    @patch.object(Path, "is_mount", return_value=True)
    def test_agent_requires_volume_and_marker(self, mounted, identity, exercise):
        request = lab.json.dumps(["lab", "volume", "write", self.request, None, "a" * 32, 100, None])
        with tempfile.TemporaryDirectory() as root, patch.object(lab, "MOUNT", Path(root)):
            (Path(root) / ".dlisp-power-lab").write_text("other")
            for actual, expected in [("wrong", "volume"), ("volume", "marker")]:
                with patch.object(lab.sp, "check_output", return_value=actual), \
                        patch.object(lab.sys, "argv", ["lab", "agent"]), \
                        patch.object(lab.sys, "stdin", io.StringIO(request)):
                    with self.assertRaisesRegex(RuntimeError, expected):
                        lab.main()
            exercise.assert_not_called()

    def test_stale_payload_rejected_and_retained(self):
        with tempfile.TemporaryDirectory() as root:
            case = Path(root) / ("case-" + self.request[-1])
            case.mkdir()
            target = case / "target"
            target.write_bytes(b"previous run")
            with self.assertRaisesRegex(RuntimeError, "lost or changed"):
                lab.exercise(Path(root), "verify", *self.request)
            self.assertEqual(target.read_bytes(), b"previous run")

    def test_missing_input_or_extra_file_preserves_target(self):
        with tempfile.TemporaryDirectory() as root:
            case = Path(root) / ("case-" + self.request[-1])
            case.mkdir()
            target = case / "target"
            data = (self.request[-1] + "\n").encode() * 32768
            target.write_bytes(data)
            with self.assertRaises(RuntimeError):
                lab.exercise(Path(root), "verify", *self.request)
            self.assertEqual(target.read_bytes(), data)
            (case / "payload").write_bytes(data)
            (case / "unexpected").touch()
            with self.assertRaises(RuntimeError):
                lab.exercise(Path(root), "verify", *self.request)
            self.assertEqual(target.read_bytes(), data)


class RegistryTests(unittest.TestCase):
    machine = "b" * 32
    run_id = "c" * 32

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        directory = Path(tmp.name)
        self.record = directory / "devices.json"
        for mock in [patch.object(lab, "REGISTRY", self.record), patch.object(lab, "MOUNT"),
                     patch.object(lab, "device_id", return_value="drive"),
                     patch.object(lab, "exercise")]:
            mock.start()
            self.addCleanup(mock.stop)
        lab.MOUNT.stat.return_value.st_dev = directory.stat().st_dev + 1
        lab.save_registry(self.record, dict(machine=self.machine, pending={},
                                           trusted=dict(test="drive", other="spare")))

    def state(self):
        return lab.json.loads(self.record.read_text())

    def step(self, phase, index=0, boot="before", run_id=None):
        request = [*lab.CASES[index], f"{index:032x}"]
        lab.recorded_case(self.machine, "test", phase, request, run_id or self.run_id, boot, 2_000_000)

    def test_only_full_suite_qualifies_and_preserves_other_drives(self):
        for index in range(len(lab.CASES)):
            self.step("write", index)
            self.step("ready", index, "after")
            self.assertEqual(self.state()["trusted"], {"other": "spare"})
            self.assertEqual(self.state()["pending"]["test"]["index"], index)
            self.step("verify", index, "after")
        self.assertEqual(self.state()["trusted"], dict(test="drive", other="spare"))
        self.assertEqual(self.state()["pending"], {})
        self.assertEqual(self.record.stat().st_mode & 0o777, 0o600)
        self.assertEqual(lab.exercise.call_count, 12)

    def test_failed_retest_is_excluded_before_probe_and_after_interruption(self):
        def fail(*args, **kwargs):
            self.assertNotIn("test", self.state()["trusted"])
            raise RuntimeError("lost")
        for when in ("write", "verify"):
            lab.exercise.side_effect = None
            if when == "verify":
                self.step("write")
            lab.exercise.side_effect = fail
            with self.assertRaisesRegex(RuntimeError, "lost"):
                self.step(when, boot="after")
            self.assertEqual(self.state()["trusted"], {"other": "spare"})

    def test_old_run_reordering_same_boot_and_substitution_do_not_qualify(self):
        self.step("write", run_id="d" * 32)
        self.step("write")
        for args in [("verify", 0, "after", "d" * 32), ("write", 2), ("verify", 0)]:
            with self.assertRaises(RuntimeError):
                self.step(*args)
        lab.device_id.return_value = "substitute"
        with self.assertRaises(RuntimeError):
            self.step("verify", boot="after")
        self.assertNotIn("test", self.state()["trusted"])
        self.assertEqual(lab.exercise.call_count, 2)

    def test_invalid_or_unsynced_registry_prevents_write(self):
        with patch.object(lab, "sync_path", side_effect=OSError("no sync")):
            with self.assertRaises(OSError):
                self.step("write")
        self.record.write_text("{")
        with self.assertRaises(ValueError):
            self.step("write")
        self.record.chmod(0o644)
        with self.assertRaisesRegex(RuntimeError, "invalid registry"):
            self.step("write")
        lab.exercise.assert_not_called()

    def test_same_filesystem_cannot_store_approval(self):
        lab.MOUNT.stat.return_value.st_dev = self.record.stat().st_dev
        with self.assertRaisesRegex(RuntimeError, "separate filesystem"):
            self.step("write")
        lab.exercise.assert_not_called()

    def test_approval_sync_failure_restores_exclusion(self):
        last = len(lab.CASES) - 1
        for index in range(last):
            self.step("write", index)
            self.step("verify", index, "after")
        self.step("write", last)
        with patch.object(lab, "sync_path", side_effect=[OSError("no sync"), None]):
            with self.assertRaisesRegex(OSError, "no sync"):
                self.step("verify", last, "after")
        self.assertEqual(self.state()["trusted"], {"other": "spare"})
        self.assertIn("test", self.state()["pending"])
        with patch.object(lab, "sync_path", side_effect=OSError("again")):
            with self.assertRaisesRegex(RuntimeError, "registry state uncertain"):
                self.step("verify", last, "after")

    def test_controller_time_sets_schedule_even_if_guest_clock_resets(self):
        with patch.object(lab.time, "time", return_value=1):
            for index in range(len(lab.CASES)):
                self.step("write", index)
                self.step("verify", index, "after")
        self.assertEqual(self.state()["verified_at"]["test"], 2_000_000)

    def test_only_same_trusted_storage_is_due(self):
        state = self.state()
        self.assertTrue(lab.due(state, "test", "drive", 10, 2_000_000))  # undated
        self.assertFalse(lab.due(state, "unknown", "drive", 10, 2_000_000))
        self.assertFalse(lab.due(state, "test", "substitute", 10, 2_000_000))
        state["verified_at"] = {"test": 2_000_000 - 10 * 86400 + 1}
        self.assertFalse(lab.due(state, "test", "drive", 10, 2_000_000))
        state["verified_at"]["test"] -= 1
        self.assertTrue(lab.due(state, "test", "drive", 10, 2_000_000))
        state["pending"]["test"] = {}
        self.assertFalse(lab.due(state, "test", "drive", 10, 2_000_000))

    def test_invalid_intervals_and_timestamps_cannot_trigger_retest(self):
        for days in (None, 0, True, 1.5, 3651):
            with self.assertRaisesRegex(RuntimeError, "invalid revalidate_days"):
                lab.due(self.state(), "test", "drive", days, 2_000_000)
        for stamp in (None, True, -1, 0, int(lab.time.time()) + 600):
            state = dict(self.state(), verified_at={"test": stamp})
            with self.assertRaisesRegex(RuntimeError, "verification time"):
                lab.due(state, "test", "drive", 30, 2_000_000)

    def test_second_controller_cannot_override_newer_verification(self):
        args = [[*lab.CASES[0], "1" * 32], self.run_id, "boot", 2_000_000, 7]
        self.assertEqual(lab.recorded_case(self.machine, "test", "due", *args), ("drive", True))
        for index in range(len(lab.CASES)):
            self.step("write", index)
            self.step("verify", index, "after")
        verified = self.state()
        self.assertGreater(verified["verified_at"]["test"], 0)
        with self.assertRaisesRegex(RuntimeError, "no longer due"):
            lab.recorded_case(self.machine, "test", "write", *args)
        self.assertEqual(self.state(), verified)


class ControllerHistoryTests(unittest.TestCase):
    machine = "9" * 32

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.config = self.root / "lab.json"
        self.configure("test")
        for mock in [patch.object(lab, "identity", return_value="8" * 32),
                     patch.object(lab, "HISTORY", self.root / "local/history.sqlite3"),
                     patch.object(lab, "power"), patch.object(lab, "remote"),
                     patch.object(lab.time, "sleep")]:
            mock.start()
            self.addCleanup(mock.stop)

    def configure(self, volume):
        self.config.write_text(lab.json.dumps(dict(machine=self.machine, volume=volume,
                                                 driver="/example/test-driver", revalidate_days=7)))

    def invoke(self, action, *args):
        argv = ["lab", action, str(self.config), *args]
        if action != "history":
            argv += ["--arm", self.machine]
        with patch.object(lab.sys, "argv", argv), patch.object(lab.sys, "stdout", io.StringIO()) as out:
            lab.main()
        return out.getvalue()

    def reports(self, *args):
        return lab.json.loads(self.invoke("history", *args))

    def test_read_only_empty_and_skipped_never_touch_power(self):
        self.assertEqual(self.reports(), [])
        self.assertFalse(lab.HISTORY.exists())
        lab.remote.return_value = False
        self.invoke("revalidate")
        self.assertEqual(self.reports()[0]["status"], "skipped")
        self.assertEqual(lab.remote.call_count, 1)
        self.assertEqual(lab.remote.call_args.args[1], "due")
        lab.power.assert_not_called()

    def test_revalidation_and_failed_cycle_remain_queryable(self):
        lab.remote.side_effect = [True] + ["old", "new", "new"] * 6
        self.invoke("revalidate")
        self.assertEqual(lab.power.call_count, 12)
        report = self.reports()[0]
        self.assertEqual(report["status"], "passed")
        self.assertEqual(report["interval_days"], 7)
        self.assertEqual([(r["mode"], r["operation"]) for r in report["cases"]], lab.CASES)
        for case in report["cases"]:
            self.assertEqual((case["phase"], case["before"], case["after"]),
                             ("passed", "old", "new"))
        lab.remote.side_effect = ["old"]
        lab.power.side_effect = [None, sp.CalledProcessError(2, "private command")]
        with self.assertRaises(sp.CalledProcessError):
            self.invoke("run")
        failed = self.reports("--limit", "1")[0]
        self.assertEqual((failed["status"], failed["phase"], failed["exit_code"]),
                         ("failed", "cycle", 2))
        self.assertNotIn("private command", str(failed))
        self.assertEqual(self.reports("--run", report["run"]), [report])
        self.assertEqual(self.reports("--status", "failed"), [failed])
        self.configure("another-volume")
        self.assertFalse(self.reports())

    def test_progress_is_durable_before_power_command(self):
        def observe(config, action):
            if action == "cycle":
                current = self.reports("--status", "incomplete")[0]
                self.assertEqual(current["cases"][0]["phase"], "cycle")
                self.assertEqual(current["cases"][0]["before"], "old")
                raise KeyboardInterrupt()
        lab.power.side_effect = observe
        lab.remote.return_value = "old"
        with self.assertRaises(KeyboardInterrupt):
            self.invoke("run")
        self.assertEqual(self.reports()[0]["error"], "KeyboardInterrupt")

    def test_history_unavailable_stops_before_hardware_access(self):
        lab.HISTORY.parent.mkdir(mode=0o700)
        lab.HISTORY.symlink_to(self.config)
        with self.assertRaises(OSError):
            self.invoke("run")
        lab.power.assert_not_called()
        lab.remote.assert_not_called()

    def test_late_timer_activation_does_not_start(self):
        with patch.object(lab.time, "localtime", return_value=lab.time.strptime("10:25", "%H:%M")):
            self.invoke("revalidate", "--window", "03:00-04:30")
        self.assertEqual(self.reports()[0]["phase"], "window")
        self.assertEqual(self.reports()[0]["status"], "skipped")
        lab.power.assert_not_called()
        lab.remote.assert_not_called()

    def test_suspend_before_cycle_never_cuts_power_outside_window(self):
        clock = [lab.time.strptime("03:00", "%H:%M")]
        def respond(config, phase, *args):
            if phase == "due":
                return True
            clock[0] = lab.time.strptime("04:30", "%H:%M")
            return "old"
        lab.remote.side_effect = respond
        with patch.object(lab.time, "localtime", side_effect=lambda: clock[0]), \
                self.assertRaisesRegex(RuntimeError, "outside power window"):
            self.invoke("revalidate", "--window", "03:00-04:30")
        self.assertEqual([c.args[1] for c in lab.power.call_args_list], ["check"])
        self.assertEqual(self.reports()[0]["status"], "failed")
