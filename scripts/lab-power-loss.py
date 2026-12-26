#!/usr/bin/env python3
"""Run on a separate Linux controller. Only armed run/revalidate commands can cycle power."""
import argparse
from contextlib import contextmanager
import fcntl
import json
from pathlib import Path
import os
import re
import secrets
import shlex
import sqlite3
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
HISTORY = Path.home() / ".local/state/dlisp/power-controller/history.sqlite3"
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


def due(registry, volume, device, days, now):
    require(type(days) is int and 1 <= days <= 3650, "invalid revalidate_days")
    if volume in registry["pending"] or registry["trusted"].get(volume) != device:
        return False
    dates = registry.get("verified_at", {})
    if volume not in dates:
        return True  # Legacy approval, never dated.
    stamp = dates[volume]
    require(type(stamp) is int and 0 < stamp <= now, "invalid or future verification time")
    return now - stamp >= days * 86400


def recorded_case(machine, volume, phase, request, run, boot, now, days=None):
    """Run on the test host. A power cut must never leave the old approval active."""
    mode, operation, token = request
    require(phase in ("due", "write", "ready", "verify") and (mode, operation) in CASES
            and re.fullmatch("[0-9a-f]{32}", run)
            and re.fullmatch("[0-9a-f]{32}", token), "invalid trial")
    # A newly rebooted guest may not yet have synchronized its RTC.
    require(type(now) is int and now > 0, "invalid controller timestamp")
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
        lock = fcntl.LOCK_SH if phase in ("due", "ready") else fcntl.LOCK_EX
        fcntl.flock(fd, lock | fcntl.LOCK_NB)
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
        if phase == "due":
            return device, due(registry, volume, device, days, now)
        index = CASES.index((mode, operation))
        if phase == "write" and index == 0:
            if days is not None:
                # Another controller may have started or finished since the
                # read-only probe. Recheck under the exclusion lock.
                require(due(registry, volume, device, days, now), "no longer due for revalidation")
            trusted.pop(volume, None)
            registry.get("verified_at", {}).pop(volume, None)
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
                    return device, None
                del pending[volume]
                trusted[volume] = device
                registry.setdefault("verified_at", {})[volume] = now
                try:
                    save_registry(REGISTRY, registry)
                except OSError:
                    # Rename may have succeeded before the directory sync
                    # failed. Restore exclusion while readers are locked out.
                    del trusted[volume]
                    del registry["verified_at"][volume]
                    pending[volume] = trial
                    try:
                        save_registry(REGISTRY, registry)
                    except OSError as error:
                        raise RuntimeError("registry state uncertain after rollback failure") from error
                    raise
        return device, None
    finally:
        os.close(fd)


def remote(config, phase, request, previous=None):
    # Only the lab agent runs on the test machine. Power control stays local.
    command = shlex.join(["python3", str(Path(config["checkout"]) / "scripts/lab-power-loss.py"),
                          "agent"])
    result = sp.run(["ssh", "-oBatchMode=yes", "-oStrictHostKeyChecking=yes",
                     "-oConnectTimeout=5", "--", config["host"], command],
                    input=json.dumps([config["machine"], config["volume"], phase, request,
                                      previous, config["run"], int(time.time()), config.get("_days")]),
                    text=True, stdout=sp.PIPE, timeout=150 if phase == "write" else 15, check=True)
    response = json.loads(result.stdout)
    require(response["phase"] == phase and response["token"] == request[-1]
            and response["run"] == config["run"],
            "wrong response from test machine")
    boot = str(uuid.UUID(response["boot"]))
    device = response["device"]
    require(isinstance(device, str) and device and config.setdefault("_device", device) == device,
            "test storage changed")
    if phase == "due":
        require(type(response["due"]) is bool, "missing revalidation decision")
        return response["due"]
    return boot


def power(config, action):
    driver = Path(config["driver"])
    require(driver.is_absolute(), "use an absolute power driver path")
    confirmed = sp.check_output([driver, action, config["machine"]], timeout=60, text=True)
    require(confirmed.strip() == config["machine"], "power controller identity mismatch")


def in_window(config):
    window = config.get("_window")
    if window is None:
        return True
    clock = r"(?:[01][0-9]|2[0-3]):[0-5][0-9]"
    require(re.fullmatch(f"{clock}-{clock}", window), "invalid power window")
    start, end = window.split("-")
    require(start < end, "power window must be within one day")
    return start <= time.strftime("%H:%M", time.localtime()) < end


def run_case(config, request, progress=lambda *args, **kwargs: None):
    progress("check")
    power(config, "check")
    progress("write")
    require(in_window(config), "outside power window")
    before = remote(config, "write", request)
    progress("cycle", before=before)
    # Driver must schedule an autonomous off/on cycle, including restoration
    # if this controller disconnects. Never retry the destructive operation.
    require(in_window(config), "outside power window")
    power(config, "cycle")
    progress("reboot")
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
            progress("verify", after=after)
            require(remote(config, "verify", request, after) == after, "boot changed during check")
            return
    raise TimeoutError("no confirmed reboot of the dedicated machine")


def timestamp():
    return time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime())


@contextmanager
def history_db(*, readonly=False):
    directory = HISTORY.parent
    if not readonly:
        directory.mkdir(mode=0o700, parents=True, exist_ok=True)
    info = directory.lstat()
    require(stat.S_ISDIR(info.st_mode) and info.st_uid == os.geteuid()
            and not info.st_mode & 0o077, "expected a private history directory")
    flags = os.O_RDONLY if readonly else os.O_RDWR | os.O_CREAT
    fd = os.open(HISTORY, flags | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600)
    try:
        info = os.fstat(fd)
        require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1
                and info.st_uid == os.geteuid() and not info.st_mode & 0o077,
                "invalid history database")
    finally:
        os.close(fd)
    mode = "ro" if readonly else "rw"
    db = sqlite3.connect(HISTORY.as_uri() + "?mode=" + mode, uri=True)
    try:
        if not readonly:
            db.execute("PRAGMA synchronous=FULL")
            db.execute("""CREATE TABLE IF NOT EXISTS runs (
                id TEXT PRIMARY KEY, machine TEXT NOT NULL, volume TEXT NOT NULL,
                status TEXT NOT NULL, report TEXT NOT NULL)""")
            db.execute("CREATE INDEX IF NOT EXISTS target ON runs(machine, volume)")
        yield db
    finally:
        db.close()


def show_history(config, args):
    require(1 <= args.limit <= 1000, "history limit must be 1..1000")
    if not HISTORY.exists():
        print("[]")
        return
    query = "SELECT report FROM runs WHERE machine=? AND volume=?"
    params = [config["machine"], config["volume"]]
    if args.status:
        query += " AND status=?"
        params.append(args.status)
    if args.run:
        query += " AND id=?"
        params.append(args.run)
    with history_db(readonly=True) as db:
        rows = db.execute(query + " ORDER BY rowid DESC LIMIT ?", [*params, args.limit])
        print(json.dumps([json.loads(row[0]) for row in rows], indent=2))


def controlled_suite(action, config):
    # Only the independent controller journals progress. An interrupted
    # command leaves an incomplete run, never an inferred pass or a retry.
    report = dict(run=config["run"], machine=config["machine"], volume=config["volume"],
                  driver=Path(config["driver"]).name, action=action, started=timestamp(),
                  interval_days=config["_days"], window=config["_window"], cases=[])
    with history_db() as db:
        def record(phase, status="incomplete", **fields):
            report.update(phase=phase, status=status, updated=timestamp(),
                          device=config.get("_device"), **fields)
            with db:
                db.execute("""INSERT INTO runs VALUES (?, ?, ?, ?, ?)
                              ON CONFLICT(id) DO UPDATE SET status=excluded.status,
                              report=excluded.report""",
                           (report["run"], report["machine"], report["volume"],
                            status, json.dumps(report)))

        def progress(phase, **fields):
            case = report["cases"][-1]
            case.update(phase=phase, **fields)
            if phase == "passed":
                case["finished"] = timestamp()
            record(phase)

        print(action, "run", config["run"], flush=True)
        record("due" if action == "revalidate" else "start")
        try:
            if action == "revalidate":
                # OnCalendar timers can fire immediately on resume.
                if not in_window(config):
                    record("window", "skipped")
                    print("skipped: outside power window")
                    return
                if not remote(config, "due", [*CASES[0], secrets.token_hex(16)]):
                    record("due", "skipped")
                    print("skipped: not due or not trusted")
                    return
            for mode, operation in CASES:
                token = secrets.token_hex(16)
                report["cases"].append(dict(mode=mode, operation=operation, token=token,
                                            started=timestamp()))
                print(action, mode, operation, token, flush=True)
                run_case(config, [mode, operation, token], progress)
                progress("passed")
                print(action, mode, operation, "passed", flush=True)
        except BaseException as error:
            # Never persist command arguments, credentials or remote output.
            record(report["phase"], "failed", error=type(error).__name__,
                   exit_code=getattr(error, "returncode", None))
            raise
        record("complete", "passed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="action", required=True)
    sub.add_parser("smoke", help="local writes only, no SSH or power commands")
    sub.add_parser("agent", help="remote endpoint used by the controller")
    for name in ("run", "revalidate"):
        run = sub.add_parser(name, help="destructive, dedicated test hardware only")
        run.add_argument("config", type=Path)
        run.add_argument("--arm", required=True, help="expected dedicated machine ID")
        if name == "revalidate":
            run.add_argument("--window", help="local time HH:MM-HH:MM for power commands")
    history = sub.add_parser("history", help="read local test results without SSH or power control")
    history.add_argument("config", type=Path)
    history.add_argument("--status", choices=("passed", "failed", "incomplete", "skipped"))
    history.add_argument("--run", help="filter by run ID")
    history.add_argument("--limit", type=int, default=20)
    args = parser.parse_args()
    if args.action == "history":
        show_history(json.loads(args.config.read_text()), args)
        return
    if args.action == "agent":
        machine, volume, phase, request, previous, run_id, now, days = json.load(sys.stdin)
        boot = target_boot(machine, volume)
        if phase == "verify":
            require(previous == boot, "unexpected reboot")
        device, decision = recorded_case(machine, volume, phase, request, run_id, boot, now, days)
        print(json.dumps({"boot": boot, "phase": phase, "token": request[-1],
                          "run": run_id, "device": device, "due": decision}))
        return
    if args.action in ("run", "revalidate"):
        with args.config.open() as source:
            fcntl.flock(source, fcntl.LOCK_EX | fcntl.LOCK_NB)
            config = json.load(source)
            require(re.fullmatch("[0-9a-f]{32}", args.arm) and args.arm == config["machine"]
                    and args.arm != identity(), "refusing unconfirmed or local machine")
            config["run"] = secrets.token_hex(16)
            config.pop("_device", None)
            config["_days"] = config["revalidate_days"] if args.action == "revalidate" else None
            config["_window"] = getattr(args, "window", None)
            controlled_suite(args.action, config)
        return
    for mode, operation in CASES:
        token = secrets.token_hex(16)
        print("smoke", mode, operation, token, flush=True)
        with tempfile.TemporaryDirectory() as root:
            for phase in ("write", "verify"):
                exercise(Path(root), phase, mode, operation, token)
        print("smoke", mode, operation, "passed", flush=True)


if __name__ == "__main__":
    main()
