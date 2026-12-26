"""Exercise notification transports without sending external messages."""
import importlib.util
import io
import json
from pathlib import Path
import ssl
import tempfile
import unittest
from unittest.mock import patch


spec = importlib.util.spec_from_file_location(
    "notify", Path(__file__).resolve().parents[1] / "power-notify.py"
)
notify = importlib.util.module_from_spec(spec)
spec.loader.exec_module(notify)


class TransportTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.secret = Path(folder.name) / "private"
        self.secret.write_text("https://hooks.slack.com/services/example/test/token\n")
        self.secret.chmod(0o600)
        self.slack = {"webhook_file": str(self.secret)}
        self.email = {"host": "mail.example.org", "from": "lab@example.org", "to": "team@example.org"}
        self.event = dict(event="revalidation_due_soon", machine="machine", device="disk",
                          volume="<!channel>", run="run", deadline="2027-01-02T03:00:00Z", at="now")

    def send(self, channel, settings):
        payload = json.dumps([channel, settings, self.event])
        with patch.object(notify.sys, "stdin", io.StringIO(payload)):
            notify.main()

    @patch.object(notify.http.client, "HTTPSConnection")
    def test_slack_https_plain_text_and_no_redirects(self, connect):
        client = connect.return_value
        response = client.getresponse.return_value
        response.status = 200
        response.read.return_value = b"ok"
        self.send("slack", self.slack)
        self.assertEqual(connect.call_args.args, ("hooks.slack.com",))
        self.assertTrue(connect.call_args.kwargs["context"].check_hostname)
        method, path, body, headers = client.request.call_args.args
        self.assertEqual((method, path), ("POST", "/services/example/test/token"))
        self.assertEqual(headers["Content-Type"], "application/json")
        data = json.loads(body)
        self.assertIn(self.event["deadline"], data["text"])
        self.assertNotIn("<!channel>", data["text"])
        self.assertFalse(data["mrkdwn"])
        self.assertNotIn("token", data["text"])
        for status in (302, 429, 500):
            response.status = status
            with self.assertRaises(RuntimeError):
                self.send("slack", self.slack)
        self.assertEqual(client.request.call_count, 4)
        self.assertEqual(client.close.call_count, 4)

    @patch.object(notify.http.client, "HTTPSConnection")
    def test_reject_public_secret_wrong_host_and_scheme(self, connect):
        self.secret.chmod(0o644)
        with self.assertRaises(ValueError):
            self.send("slack", self.slack)
        self.secret.chmod(0o600)
        for url in ("http://hooks.slack.com", "https://hooks.slack.com.example.org"):
            self.secret.write_text(url + "/services/example/test/token")
            with self.assertRaises(ValueError):
                self.send("slack", self.slack)
        connect.assert_not_called()

    @patch.object(notify.smtplib, "SMTP_SSL")
    def test_email_verified_tls_and_authenticated_delivery(self, connect):
        self.secret.write_text("private-password\n")
        self.email.update(username="lab", password_file=str(self.secret))
        self.event.update(event="revalidation_failed", phase="write", error="TimeoutError", exit_code=5)
        self.send("email", self.email)
        self.assertEqual(connect.call_args.args, ("mail.example.org", 465))
        self.assertEqual(connect.call_args.kwargs["context"].verify_mode, ssl.CERT_REQUIRED)
        smtp = connect.return_value.__enter__.return_value
        smtp.login.assert_called_once_with("lab", "private-password")
        msg = smtp.send_message.call_args.args[0]
        self.assertIn("失敗", msg["Subject"])
        self.assertEqual(msg["To"], self.email["to"])
        self.assertIn("TimeoutError", msg.get_content())
        self.assertIn("write", msg.get_content())
        self.assertNotIn("private-password", str(msg))

    @patch.object(notify.smtplib, "SMTP_SSL")
    def test_no_mail_for_invalid_address_or_partial_credentials(self, connect):
        for options in (dict(to="a@example.org\nBcc: b@example.org"), dict(password_file="file")):
            with self.assertRaises(ValueError):
                self.send("email", dict(self.email, **options))
        connect.assert_not_called()

    @patch.object(notify.smtplib, "SMTP_SSL")
    def test_quit_error_does_not_reverse_delivery_or_hide_rejection(self, connect):
        session = connect.return_value
        client = session.__enter__.return_value
        session.__exit__.side_effect = notify.smtplib.SMTPResponseException(421, b"closing")
        self.send("email", self.email)
        client.send_message.assert_called_once()
        session.__exit__.side_effect = None
        client.send_message.side_effect = notify.smtplib.SMTPDataError(554, b"rejected")
        with self.assertRaises(notify.smtplib.SMTPDataError):
            self.send("email", self.email)
