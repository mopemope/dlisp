"""Reject incomplete guest evidence, including JIT fallback during recovery."""
import importlib.util
from pathlib import Path
import unittest


spec = importlib.util.spec_from_file_location(
    "power_loss", Path(__file__).resolve().parents[1] / "verify-power-loss.py"
)
power_loss = importlib.util.module_from_spec(spec)
spec.loader.exec_module(power_loss)


class PowerLossTests(unittest.TestCase):
    def test_stage_requires_staging_and_control_before_cut(self):
        complete = power_loss.complete
        self.assertFalse(complete(["STAGED"], "stage", "aot"))
        self.assertTrue(complete(["STAGED", "CUT-NOW"], "stage", "aot"))
        with self.assertRaisesRegex(RuntimeError, "missing STAGED"):
            complete(["CUT-NOW"], "stage", "aot")
        with self.assertRaisesRegex(RuntimeError, "unexpected publication"):
            complete(["WRITES-ACKNOWLEDGED", "STAGED", "CUT-NOW"], "stage", "release")

    def test_interrupted_jit_requires_dispatch_evidence(self):
        lines = ["STAGED", "CUT-NOW"]
        with self.assertRaisesRegex(RuntimeError, "missing compiled JIT"):
            power_loss.complete(lines, "stage", "jit")
        self.assertTrue(power_loss.complete(["JIT-ENTERED", *lines], "stage", "jit"))

    def test_recovery_requires_two_compiled_startups(self):
        probe = ["JIT main: compiled", "PROBED"]
        lines = probe * 2 + ["RECOVERED"]
        self.assertTrue(power_loss.complete(lines, "recover", "jit"))
        for index in (0, 1):
            with self.assertRaises(RuntimeError):
                power_loss.complete(lines[:index] + lines[index + 1:], "recover", "jit")
