#!/usr/bin/env python3
"""Send one controller notification. The caller bounds total execution time."""
from email.headerregistry import Address
from email.message import EmailMessage
import http.client
import json
import os
from pathlib import Path
import re
import smtplib
import ssl
import stat
import sys
from urllib.parse import urlsplit


def secret(path):
    if not Path(path).is_absolute():
        raise ValueError("expected an absolute path")
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as source:
        info = os.fstat(fd)
        if not (stat.S_ISREG(info.st_mode) and info.st_uid == os.geteuid()
                and not info.st_mode & 0o077 and info.st_size <= 4096):
            raise ValueError("expected a private credentials file")
        value = source.read(4097).decode().rstrip("\r\n")
        if not value or "\n" in value or "\r" in value:
            raise ValueError("expected one line")
        return value


def message(event):
    if event["event"] == "revalidation_due_soon":
        title = "dlisp 再検証期限のお知らせ"
        detail = f"期限　{event['deadline']}\n装置　{event['device']}"
    else:
        title = "dlisp 定期再検証失敗"
        detail = f"段階　{event['phase']}\nエラー　{event['error']}"
        if event["exit_code"] is not None:
            detail += f"\n終了コード　{event['exit_code']}"
    return title, (f"試験機　{event['machine']}\nボリューム　{event['volume']}\n{detail}\n"
                   f"記録時刻　{event['at']}\n実行 ID　{event['run'] or '未確定'}")


def slack(settings, title, body):
    url = urlsplit(secret(settings["webhook_file"]))
    if (url.scheme != "https" or url.netloc not in ("hooks.slack.com", "hooks.slack-gov.com")
            or not re.fullmatch(r"/services/[A-Za-z0-9_-]+/[A-Za-z0-9_-]+/[A-Za-z0-9_-]+", url.path)
            or url.query or url.fragment):
        raise ValueError("invalid Slack webhook")
    text = (title + "\n" + body).replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;")
    payload = json.dumps({"text": text, "mrkdwn": False, "unfurl_links": False, "unfurl_media": False})
    # Never follow redirects with the webhook or notification.
    conn = http.client.HTTPSConnection(url.hostname, timeout=5, context=ssl.create_default_context())
    try:
        conn.request("POST", url.path, payload, {"Content-Type": "application/json"})
        response = conn.getresponse()
        if response.status != 200 or response.read(32).strip() != b"ok":
            raise RuntimeError("Slack delivery rejected")
    finally:
        conn.close()


def email(settings, title, body):
    msg = EmailMessage()
    msg["Subject"] = title
    msg["From"] = Address(addr_spec=settings["from"])
    msg["To"] = Address(addr_spec=settings["to"])
    msg.set_content(body)
    port = settings.get("port", 465)
    if type(port) is not int or not 1 <= port <= 65535:
        raise ValueError("invalid SMTP port")
    user = settings.get("username")
    if not user and ("username" in settings or "password_file" in settings):
        raise ValueError("expected SMTP username")
    password = secret(settings["password_file"]) if user else None
    accepted = False
    try:
        with smtplib.SMTP_SSL(settings["host"], port, timeout=5, context=ssl.create_default_context()) as smtp:
            if user:
                smtp.login(user, password)
            smtp.send_message(msg)
            accepted = True
    except OSError:
        # QUIT can fail after the server accepted DATA. Retrying would
        # duplicate that message. Still propagate connection and DATA errors.
        if not accepted:
            raise


def main():
    channel, settings, event = json.load(sys.stdin)
    send = {"slack": slack, "email": email}[channel]
    send(settings, *message(event))


if __name__ == "__main__":
    try:
        main()
    except Exception:
        # Exception text can contain a webhook URL or an SMTP server response.
        sys.exit(1)
