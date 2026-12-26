#!/usr/bin/env python3
"""Linux x86_64 guest power-cut test. Only temporary raw disks are attached."""
import argparse
import json
from pathlib import Path
import os
import re
import shutil
import struct
import subprocess as sp
import tempfile
import time


# QEMU block/blklogwrites.c, log format v1. virtio-blk presents a volatile
# write cache with explicit FLUSH, not native FUA. Reject other operations.
SECTOR = 512
LOG_MAGIC = 0x6A736677736872
FLUSH = 1
DEVICE_MARKER = b"volatile-device-control".ljust(4096, b"!")


def durable_image(seed, log, live, *, false_flush=False):
    """Replay the guest's block requests, losing the entire unflushed tail."""
    if len(log) < SECTOR:
        raise ValueError("missing block log")
    magic, version, count, size = struct.unpack_from("<QQQI", log)
    if (magic, version, size) != (LOG_MAGIC, 1, SECTOR):
        raise ValueError("unknown block log format")
    visible = bytearray(seed)
    first = durable = None
    pos = SECTOR
    for _ in range(count):
        if pos + SECTOR > len(log):
            raise ValueError("missing request header")
        sector, length, flags, extra = struct.unpack_from("<QQQQ", log, pos)
        pos += SECTOR
        if flags == FLUSH and not (sector or length or extra):
            durable = bytes(visible)
            if first is None:
                first = durable
            continue
        if flags or extra or not length:
            raise ValueError("unsupported block operation")
        start, size = sector * SECTOR, length * SECTOR
        if start + size > len(seed) or pos + size > len(log):
            raise ValueError("invalid block write range")
        visible[start:start + size] = log[pos:pos + size]
        pos += size
    if pos != len(log):
        raise ValueError(f"block log has {len(log) - pos} trailing bytes after {count} requests")
    if visible != live:
        raise ValueError("block log does not reconstruct the live disk")
    if durable is None:
        raise ValueError("no device flush")
    if DEVICE_MARKER not in visible:
        raise ValueError("direct write missing from live disk")
    if DEVICE_MARKER in durable:
        raise ValueError("direct write did not remain volatile: present at last FLUSH")
    if false_flush:
        # The first barrier worked. All later barriers reported success
        # without persisting anything, including the final rename.
        if first == durable:
            raise ValueError("missing distinct flush checkpoints")
        return first
    return durable


def run(*args, **kwargs):
    sp.run(args, check=True, **kwargs)


def install(root, binary, name):
    dest = root / name
    dest.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy(binary, dest)
    run("strip", dest)


def copy_dependencies(root, binary, libs):
    # The guest libraries may target a different CPU than the host.
    dynamic = sp.check_output(["readelf", "-dW", binary], env={**os.environ, "LC_ALL": "C"})
    for name in re.findall(rb"\(NEEDED\).*?\[([^/\]]+)\]", dynamic):
        lib = os.fsdecode(name)
        dest = root / "lib" / lib
        if not dest.exists():
            shutil.copy(libs / lib, dest)
            copy_dependencies(root, dest, libs)


def initramfs(tmp, cli, busybox, libs, modules, strace, flock=None):
    root = tmp / "root"
    for name in ("dev", "proc", "sys", "disk", "tmp"):
        (root / name).mkdir(parents=True)
    (root / "lib").mkdir()
    (root / "lib64").symlink_to("lib")
    for lib in ("ld-linux-x86-64.so.2", "libc.so.6", "libm.so.6", "libgcc_s.so.1", "libgc.so.1"):
        shutil.copy(libs / lib, root / "lib" / lib)
    install(root, busybox, "bin/busybox")
    for name in ("sh", "rm", "rmdir", "mount", "sleep", "cmp", "cat", "sync", "umount"):
        (root / "bin" / name).symlink_to("busybox")
    install(root, cli, "bin/dlisp")
    for name, binary in [("strace", strace), ("flock", flock)]:
        if binary:
            install(root, binary, "bin/" + name)
            copy_dependencies(root, binary, libs)
    machine = "a" * 32
    (root / "etc").mkdir()
    (root / "etc/machine-id").write_text(machine)
    for state in ("trusted", "pending", "overdue"):
        # Pending must take precedence even over a stale approval.
        registry = dict(machine=machine, trusted={"lab-volume": "lab-drive"}, pending={})
        registry["verified_at"] = {"lab-volume": 1 if state == "overdue" else int(time.time()) - 86400}
        registry["revalidate_days"] = {"lab-volume": 30}
        if state == "pending":
            registry["pending"]["lab-volume"] = {"index": 0}
        path = root / (state + ".json")
        path.write_text(json.dumps(registry))
        path.chmod(0o600)
    source = root / "writer.lisp"
    source.write_text('''(defun main ()
        (if (file-exists? "/probe")
            (print "PROBED")
            (if (file-exists? "/denied")
                (try (write-file "/disk/dest/target" "must not publish")
                     (catch e (print (error-value e))))
                (let ((payload (read-file "/payload")))
                  (unless (write-file "/disk/dest/target" payload) (throw "write failed"))
                  (print "WRITES-ACKNOWLEDGED")))))''')
    (root / "old").write_bytes(b"old")
    (root / "direct").write_bytes(DEVICE_MARKER)
    (root / "baseline").write_bytes(b"o" * len(DEVICE_MARKER))
    (root / "payload").write_bytes(b"durable-data\n" * 100000)
    for mode in ("aot", "release"):
        exe = tmp / mode
        run(cli, "compile", source, "-o", exe, *(["--release"] if mode == "release" else []))
        install(root, exe, "bin/" + mode)
    load = []
    for index, module in enumerate(modules):
        name = f"driver{index}.ko"
        shutil.copy(module, root / name)
        load.append(f"/bin/busybox insmod /{name}")
    init = root / "init"
    (root / "modules").write_text("\n".join(load) + "\n")
    shutil.copy(Path(__file__).with_name("power-loss-init.sh"), init)
    init.chmod(0o755)
    archive = tmp / "initrd"
    with archive.open("wb") as out:
        names = b"".join(os.fsencode(p.relative_to(root)) + b"\0" for p in sorted(root.rglob("*")))
        run("cpio", "--null", "-o", "--format=newc", "--owner=0:0", cwd=root,
            input=names, stdout=out)
    return archive


def complete(lines, phase, mode):
    if phase in ("verify", "cache-verify"):
        return "VERIFIED" in lines
    if phase.startswith("false-"):
        if "REJECTED" not in lines:
            return False
        if lines.count("write-file error: untrusted storage") != 5 or "WRITES-ACKNOWLEDGED" in lines:
            raise RuntimeError("untrusted device was not rejected")
    elif phase == "recover":
        if "RECOVERED" not in lines:
            return False
        if lines.count("PROBED") != 2:
            raise RuntimeError("expected two read-only startups")
    else:
        if "CUT-NOW" not in lines:
            return False
        marker = "STAGED" if phase == "stage" else "WRITES-ACKNOWLEDGED"
        if marker not in lines:
            raise RuntimeError(f"missing {marker}")
    if phase in ("stage", "recover") and "WRITES-ACKNOWLEDGED" in lines:
        raise RuntimeError("unexpected publication")
    if mode == "jit":
        evidence = "JIT-ENTERED" if phase == "stage" else "JIT main: compiled"
        expected = 5 if phase.startswith("false-") else 2 if phase == "recover" else 1
        if lines.count(evidence) != expected:
            raise RuntimeError(f"{phase}: missing compiled JIT main")
    return True


def boot(tmp, kernel, archive, disk, mode, phase):
    log = tmp / "serial"
    drive = ["-drive", "if=virtio,format=raw,cache=none,file=" + str(disk).replace(",", ",,")]
    if phase == "cache-write":
        trace = tmp / "requests"
        trace.write_bytes(b"")
        live = tmp / "live.raw"
        shutil.copyfile(disk, live)
        block = {
            "driver": "blklogwrites", "node-name": "device",
            "file": {"driver": "file", "filename": str(live)},
            "log": {"driver": "file", "filename": str(trace)},
            "log-sector-size": SECTOR, "log-super-update-interval": 1,
        }
        drive = ["-blockdev", json.dumps(block), "-device",
                 "virtio-blk-pci,drive=device,write-cache=on,discard=off,write-zeroes=off"]
    if phase.startswith("false-"):
        # A real, distinct device must not authorize writes to the failed one.
        other = tmp / "other.raw"
        with other.open("wb") as scratch:
            scratch.truncate(1024 * 1024)
        drive.extend(["-drive", "if=virtio,format=raw,file=" + str(other).replace(",", ",,")])
    args = ["qemu-system-x86_64", "-nodefaults", "-no-reboot", "-display", "none",
            "-machine", "accel=tcg", "-cpu", "max", "-m", "1024", "-nic", "none",
            "-serial", "stdio", "-kernel", kernel, "-initrd", archive,
            "-append", f"console=ttyS0 quiet panic=1 MODE={mode} PHASE={phase}",
            *drive]
    with log.open("wb") as out:
        proc = sp.Popen(args, stdout=out, stderr=sp.STDOUT, stdin=sp.DEVNULL)
        try:
            deadline = time.monotonic() + 120
            while proc.poll() is None and time.monotonic() < deadline:
                text = log.read_text(errors="replace").splitlines()
                if complete(text, phase, mode):
                    return
                time.sleep(0.01)
            raise RuntimeError(f"{mode} {phase}: " + log.read_text(errors="replace")[:4096])
        finally:
            # No guest shutdown, unmount, sync or graceful emulator exit.
            proc.kill()
            proc.wait()


def create_disk(seed, disk):
    # Lazy inode-table zeroing can issue a device-wide FLUSH after the
    # unsynced control write, even with a long journal commit interval.
    # Finish this work before tracing starts, without adding a guest sync.
    run("mkfs.ext4", "-q", "-F", "-E", "lazy_itable_init=0", "-d", seed, disk, "64M")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kernel", type=Path, help="bzImage with devtmpfs")
    parser.add_argument("--cli", type=Path, default=Path("target/debug/dlisp"))
    parser.add_argument("--busybox", type=Path, required=True, help="static x86_64 BusyBox")
    parser.add_argument("--lib-dir", type=Path, required=True, help="guest x86_64 shared libraries")
    parser.add_argument("--device-cache", action="store_true",
                        help="also discard writes not protected by a device flush")
    parser.add_argument("--flock", type=Path, help="guest util-linux flock for --device-cache")
    parser.add_argument("--strace", type=Path, help="guest strace to also test cuts before rename")
    parser.add_argument("--module", type=Path, action="append", default=[],
                        help="uncompressed guest .ko, repeat in dependency order")
    args = parser.parse_args()
    flock = None
    if args.device_cache:
        flock = args.flock or shutil.which("flock")
        if not flock:
            parser.error("--device-cache requires util-linux flock on PATH or --flock")
    for profile in ("debug", "release"):
        lib = Path("target") / profile / "libdlisp_runtime.a"
        if not lib.is_file():
            parser.error(f"build {lib} before running this test")
    with tempfile.TemporaryDirectory() as folder:
        tmp = Path(folder)
        archive = initramfs(tmp, args.cli.resolve(), args.busybox, args.lib_dir, args.module,
                            args.strace, flock=flock)
        # A second write on the same filesystem could mask a missing
        # directory sync. Cut each operation independently.
        cases = [("create", "write", "verify"), ("replace", "write", "verify")]
        if args.device_cache:
            cases.extend([("cache-create", "cache-write", "cache-verify"),
                          ("cache-replace", "cache-write", "cache-verify")])
        if args.strace:
            cases.append(("interrupted", "stage", "recover"))
        for operation, before, after in cases:
            seed = tmp / operation
            (seed / "dest").mkdir(parents=True)
            (seed / "control").write_text("old")
            if before == "cache-write":
                shutil.copyfile(tmp / "root/baseline", seed / "device-control")
            if operation not in ("create", "cache-create"):
                (seed / "dest" / "target").write_text("old")
            for mode in ("jit", "aot", "release"):
                disk = tmp / f"{operation}-{mode}.raw"
                create_disk(seed, disk)
                boot(tmp, args.kernel, archive, disk, mode, before)
                if before == "cache-write":
                    # Only the emulated device's treatment of FLUSH changes.
                    # Both restarts use exactly the same acknowledged writes.
                    seed_bytes = disk.read_bytes()
                    log = (tmp / "requests").read_bytes()
                    live = (tmp / "live.raw").read_bytes()
                    disk.write_bytes(durable_image(seed_bytes, log, live))
                    faulty = tmp / "faulty.raw"
                    faulty.write_bytes(durable_image(seed_bytes, log, live, false_flush=True))
                    del seed_bytes, log, live
                boot(tmp, args.kernel, archive, disk, mode, after)
                print(mode, operation, "passed, unsynced control lost", flush=True)
                if before == "cache-write":
                    phase = operation.replace("cache-", "false-")
                    boot(tmp, args.kernel, archive, faulty, mode, phase)
                    print(mode, phase, "passed, loss confirmed and retry denied", flush=True)


if __name__ == "__main__":
    main()
