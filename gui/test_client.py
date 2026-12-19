"""Desktop tests use a temporary config, mocked CLI and hidden Tk window."""

import io
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import client


class Desktop(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.config = Path(tmp.name) / "client.toml"
        self.state = Path(tmp.name) / "last-node"
        self.enterContext(patch.object(client, "CONFIG", self.config))
        self.enterContext(patch.object(client, "STATE", self.state))
        self.check = self.enterContext(patch.object(client.subprocess, "run"))
        self.check.return_value.returncode = 0
        self.config.write_text("nodes = []\n", encoding="utf8")

    def test_append_preserves_config_and_checks_first(self):
        self.config.write_text("ping_interval_secs=60\nnodes = []\n", encoding="utf8")
        client.append_node('A "1"', "10.0.0.1", "direct")
        self.assertIn('A "1"', client.read_nodes())
        before = self.config.read_bytes()
        self.assertIn(b"ping_interval_secs=60", before)
        self.check.return_value.returncode = 1
        self.check.return_value.stderr = "bad address"
        with self.assertRaises(ValueError):
            client.append_node("test", "bad", "direct")
        self.assertEqual(self.config.read_bytes(), before)

    def test_preserve_and_conflict(self):
        client.append_node("first", "10.0.0.1", "direct")
        client.append_node("second", "10.0.0.2", "direct")
        old = client.read_nodes()
        client.change_node("first", ("renamed", "10.0.0.3", "webvpn"), old)
        with self.assertRaises(ValueError):
            client.change_node("first", None, old)
        self.assertEqual(list(client.read_nodes()), ["renamed", "second"])
        client.change_node("second", None)
        client.change_node("renamed", None)
        self.assertEqual(client.read_nodes(), {})

    def test_window(self):
        window = client.tk.Tk()
        window.withdraw()
        self.addCleanup(window.destroy)
        app = client.App(window)
        self.assertTrue(app.action.instate(["disabled"]))
        client.append_node("first", "10.0.0.1", "direct")
        client.append_node("second", "10.0.0.2", "webvpn")
        self.state.write_text("second", encoding="utf8")
        app.reload()
        self.assertEqual(app.name.get(), "second")
        self.state.write_text("deleted", encoding="utf8")
        app.reload()
        self.assertEqual(app.name.get(), "first")
        with (
            patch.object(client, "elevated", side_effect=lambda *args: list(args)),
            patch.object(client.subprocess, "Popen") as start,
        ):
            proc = start.return_value
            proc.stdin = io.StringIO()
            proc.stdout = ["Tunnel ready\n"]
            proc.wait.return_value = 0
            app.switch()
            self.assertNotIn("--low-latency", start.call_args.args[0])
            self.assertIn("--exit-on-eof", start.call_args.args[0])
            self.assertTrue(app.pick.instate(["disabled"]))
            app.switch()
            self.assertTrue(proc.stdin.closed)
            window.after(300, window.quit)
            window.mainloop()
            self.assertIsNone(app.process)
            self.assertEqual(self.state.read_text(encoding="utf8"), "first")
        self.assertNotIn("low_latency", self.config.read_text(encoding="utf8"))


if __name__ == "__main__":
    unittest.main()
