#!/usr/bin/env python3
"""Controller-side NETIO JSON API driver. Require authenticated HTTPS."""
import argparse
import base64
import http.client
import ipaddress
import json
import netrc
import os
from pathlib import Path
import re
import ssl
import stat
import time


OFF_MS = 10000


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def request(config, body=None):
    address = str(ipaddress.IPv4Address(config["address"]))
    credentials = Path(config["netrc"])
    info = credentials.lstat()
    require(credentials.is_absolute() and stat.S_ISREG(info.st_mode)
            and info.st_uid == os.geteuid() and not info.st_mode & 0o077,
            "expected a private netrc file owned by the operator")
    user, _, password = netrc.netrc(credentials).hosts[address]
    require(user and password and ":" not in user, "missing NETIO credentials")
    auth = base64.b64encode(f"{user}:{password}".encode()).decode()
    context = ssl.create_default_context(cafile=config.get("ca_file"))
    connection = http.client.HTTPSConnection(address, context=context, timeout=5)
    try:
        headers = {"Authorization": "Basic " + auth, "Content-Type": "application/json"}
        # One HTTPS exchange, no redirects or retries on uncertain POSTs.
        connection.request("GET" if body is None else "POST", "/netio.json",
                           body=None if body is None else json.dumps(body), headers=headers)
        response = connection.getresponse()
        require(response.status == 200, "NETIO request rejected")
        data = response.read(65537)
        require(len(data) <= 65536, "oversized NETIO response")
        return json.loads(data)
    finally:
        connection.close()


def control(config, action, machine):
    require(action in ("check", "cycle") and re.fullmatch("[0-9a-f]{32}", machine)
            and machine == config["machine"]
            and machine != Path("/etc/machine-id").read_text().strip(),
            "refusing local or unconfirmed machine")
    port = config["output"]
    serial = config["serial"]
    require(type(port) is int and port > 0 and re.fullmatch("[0-9A-Fa-f]{12}", serial),
            "invalid output or serial number")

    def outlet(frame):
        require(frame["Agent"]["SerialNumber"] == serial, "wrong NETIO device")
        outputs = frame["Outputs"]
        label = "dlisp-" + machine[:10]
        ports = [p for p in outputs if p["ID"] == port]
        require(len(ports) == 1 and type(ports[0]["ID"]) is int
                and ports[0]["Name"] == label
                and sum(p["Name"] == label for p in outputs) == 1,
                "wrong or ambiguous NETIO outlet")
        output = ports[0]
        require(type(output["State"]) is int and output["State"] in (0, 1)
                and output["Delay"] == OFF_MS, "unexpected NETIO state or short-off delay")
        return output["State"]

    require(outlet(request(config)) == 1, "NETIO outlet is not on")
    if action == "cycle":
        # Action 2 uses the preconfigured short-off delay. Never send
        # separate off and on commands that depend on controller survival.
        outlet(request(config, {"Outputs": [{"ID": port, "Action": 2}]}))
        time.sleep(0.5)
        require(outlet(request(config)) == 0, "NETIO power cut not confirmed")
        time.sleep(OFF_MS / 1000 + 1)
        require(outlet(request(config)) == 1, "NETIO restoration not confirmed")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=("check", "cycle"))
    parser.add_argument("machine")
    args = parser.parse_args()
    config = json.loads(Path(os.environ["DLISP_NETIO_CONFIG"]).read_text())
    control(config, args.action, args.machine)
    print(args.machine)


if __name__ == "__main__":
    main()
