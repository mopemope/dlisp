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
        config = dict(checkout="/work", host="test", machine="dedicated", volume="test")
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
        request = lab.json.dumps(["lab", "volume", "write", self.request, None])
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
