#!/usr/bin/env python3
"""Run on a separate Linux controller. Only 'run --arm ...' can cycle power."""
import argparse
import fcntl
import json
from pathlib import Path
import os
import re
import secrets
import shlex
import stat
import subprocess as sp
import sys
import uuid
import tempfile
import time


ROOT = Path(__file__).resolve().parents[1]
MOUNT = Path("/mnt/dlisp-power-lab")
PROGRAM = '''(defun main ()
    (unless (write-file "target" (read-file "payload")) (throw "write failed"))
    (print "WRITES-ACKNOWLEDGED"))'''
MODES = ("jit", "aot", "release")
CASES = [(mode, op) for op in ("create", "replace") for mode in MODES]
REGISTRY = Path.home() / ".local/state/dlisp/power-lab/devices.json"


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def identity():
    return Path("/etc/machine-id").read_text().strip()


def target_boot(machine, volume):
    require(machine == identity(), "wrong test machine")
    require(not MOUNT.is_symlink() and MOUNT.is_mount(), "test volume not mounted")
    actual = sp.check_output(["findmnt", "-n", "-o", "UUID", "-M", MOUNT], text=True).strip()
    require(actual == volume and actual, "wrong test volume")
    marker = MOUNT / ".dlisp-power-lab"
    require(not marker.is_symlink() and marker.read_text().strip() == machine,
            "dedicated test volume marker missing")
    return Path("/proc/sys/kernel/random/boot_id").read_text().strip()


def sync_path(path):
    fd = os.open(path, os.O_RDONLY)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def exercise(root, phase, mode, operation, token, volume=None):
    require(mode in MODES and operation in ("create", "replace"), "unknown case")
    require(re.fullmatch("[a-f0-9]{32}", token), "bad run ID")
    case = root / ("case-" + token)
    target = case / "target"
    payload = case / "payload"
    expected = (token + "\n").encode() * 32768
    if phase == "verify":
        require(not case.is_symlink() and not target.is_symlink()
                and target.is_file() and target.read_bytes() == expected,
                f"acknowledged data lost or changed: {case}")
        require(set(case.iterdir()) == {target, payload} and not payload.is_symlink()
                and payload.is_file() and not payload.samefile(target)
                and payload.read_bytes() == expected, f"inconsistent test fixture: {case}")
        try:
            payload.unlink()
            target.unlink()
            case.rmdir()
        except OSError as error:
            raise RuntimeError(f"verification passed but cleanup failed: {case}") from error
        return

    require(phase == "write", "unknown phase")
    case.mkdir(mode=0o700)
    payload.write_bytes(expected)
    sync_path(payload)
    if operation == "replace":
        target.write_bytes(b"old")
        sync_path(target)
    sync_path(case)
    sync_path(root)
    cli = ROOT / "target/debug/dlisp"
    with tempfile.TemporaryDirectory() as tmp:
        source = Path(tmp) / "writer.lisp"
        source.write_text(PROGRAM)
        env = dict(os.environ, HOME=tmp, XDG_STATE_HOME=tmp, DLISP_RECOVERY_STATE_DIRS="")
        # The dedicated probe must be able to test a quarantined disk.
        if volume is not None:
            env.pop("DLISP_TRUSTED_WRITE_REGISTRY", None)
            env["DLISP_TRUSTED_WRITE_DEVICES"] = str(Path("/dev/disk/by-uuid") / volume)
        if mode == "jit":
            command = [cli, "--explain-jit", source]
        else:
            profile = "release" if mode == "release" else "debug"
            require((ROOT / "target" / profile / "libdlisp_runtime.a").is_file(),
                    f"build the {profile} runtime first")
            binary = Path(tmp) / "probe"
            flags = ["--release"] if mode == "release" else []
            sp.run([cli, "compile", source, "-o", binary, *flags], cwd=ROOT, env=env,
                   check=True, timeout=90, stdout=sp.DEVNULL)
            command = [binary]
        result = sp.run(command, cwd=case, env=env, capture_output=True, timeout=30, check=True)
        require(result.stdout == b"WRITES-ACKNOWLEDGED\n", "write not acknowledged")
        if mode == "jit":
            require(result.stderr == b"JIT main: compiled\n", "JIT fallback")


def device_id(volume):
    dev = MOUNT.stat().st_dev
    require(re.fullmatch("[A-Za-z0-9_-]+", volume), "invalid UUID")

    def matches(path):
        try:
            info = path.stat()
        except FileNotFoundError:
            return False
        return stat.S_ISBLK(info.st_mode) and info.st_rdev == dev

    require(matches(Path("/dev/disk/by-uuid") / volume), "wrong volume device")
    aliases = sorted(path.name for path in Path("/dev/disk/by-id").iterdir()
                     if not path.name.startswith(".") and matches(path))
    require(aliases, "test storage needs a persistent /dev/disk/by-id alias")
    return next((name for name in aliases if name.startswith("wwn-")), aliases[0])


def save_registry(path, registry):
    data = json.dumps(registry, sort_keys=True).encode()
    require(len(data) <= 1024 * 1024, "registry size limit reached")
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as file:
        tmp = Path(file.name)
        try:
            file.write(data)
            file.flush()
            os.fsync(file.fileno())
            os.replace(tmp, path)
            sync_path(path.parent)
        finally:
            tmp.unlink(missing_ok=True)


def recorded_case(machine, volume, phase, request, run, boot):
    """Run on the test host. A power cut must never leave the old approval active."""
    mode, operation, token = request
    require(phase in ("write", "ready", "verify") and (mode, operation) in CASES
            and re.fullmatch("[0-9a-f]{32}", run)
            and re.fullmatch("[0-9a-f]{32}", token), "invalid trial")
    device = device_id(volume)
    directory = REGISTRY.parent
    directory.mkdir(parents=True, exist_ok=True, mode=0o700)
    info = directory.lstat()
    require(stat.S_ISDIR(info.st_mode) and info.st_uid == os.geteuid()
            and not info.st_mode & 0o077 and info.st_dev != MOUNT.stat().st_dev,
            "use a private registry directory on a separate filesystem")
    fd = os.open(directory, os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        # Lock the directory, since the registry inode changes on each update.
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        registry = {"machine": machine, "trusted": {}, "pending": {}}
        require(not REGISTRY.is_symlink(), "invalid registry")
        if REGISTRY.exists():
            info = REGISTRY.stat()
            require(stat.S_ISREG(info.st_mode) and info.st_uid == os.geteuid()
                    and not info.st_mode & 0o077 and info.st_size <= 1024 * 1024,
                    "invalid registry")
            registry = json.loads(REGISTRY.read_bytes())
        require(registry["machine"] == machine, "foreign registry")
        pending = registry["pending"]
        trusted = registry["trusted"]
        index = CASES.index((mode, operation))
        if phase == "write" and index == 0:
            trusted.pop(volume, None)
            pending[volume] = dict(run=run, device=device, index=0)
        trial = pending.get(volume)
        require(trial and trial["run"] == run and trial["device"] == device
                and trial["index"] == index and volume not in trusted,
                "stale trial, changed storage or unexpected test order")
        if phase == "write":
            require("token" not in trial, "duplicate write")
            trial.update(token=token, before=boot)
            # Persist exclusion before starting the probe. Never add a
            # durability barrier between acknowledgement and the power cut.
            save_registry(REGISTRY, registry)
            exercise(MOUNT, phase, *request, volume=volume)
        else:
            require(trial["token"] == token, "wrong trial token")
            if phase == "verify":
                require(trial["before"] != boot, "no reboot")
                exercise(MOUNT, phase, *request, volume=volume)
                if index + 1 < len(CASES):
                    pending[volume] = dict(run=run, device=device, index=index + 1)
                    save_registry(REGISTRY, registry)
                    return
                del pending[volume]
                trusted[volume] = device
                try:
                    save_registry(REGISTRY, registry)
                except OSError:
                    # Rename may have succeeded before the directory sync
                    # failed. Restore exclusion while readers are locked out.
                    del trusted[volume]
                    pending[volume] = trial
                    try:
                        save_registry(REGISTRY, registry)
                    except OSError as error:
                        raise RuntimeError("registry state uncertain after rollback failure") from error
                    raise
    finally:
        os.close(fd)


def remote(config, phase, request, previous=None):
    # Only the lab agent runs on the test machine. Power control stays local.
    command = shlex.join(["python3", str(Path(config["checkout"]) / "scripts/lab-power-loss.py"),
                          "agent"])
    result = sp.run(["ssh", "-oBatchMode=yes", "-oStrictHostKeyChecking=yes",
                     "-oConnectTimeout=5", "--", config["host"], command],
                    input=json.dumps([config["machine"], config["volume"], phase, request, previous, config["run"]]),
                    text=True, stdout=sp.PIPE, timeout=150 if phase == "write" else 15, check=True)
    response = json.loads(result.stdout)
    require(response["phase"] == phase and response["token"] == request[-1]
            and response["run"] == config["run"],
            "wrong response from test machine")
    return str(uuid.UUID(response["boot"]))


def power(config, action):
    driver = Path(config["driver"])
    require(driver.is_absolute(), "use an absolute power driver path")
    confirmed = sp.check_output([driver, action, config["machine"]], timeout=60, text=True)
    require(confirmed.strip() == config["machine"], "power controller identity mismatch")


def run_case(config, request):
    power(config, "check")
    before = remote(config, "write", request)
    # Driver must schedule an autonomous off/on cycle, including restoration
    # if this controller disconnects. Never retry the destructive operation.
    power(config, "cycle")
    deadline = time.monotonic() + 300
    while time.monotonic() < deadline:
        time.sleep(3)
        try:
            after = remote(config, "ready", request)
        except sp.CalledProcessError as error:
            if error.returncode != 255:
                raise
            continue
        except sp.TimeoutExpired:
            continue
        if after != before:
            require(remote(config, "verify", request, after) == after, "boot changed during check")
            return
    raise TimeoutError("no confirmed reboot of the dedicated machine")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    sub.add_parser("smoke", help="local writes only, no SSH or power commands")
    sub.add_parser("agent", help="remote endpoint used by the controller")
    run = sub.add_parser("run", help="destructive, dedicated test hardware only")
    run.add_argument("config", type=Path)
    run.add_argument("--arm", required=True, help="expected dedicated machine ID")
    args = parser.parse_args()
    if args.action == "agent":
        machine, volume, phase, request, previous, run_id = json.load(sys.stdin)
        boot = target_boot(machine, volume)
        if phase == "verify":
            require(previous == boot, "unexpected reboot")
        recorded_case(machine, volume, phase, request, run_id, boot)
        print(json.dumps({"boot": boot, "phase": phase, "token": request[-1], "run": run_id}))
        return
    if args.action == "run":
        with args.config.open() as source:
            fcntl.flock(source, fcntl.LOCK_EX | fcntl.LOCK_NB)
            config = json.load(source)
            require(re.fullmatch("[0-9a-f]{32}", args.arm) and args.arm == config["machine"]
                    and args.arm != identity(), "refusing unconfirmed or local machine")
            config["run"] = secrets.token_hex(16)
            suite(args.action, config)
    else:
        suite(args.action)


def suite(action, config=None):
    for mode, operation in CASES:
        request = [mode, operation, secrets.token_hex(16)]
        print(action, *request, flush=True)
        if action == "run":
            run_case(config, request)
        else:
            with tempfile.TemporaryDirectory() as root:
                for phase in ("write", "verify"):
                    exercise(Path(root), phase, *request)
        print(action, mode, operation, "passed", flush=True)


if __name__ == "__main__":
    main()
