"""On an isolated Windows runner, test a loopback node and a documentation-only /32."""

import os
import subprocess
import sys
import tempfile
import time
from contextlib import chdir
from pathlib import Path

base = Path("dist/windows").resolve()
exe = base / "szut-link.exe"
server = Path("target/release/szut-link-server.exe").resolve()
with tempfile.TemporaryDirectory() as tmp, chdir(tmp):
    os.environ.update(XDG_CONFIG_HOME=tmp, XDG_STATE_HOME=tmp)
    Path("server.toml").write_text('listen="127.0.0.1:8898"')
    Path("config.toml").write_text(
        'routes=["192.0.2.111/32"]\n[[nodes]]\nname="test"\naddress="127.0.0.1"'
    )
    args = [exe, "-c", "config.toml"]
    proc = subprocess.Popen([server, "-c", "server.toml"])
    try:
        time.sleep(0.5)
        subprocess.run([*args, "probe"], check=True, timeout=15)
        if "--probe-only" not in sys.argv:
            child = subprocess.Popen([*args, "--exit-on-eof"], stdin=subprocess.PIPE)
            try:
                for _ in range(35):
                    log = Path("szut-link/logs/current.log")
                    if log.exists() and "Tunnel ready" in log.read_text():
                        break
                    time.sleep(1)
                else:
                    raise RuntimeError("Wintun did not start")
                routes = subprocess.check_output(["route", "print", "-4"])
                assert b"192.0.2.111" in routes
                child.stdin.close()
                assert child.wait(10) == 0
                time.sleep(1)
                assert b"192.0.2.111" not in subprocess.check_output(
                    ["route", "print", "-4"]
                )
            finally:
                if child.poll() is None:
                    child.kill()
                child.wait()
    finally:
        proc.terminate()
        proc.wait()
