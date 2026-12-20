"""On an isolated Windows runner, test a loopback node and a documentation-only /32."""

import os
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import chdir
from pathlib import Path


def probe_worker(*binary):
    # One slow handshake must not block measurements of the working node.
    with socket.socket() as slow:
        slow.bind(("127.0.0.1", 0))
        slow.listen()
        port = slow.getsockname()[1]
        Path("probes.toml").write_text(
            'probe_timeout_secs=2\n[[nodes]]\nname="fast"\naddress="127.0.0.1"\n'
            f'[[nodes]]\nname="slow"\naddress="127.0.0.1:{port}"\n'
        )
        with subprocess.Popen([*binary, "-c", "probes.toml", "probe-worker"],
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as proc:
            deadline = threading.Timer(12, proc.kill)
            deadline.start()
            try:
                proc.stdin.write("1 1\n2 0\n")
                proc.stdin.flush()
                seq, ms = proc.stdout.readline().split()
                assert seq == "2" and ms.isdecimal()
                proc.stdin.write("cancel 1\n3 1\n4 0\n")
                proc.stdin.flush()
                seq, ms = proc.stdout.readline().split()
                assert seq == "4" and ms.isdecimal()
                assert proc.stdout.readline().split() == ["3", "timeout"]
                proc.stdin.write("5 0\n")
                proc.stdin.flush()
                seq, ms = proc.stdout.readline().split()
                assert seq == "5" and ms.isdecimal()
                proc.stdin.close()
                assert proc.wait(3) == 0
            finally:
                deadline.cancel()
                if proc.poll() is None:
                    proc.kill()
    print("Reusable probe worker, concurrency, cancellation, timeout and EOF OK")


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
server = base / "szut-link-server.exe"
with tempfile.TemporaryDirectory() as tmp, chdir(tmp):
    os.environ.update(XDG_CONFIG_HOME=tmp, XDG_STATE_HOME=tmp)
    # A renamed GUI must still be able to run its own workers, without a sibling CLI.
    gui = shutil.copy2(base / "szut-link-gui.exe", Path(tmp) / "standalone gui.exe")
    result = subprocess.run([gui, "--worker", "check"], capture_output=True,
                            stdin=subprocess.DEVNULL, timeout=15, check=True)
    assert b"10.18.47.77" in result.stdout and b"10.18.47.67" in result.stdout
    assert Path("client.toml").read_text(encoding="utf-8").count("via = 'webvpn'") == 2
    Path("server.toml").write_text('listen="127.0.0.1:8898"')
    Path("config.toml").write_text(
        'routes=["192.0.2.111/32"]\n[[nodes]]\nname="test"\naddress="127.0.0.1"'
    )
    args = [exe, "-c", "config.toml"]
    proc = subprocess.Popen([server, "-c", "server.toml"])
    try:
        time.sleep(0.5)
        subprocess.run([*args, "probe"], check=True, timeout=15)
        probe_worker(exe)
        probe_worker(gui, "--worker")
        assert not Path("wintun.dll").exists()
        if "--probe-only" not in sys.argv:
            from websockets.sync.server import serve

            fixture = serve(reflect, "127.0.0.1", 0, compression=None)
            threading.Thread(target=fixture.serve_forever, daemon=True).start()
            port = fixture.socket.getsockname()[1]
            config = Path("config.toml")
            config.write_text(
                config.read_text().replace("127.0.0.1", f"127.0.0.1:{port}")
            )
            smoke = shutil.copy2(base / "szut-link-smoke.exe", Path(tmp) / "smoke.exe")
            child = subprocess.Popen([smoke, "--smoke", "--tun", "--wait-for-traffic"])
            try:
                for _ in range(80):
                    if child.poll() is not None:
                        raise RuntimeError("GUI stopped before traffic validation")
                    log = Path("szut-link/logs/current.log")
                    if log.exists() and b"Tunnel ready" in log.read_bytes():
                        break
                    time.sleep(0.2)
                else:
                    for path in (log, Path("szut-link/gui.log")):
                        if path.is_file():
                            print(path.read_text(encoding="utf-8", errors="replace")[-1500:])
                    raise RuntimeError("Wintun did not start")
                routes = subprocess.check_output(["route", "print", "-4"])
                assert b"192.0.2.111" in routes
                # Check the actual IPv4 MTU before exercising the fragmentation boundary.
                interfaces = subprocess.check_output(
                    ["netsh", "interface", "ipv4", "show", "subinterfaces"]
                )
                assert any(
                    row[:1] == [b"1400"] and row[-1:] == [b"szut0"]
                    for row in map(bytes.split, interfaces.splitlines())
                ), "Expected szut0 IPv4 MTU 1400"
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
