#!/usr/bin/env python3
"""Linux x86_64 guest power-cut test. Only temporary raw disks are attached."""
import argparse
from pathlib import Path
import os
import shutil
import subprocess as sp
import tempfile
import time


def run(*args, **kwargs):
    sp.run(args, check=True, **kwargs)


def install(root, binary, name):
    dest = root / name
    dest.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy(binary, dest)
    run("strip", dest)


def initramfs(tmp, cli, busybox, libs, modules):
    root = tmp / "root"
    for name in ("dev", "proc", "sys", "disk", "tmp"):
        (root / name).mkdir(parents=True)
    (root / "lib").mkdir()
    (root / "lib64").symlink_to("lib")
    for lib in ("ld-linux-x86-64.so.2", "libc.so.6", "libm.so.6", "libgcc_s.so.1", "libgc.so.1"):
        shutil.copy(libs / lib, root / "lib" / lib)
    install(root, busybox, "bin/busybox")
    for name in ("sh", "rm", "rmdir", "mount", "sleep", "cmp", "cat"):
        (root / "bin" / name).symlink_to("busybox")
    install(root, cli, "bin/dlisp")
    source = root / "writer.lisp"
    source.write_text('''(defun main ()
        (let ((payload (read-file "/payload")))
          (unless (write-file "/disk/target" payload) (throw "write failed"))
          (print "WRITES-ACKNOWLEDGED")))''')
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
    init.write_text("""#!/bin/sh
export PATH=/bin LD_LIBRARY_PATH=/lib HOME=/tmp XDG_STATE_HOME=/tmp
mount -t devtmpfs devtmpfs /dev
exec >/dev/ttyS0 2>&1 </dev/null
set -eu
mount -t proc proc /proc
mount -t sysfs sys /sys
""" + "\n".join(load) + """
for attempt in 1 2 3 4 5; do
    [ ! -b /dev/vda ] || break
    sleep 1
done
mount -t ext4 -o commit=600 /dev/vda /disk
case "$MODE" in
  verify)
    cmp /payload /disk/target
    [ "$(cat /disk/control)" = old ]
    echo VERIFIED
    ;;
  *)
    if [ "$MODE" = jit ]; then dlisp --explain-jit /writer.lisp; else "/bin/$MODE"; fi
    # Negative control. Leave dirty pages in the guest cache.
    echo unsynced > /disk/control
    [ "$(cat /disk/control)" = unsynced ]
    echo CUT-NOW
    ;;
esac
exec sleep 300
""")
    init.chmod(0o755)
    archive = tmp / "initrd"
    with archive.open("wb") as out:
        names = b"".join(os.fsencode(p.relative_to(root)) + b"\0" for p in sorted(root.rglob("*")))
        run("cpio", "--null", "-o", "--format=newc", "--owner=0:0", cwd=root,
            input=names, stdout=out)
    return archive


def boot(tmp, kernel, archive, disk, mode):
    log = tmp / "serial"
    args = ["qemu-system-x86_64", "-nodefaults", "-no-reboot", "-display", "none",
            "-machine", "accel=tcg", "-cpu", "max", "-m", "1024", "-nic", "none",
            "-serial", "stdio", "-kernel", kernel, "-initrd", archive,
            "-append", "console=ttyS0 quiet panic=1 MODE=" + mode,
            "-drive", "if=virtio,format=raw,cache=none,file=" + str(disk).replace(",", ",,")]
    with log.open("wb") as out:
        proc = sp.Popen(args, stdout=out, stderr=sp.STDOUT, stdin=sp.DEVNULL)
        try:
            deadline = time.monotonic() + 120
            while proc.poll() is None and time.monotonic() < deadline:
                text = log.read_text(errors="replace").splitlines()
                if mode == "verify" and "VERIFIED" in text:
                    return
                if mode != "verify" and "WRITES-ACKNOWLEDGED" in text and "CUT-NOW" in text:
                    if mode == "jit" and "JIT main: compiled" not in text:
                        raise RuntimeError("writer did not compile: " + repr(text))
                    return
                time.sleep(0.01)
            raise RuntimeError(mode + ": " + log.read_text(errors="replace")[:4096])
        finally:
            # No guest shutdown, unmount, sync or graceful emulator exit.
            proc.kill()
            proc.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("kernel", type=Path, help="bzImage with devtmpfs")
    parser.add_argument("--cli", type=Path, default=Path("target/debug/dlisp"))
    parser.add_argument("--busybox", type=Path, required=True, help="static x86_64 BusyBox")
    parser.add_argument("--lib-dir", type=Path, required=True, help="guest x86_64 shared libraries")
    parser.add_argument("--module", type=Path, action="append", default=[],
                        help="uncompressed guest .ko, repeat in dependency order")
    args = parser.parse_args()
    for profile in ("debug", "release"):
        lib = Path("target") / profile / "libdlisp_runtime.a"
        if not lib.is_file():
            parser.error(f"build {lib} before running this test")
    with tempfile.TemporaryDirectory() as folder:
        tmp = Path(folder)
        archive = initramfs(tmp, args.cli.resolve(), args.busybox, args.lib_dir, args.module)
        # A second write on the same filesystem could mask a missing
        # directory sync. Cut each operation independently.
        for operation in ("create", "replace"):
            seed = tmp / operation
            seed.mkdir()
            (seed / "control").write_text("old")
            if operation == "replace":
                (seed / "target").write_text("old")
            for mode in ("jit", "aot", "release"):
                disk = tmp / f"{operation}-{mode}.raw"
                run("mkfs.ext4", "-q", "-F", "-d", seed, disk, "64M")
                boot(tmp, args.kernel, archive, disk, mode)
                boot(tmp, args.kernel, archive, disk, "verify")
                print(mode, operation, "passed, unsynced control lost", flush=True)


if __name__ == "__main__":
    main()
