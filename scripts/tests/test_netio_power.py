"""NETIO JSON API contract tests without contacting an outlet."""
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import Mock, patch


spec = importlib.util.spec_from_file_location(
    "netio", Path(__file__).resolve().parents[1] / "netio-power.py"
)
netio = importlib.util.module_from_spec(spec)
spec.loader.exec_module(netio)


class NetioTests(unittest.TestCase):
    machine = "a" * 32
    serial = "24A42C123456"

    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.credentials = Path(tmp.name) / "netrc"
        self.credentials.write_text("machine 192.0.2.10 login operator password example\n")
        self.credentials.chmod(0o600)
        self.config = dict(machine=self.machine, address="192.0.2.10", netrc=str(self.credentials),
                           output=2, serial=self.serial)
        self.conn = Mock()
        mock = patch.object(netio.http.client, "HTTPSConnection", return_value=self.conn)
        self.https = mock.start()
        self.addCleanup(mock.stop)

    def response(self, state=1, serial=serial, status=200, other=None, **fields):
        output = dict(ID=2, Name="dlisp-" + self.machine[:10], State=state, Delay=10000)
        output.update(fields)
        result = Mock(status=status)
        result.read.return_value = json.dumps(dict(Agent=dict(SerialNumber=serial),
                                                   Outputs=[other or dict(ID=1, Name="spare"), output])).encode()
        return result

    def run_driver(self, *frames, action="cycle"):
        self.conn.getresponse.side_effect = frames
        with patch.object(netio.time, "sleep"):
            netio.control(self.config, action, self.machine)

    def posts(self):
        return [json.loads(c.kwargs["body"]) for c in self.conn.request.call_args_list
                if c.args[0] == "POST"]

    def test_read_only_check_and_one_short_off(self):
        self.run_driver(self.response(), action="check")
        self.assertFalse(self.posts())
        self.run_driver(self.response(), self.response(), self.response(0), self.response())
        self.assertEqual(self.posts(), [{"Outputs": [{"ID": 2, "Action": 2}]}])
        self.assertTrue(self.https.call_args.kwargs["context"].check_hostname)
        for c in self.conn.request.call_args_list:
            self.assertEqual(c.args[1], "/netio.json")
            self.assertTrue(c.kwargs["headers"]["Authorization"].startswith("Basic "))

    def test_mismatch_never_cuts_power(self):
        for changes in (dict(serial="other"), dict(Name="other"), dict(ID=3), dict(state=0),
                        dict(Delay=500), dict(status=302), dict(state=True)):
            with self.subTest(changes=changes), self.assertRaises(RuntimeError):
                self.run_driver(self.response(**changes))
        self.credentials.chmod(0o644)
        with self.assertRaisesRegex(RuntimeError, "private netrc"):
            self.run_driver()
        self.config["machine"] = "b" * 32
        with self.assertRaisesRegex(RuntimeError, "unconfirmed machine"):
            self.run_driver()
        self.assertFalse(self.posts())

    def test_duplicate_assignment_never_sends_a_command(self):
        for other in (dict(ID=1, Name="dlisp-" + self.machine[:10]), dict(ID=2, Name="spare")):
            with self.subTest(other=other), self.assertRaisesRegex(RuntimeError, "outlet"):
                self.run_driver(self.response(other=other), self.response(),
                                self.response(0), self.response())
            self.assertFalse(self.posts())

    def test_never_retry_on_uncertain_cut_or_recovery(self):
        for replies in ([TimeoutError()], [self.response(status=401)],
                        [self.response(), self.response()],
                        [self.response(), self.response(0), self.response(0)]):
            self.conn.reset_mock()
            with self.assertRaises((TimeoutError, RuntimeError)):
                self.run_driver(self.response(), *replies)
            self.assertEqual(len(self.posts()), 1)
