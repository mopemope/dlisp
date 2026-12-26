#!/usr/bin/env python3
"""Controller-side driver for a dedicated Shelly Gen2+ switch with Digest auth."""
import argparse
import ipaddress
import json
import os
from pathlib import Path
import re
import secrets
import stat
import subprocess as sp
import time


OFF_SECONDS = 10


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def rpc(config, method, **params):
    address = ipaddress.IPv4Address(config["address"])
    credentials = Path(config["netrc"])
    info = credentials.lstat()
    require(credentials.is_absolute() and stat.S_ISREG(info.st_mode)
            and info.st_uid == os.geteuid() and not info.st_mode & 0o077,
            "expected a private netrc file owned by the operator")
    request = {"id": secrets.randbelow(2**30), "src": "dlisp-lab",
               "method": method, "params": params}
    # No proxy, curl startup files, redirects or retries for power commands.
    output = sp.check_output([
        "curl", "--disable", "--noproxy", "*", "--digest", "--netrc-file", credentials,
        "--silent", "--show-error", "--fail", "--max-time", "5", "--max-filesize", "16384",
        "--header", "Content-Type: application/json", "--data-binary", "@-",
        f"http://{address}/rpc",
    ], input=json.dumps(request), text=True, timeout=6)
    frame = json.loads(output)
    require(frame["id"] == request["id"] and frame["src"] == config["device"]
            and "error" not in frame and isinstance(frame.get("result"), dict),
            f"unexpected response to {method}")
    return frame["result"]


def control(config, action, machine):
    require(action in ("check", "cycle") and re.fullmatch("[0-9a-f]{32}", machine)
            and machine == config["machine"]
            and machine != Path("/etc/machine-id").read_text().strip(),
            "refusing local or unconfirmed machine")
    port = config["switch"]
    require(type(port) is int and port >= 0, "invalid switch")
    device = rpc(config, "Shelly.GetDeviceInfo")
    require(device["id"] == config["device"] and device["gen"] >= 2
            and device["auth_en"] is True, "wrong or unprotected power controller")
    switch = rpc(config, "Switch.GetConfig", id=port)
    require(switch["id"] == port and switch["name"] == machine
            and switch["auto_on"] is False and switch["auto_off"] is False,
            "wrong switch assignment or conflicting timer")

    def check_output(on):
        state = rpc(config, "Switch.GetStatus", id=port)
        require(state["id"] == port and state["output"] is on and not state.get("errors"),
                "unexpected switch state")
        if on:
            require("timer_started_at" not in state and "timer_duration" not in state,
                    "active switch timer")
        else:
            require(state.get("timer_duration") == OFF_SECONDS
                    and state.get("timer_type", "toggle_after") == "toggle_after",
                    "missing autonomous restoration timer")

    check_output(True)
    if action == "cycle":
        # One command arms restoration on the relay itself, even if SSH or
        # the controller fails immediately after the power cut.
        result = rpc(config, "Switch.Set", id=port, on=False, toggle_after=OFF_SECONDS)
        require(result["was_on"] is True, "switch was not on")
        check_output(False)
        time.sleep(OFF_SECONDS + 1)
        check_output(True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("check", "cycle"))
    parser.add_argument("machine")
    args = parser.parse_args()
    config = json.loads(Path(os.environ["DLISP_SHELLY_CONFIG"]).read_text())
    control(config, args.action, args.machine)
    print(args.machine)


if __name__ == "__main__":
    main()
