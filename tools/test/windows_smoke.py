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
            probe = frame[0] == 2 and frame[5:] == b"127.0.0.1:9"
            assert probe or frame[5:] == b"192.0.2.111:35000"
            ws.send(bytes([6]) + frame[1:5])
        elif frame[0] in (3, 4):
            ws.send(frame)


def exercise():
    target = ("192.0.2.111", 35000)
    with socket.socket(type=socket.SOCK_DGRAM) as udp:
        udp.settimeout(1)
        for size in [256, 1372, 1373, 1472, 4096]:
            payload = os.urandom(size)
            for _ in range(3):
                try:
                    udp.sendto(payload, target)
                    data, peer = udp.recvfrom(8192)
                    if peer == target and data == payload:
                        break
                except (TimeoutError, ConnectionResetError):
                    continue
            else:
                raise TimeoutError(f"no Wintun UDP reply for {size} bytes")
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
            from websockets.sync.server import serve

            fixture = serve(reflect, "127.0.0.1", 0, compression=None)
            threading.Thread(target=fixture.serve_forever, daemon=True).start()
            port = fixture.socket.getsockname()[1]
            config = Path("config.toml")
            config.write_text(
                config.read_text().replace("127.0.0.1", f"127.0.0.1:{port}")
            )
            child = subprocess.Popen(
                [base / "szut-link-gui.exe", "--smoke", "--tun", "--wait-for-traffic"]
            )
            try:
                for _ in range(80):
                    if child.poll() is not None:
                        raise RuntimeError("GUI stopped before traffic validation")
                    log = Path("szut-link/logs/current.log")
                    if log.exists() and b"Tunnel ready" in log.read_bytes():
                        break
                    time.sleep(0.2)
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
                Path("smoke-ok").touch()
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
