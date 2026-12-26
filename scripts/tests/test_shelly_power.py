"""Exercise the Shelly driver without contacting a power outlet."""
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch


spec = importlib.util.spec_from_file_location(
    "shelly", Path(__file__).resolve().parents[1] / "shelly-power.py"
)
shelly = importlib.util.module_from_spec(spec)
spec.loader.exec_module(shelly)


class DriverTests(unittest.TestCase):
    machine = "a" * 32

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        path = Path(tmp.name) / "netrc"
        path.touch(mode=0o600)
        self.config = dict(machine=self.machine, address="192.0.2.1", device="test", switch=1,
                           netrc=str(path))
        self.replies = [
            dict(id="test", gen=2, auth_en=True),
            dict(id=1, name=self.machine, auto_on=False, auto_off=False),
            dict(id=1, output=True),
            dict(was_on=True),
            dict(id=1, output=False, timer_duration=10),
            dict(id=1, output=True),
        ]
        self.sent = []

    def send(self, command, *, input, **kwargs):
        self.assertEqual(command[-1], "http://192.0.2.1/rpc")
        self.assertIn("--digest", command)
        request = json.loads(input)
        self.sent.append(request)
        result = self.replies.pop(0)
        if isinstance(result, Exception):
            raise result
        return json.dumps(dict(id=request["id"], src="test", result=result))

    def run_driver(self, action="cycle"):
        with patch.object(shelly.sp, "check_output", side_effect=self.send), \
                patch.object(shelly.time, "sleep"):
            shelly.control(self.config, action, self.machine)

    def mutations(self):
        return [r["params"] for r in self.sent if r["method"] == "Switch.Set"]

    def test_check_is_read_only(self):
        self.run_driver("check")
        self.assertEqual([r["method"] for r in self.sent],
                         ["Shelly.GetDeviceInfo", "Switch.GetConfig", "Switch.GetStatus"])

    def test_rechecks_outlet_and_arms_one_autonomous_cycle(self):
        self.run_driver()
        self.assertEqual(self.mutations(), [dict(id=1, on=False, toggle_after=10)])
        self.assertFalse(self.replies)

    def test_wrong_machine_or_unsafe_outlet_never_cycled(self):
        for index, change in [(0, dict(id="other")), (0, dict(auth_en=False)),
                              (1, dict(id=2)), (1, dict(name="other")), (1, dict(auto_on=True)),
                              (2, dict(output=False)), (2, dict(errors=["overpower"])),
                              (2, dict(timer_started_at=1))]:
            with self.subTest(change=change), patch.object(
                    self, "replies", [r.copy() for r in self.replies]):
                self.replies[index].update(change)
                with self.assertRaises(RuntimeError):
                    self.run_driver()
                self.assertFalse(self.mutations())
        self.sent.clear()
        self.config["machine"] = "b" * 32
        with self.assertRaises(RuntimeError):
            self.run_driver()
        self.assertFalse(self.sent)

    def test_no_retry_after_uncertain_cycle_or_missing_restoration(self):
        for index, reply in [(3, TimeoutError()), (4, dict(id=1, output=False)),
                             (5, dict(id=1, output=False))]:
            with self.subTest(index=index), patch.object(self, "replies", self.replies.copy()):
                self.sent.clear()
                self.replies[index] = reply
                with self.assertRaises((RuntimeError, TimeoutError)):
                    self.run_driver()
                self.assertEqual(len(self.mutations()), 1)

    def test_wrong_source_and_insecure_credentials(self):
        self.config["device"] = "unexpected"
        with self.assertRaisesRegex(RuntimeError, "unexpected response"):
            self.run_driver()
        Path(self.config["netrc"]).chmod(0o644)
        with self.assertRaisesRegex(RuntimeError, "private netrc"):
            self.run_driver()
