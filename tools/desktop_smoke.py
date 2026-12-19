"""Run under xvfb-run and unshare -Urn with a Release bin directory."""

import os
import runpy
import subprocess
import sys
import tempfile
import time
import tkinter as tk
from pathlib import Path


def wait_for(window, condition):
    start = time.monotonic()
    while not condition():
        window.update()
        if time.monotonic() - start > 8:
            raise TimeoutError("GUI transition timed out")
        time.sleep(0.03)


def test(bindir):
    subprocess.run(["ip", "link", "set", "lo", "up"], check=True)
    with tempfile.TemporaryDirectory() as folder:
        os.environ.update(XDG_CONFIG_HOME=folder, XDG_STATE_HOME=folder)
        gui = runpy.run_path(str(bindir / "szut-link-gui"))
        config = gui["CONFIG"]
        config.parent.mkdir(parents=True)
        config.write_text("nodes=[]\n")
        root = tk.Tk()
        app = gui["App"](root)
        assert app.action.instate(["disabled"])
        gui["append_node"]("local", "127.0.0.1", "direct")
        try:
            gui["append_node"]("local", "127.0.0.2", "direct")
        except ValueError:
            pass
        else:
            raise AssertionError("duplicate accepted")
        assert list(gui["read_nodes"]()) == ["local"]
        gui["change_node"]("local", ("renamed", "127.0.0.1", "direct"))
        assert list(gui["read_nodes"]()) == ["renamed"]
        gui["change_node"]("renamed", None)
        assert gui["read_nodes"]() == {}
        gui["append_node"]("local", "127.0.0.1", "direct")
        app.reload()
        assert app.name.get() == "local"
        with subprocess.Popen(
            [bindir / "szut-link-server", "-c", "/dev/null"]
        ) as server:
            try:
                time.sleep(0.3)
                app.measure.invoke()
                wait_for(root, lambda: not app.busy)
                assert "RTT" in app.metrics.get() and "ms" in app.metrics.get(), (
                    app.metrics.get()
                )
                app.action.invoke()
                wait_for(root, lambda: app.status.get() == "已连接")
                wait_for(
                    root,
                    lambda: (
                        "KiB/s" in app.metrics.get()
                        and "RTT -" not in app.metrics.get()
                    ),
                )
                assert Path(
                    "/sys/class/net/szut0"
                ).exists() or "szut0" in subprocess.check_output(
                    ["ip", "link"], text=True
                )
                app.action.invoke()
                wait_for(root, lambda: app.process is None)
                assert gui["STATE"].read_text() == "local"
                app.action.invoke()
                wait_for(root, lambda: app.status.get() == "已连接")
                proc = app.process
                app.close()
                root.mainloop()
                assert proc.wait(5) == 0
                assert "szut0" not in subprocess.check_output(["ip", "link"], text=True)
            finally:
                server.terminate()
        print(
            "GUI add, validation, connect, disconnect, reconnect, exit and cleanup OK"
        )


if __name__ == "__main__":
    test(Path(sys.argv[1]).resolve())
