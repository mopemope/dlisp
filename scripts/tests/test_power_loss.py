"""Reject incomplete guest evidence, including JIT fallback during recovery."""
import importlib.util
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import tempfile
import unittest
from unittest.mock import patch


spec = importlib.util.spec_from_file_location(
    "power_loss", Path(__file__).resolve().parents[1] / "verify-power-loss.py"
)
power_loss = importlib.util.module_from_spec(spec)
spec.loader.exec_module(power_loss)


class PowerLossTests(unittest.TestCase):
    @unittest.skipUnless(shutil.which("mkfs.ext4") and shutil.which("dumpe2fs"),
                         "requires e2fsprogs")
    def test_inode_tables_are_initialized_before_the_guest_starts(self):
        with tempfile.TemporaryDirectory() as folder:
            seed = Path(folder) / "seed"
            seed.mkdir()
            (seed / "control").write_text("old")
            disk = Path(folder) / "guest.raw"
            # Force a lazy default even on hosts that initialize eagerly.
            # dumpe2fs needs checksummed groups to display ITABLE_ZEROED.
            config = Path(folder) / "mke2fs.conf"
            config.write_text("""[defaults]
    lazy_itable_init = true
[fs_types]
    ext4 = {
        features = has_journal,extent,metadata_csum
    }
    small = {
        blocksize = 1024
    }
""")
            with patch.dict(os.environ, MKE2FS_CONFIG=str(config)):
                power_loss.create_disk(seed, disk)
            layout = subprocess.check_output(
                ["dumpe2fs", disk], env={**os.environ, "LC_ALL": "C"},
                stderr=subprocess.PIPE, text=True)
        groups = re.findall(r"^Group [0-9]+:.*", layout, re.MULTILINE)
        self.assertGreater(len(groups), 1, "expected multiple ext4 block groups")
        for group in groups:
            self.assertIn("ITABLE_ZEROED", group)

    def test_device_cache_uses_standalone_flock(self):
        # Ubuntu's BusyBox has no flock applet. Build the guest tree with
        # placeholder binaries and no external linker, strip or cpio.
        with tempfile.TemporaryDirectory() as folder, patch.object(power_loss, "run"), \
                patch.object(power_loss, "copy_dependencies") as deps:
            root = Path(folder)
            for name in ("ld-linux-x86-64.so.2", "libc.so.6", "libm.so.6", "libgcc_s.so.1",
                         "libgc.so.1", "aot", "release", "busybox", "dlisp", "flock"):
                (root / name).write_text(name)
            power_loss.initramfs(root, root / "dlisp", root / "busybox", root, [], None,
                                 flock=root / "flock")
            guest = root / "root"
            self.assertEqual((guest / "bin/flock").read_text(), "flock")
            deps.assert_called_once_with(guest, root / "flock", root)
            init = (guest / "init").read_text()
            self.assertNotIn("busybox flock", init)
            self.assertIn("/bin/flock", init)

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


class DeviceCacheTests(unittest.TestCase):
    sector = power_loss.SECTOR
    seed = bytes(sector * 16)
    marker = power_loss.DEVICE_MARKER
    flush = struct.pack("<QQQQ", 0, 0, power_loss.FLUSH, 0).ljust(sector, b"\0")

    def write(self, offset, data):
        header = struct.pack("<QQQQ", offset, len(data) // self.sector, 0, 0)
        return header.ljust(self.sector, b"\0") + data

    def log(self, *entries):
        header = struct.pack("<QQQI", power_loss.LOG_MAGIC, 1, len(entries), self.sector)
        return header.ljust(self.sector, b"\0") + b"".join(entries)

    def test_last_flush_preserves_only_committed_overwrites(self):
        first = b"a" * self.sector
        second = b"b" * self.sector
        log = self.log(self.write(0, first), self.flush, self.write(1, second),
                       self.flush, self.write(0, self.marker))
        live = self.marker + self.seed[len(self.marker):]
        self.assertEqual(power_loss.durable_image(self.seed, log, live),
                         first + second + self.seed[2 * self.sector:])

    def test_dishonest_flush_loses_later_commits(self):
        old = b"a" * self.sector
        new = b"b" * self.sector
        log = self.log(self.write(0, old), self.flush, self.write(0, new),
                       self.flush, self.write(1, self.marker))
        live = new + self.marker + self.seed[self.sector + len(self.marker):]
        self.assertEqual(power_loss.durable_image(self.seed, log, live, false_flush=True),
                         old + self.seed[self.sector:])
        self.assertEqual(power_loss.durable_image(self.seed, log, live),
                         new + self.seed[self.sector:])

    def test_false_flush_requires_real_policy_error(self):
        lines = ["JIT main: compiled", "REJECTED"]
        with self.assertRaisesRegex(RuntimeError, "not rejected"):
            power_loss.complete(lines, "false-create", "jit")
        evidence = ["JIT main: compiled", "write-file error: untrusted storage"]
        for count in (1, 2, 3, 4):
            with self.assertRaisesRegex(RuntimeError, "not rejected"):
                power_loss.complete(evidence * count + ["REJECTED"], "false-create", "jit")
        self.assertTrue(power_loss.complete(evidence * 5 + ["REJECTED"], "false-create", "jit"))

    def test_rejects_missing_flush_and_ineffective_negative_control(self):
        write = self.write(0, self.marker)
        live = self.marker + self.seed[len(self.marker):]
        with self.assertRaisesRegex(ValueError, "no device flush"):
            power_loss.durable_image(self.seed, self.log(write), live)
        with self.assertRaisesRegex(ValueError, "missing from live disk"):
            power_loss.durable_image(self.seed, self.log(self.flush), self.seed)
        with self.assertRaisesRegex(ValueError, "did not remain volatile"):
            power_loss.durable_image(self.seed, self.log(write, self.flush), live)

    def test_rejects_incomplete_or_unsupported_block_log(self):
        valid = self.log(self.flush, self.write(0, self.marker))
        live = self.marker + self.seed[len(self.marker):]
        unknown = struct.pack("<QQQQ", 0, 0, 4, 0).ljust(self.sector, b"\0")
        for log in (valid[:-1], self.log(unknown),
                    self.log(self.write(16, self.marker)), b"bad"):
            with self.assertRaises(ValueError):
                power_loss.durable_image(self.seed, log, live)
        with self.assertRaisesRegex(ValueError, "trailing bytes"):
            power_loss.durable_image(self.seed, valid + b"?", live)
        with self.assertRaisesRegex(ValueError, "live disk"):
            power_loss.durable_image(self.seed, valid, self.seed)
