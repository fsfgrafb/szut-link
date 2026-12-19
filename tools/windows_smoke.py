"""On an isolated Windows runner, test a loopback node and a documentation-only /32."""

import os
import socket
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import chdir
from pathlib import Path


def reflect(ws):
    # Terminate flows here: dialing the test /32 on this host would loop into Wintun.
    hello = ws.recv(timeout=5)
    assert hello == b"SZUT-LINK/1:64"
    ws.send(hello)
    for frame in ws:
        if frame[0] in (1, 2):
            assert frame[5:] == b"192.0.2.111:35000"
            ws.send(bytes([6]) + frame[1:5])
        elif frame[0] in (3, 4):
            ws.send(frame)


def exercise():
    target = ("192.0.2.111", 35000)
    payload = os.urandom(256)
    with socket.socket(type=socket.SOCK_DGRAM) as udp:
        udp.settimeout(1)
        for _ in range(6):
            try:
                udp.sendto(payload, target)
                data, peer = udp.recvfrom(512)
                assert peer == target and data == payload
                break
            except (TimeoutError, ConnectionResetError):
                continue
        else:
            raise TimeoutError("no Wintun UDP reply")
    with socket.create_connection(target, timeout=5) as tcp:
        tcp.sendall(payload)
        assert tcp.makefile("rb").read(len(payload)) == payload
    print("Windows Wintun UDP and TCP OK")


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
            subprocess.run(
                [base / "szut-link-gui.exe", "--smoke", "--tun"],
                env={**os.environ, "XDG_STATE_HOME": str(Path(tmp) / "gui-state")},
                check=True,
                timeout=40,
            )
            from websockets.sync.server import serve

            fixture = serve(reflect, "127.0.0.1", 0, compression=None)
            threading.Thread(target=fixture.serve_forever, daemon=True).start()
            port = fixture.socket.getsockname()[1]
            config = Path("config.toml")
            config.write_text(
                config.read_text().replace("127.0.0.1", f"127.0.0.1:{port}")
            )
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
                try:
                    exercise()
                except OSError:
                    subprocess.run(
                        ["netsh", "interface", "ipv4", "show", "addresses", "szut0"],
                        check=False,
                    )
                    print(
                        [line for line in routes.splitlines() if b"192.0.2.111" in line]
                    )
                    raise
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
                fixture.shutdown()
    finally:
        proc.terminate()
        proc.wait()
