"""Check portable configuration without creating routes or opening listeners."""

import os
import shutil
import socket
import subprocess
import sys
import tempfile
from pathlib import Path


def check(binary, *args):
    return subprocess.check_output([binary, *args, "check"], cwd=work, encoding="utf-8")


def supervised(binary, config):
    # Keep the write end open. Waiting for a Cookie line or checking the
    # terminal while a concurrent pipe read is outstanding would hang here.
    config.write_text("[[nodes]]\nname='fixture'\naddress='192.0.2.1'\nvia='webvpn'")
    state = work / "szut-link"
    state.mkdir(exist_ok=True)
    for expected in [b"EXPIRED", b"INVALID"]:
        if expected == b"INVALID":
            (state / "webvpn.cookie").write_bytes(b"invalid fixture")
        with subprocess.Popen([binary, "--exit-on-eof"], cwd=work,
                              stdin=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
            try:
                assert proc.wait(4) != 0
                assert expected in proc.stderr.read().splitlines()
            finally:
                if proc.poll() is None:
                    proc.kill()
    print("Supervised session failure with open input OK")


def probe_deadline(binary, config):
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        listener.listen()
        port = listener.getsockname()[1]
        config.write_text(f"probe_timeout_secs=1\n[[nodes]]\nname='fixture'\naddress='127.0.0.1:{port}'")
        result = subprocess.run([binary, "probe"], cwd=work, stdin=subprocess.DEVNULL,
                                capture_output=True, timeout=5)
        assert result.returncode != 0 and b"node probe timeout" in result.stderr
    print("Independent probe deadline OK")


with tempfile.TemporaryDirectory() as tmp:
    work = Path(tmp)
    folder = work / "portable app"
    folder.mkdir()
    os.environ.update(XDG_CONFIG_HOME=tmp, XDG_STATE_HOME=tmp)
    for name, filename, custom, marker in [
        ("szut-link", "client.toml", '[[nodes]]\nname="local"\naddress="127.0.0.1"', "local"),
        ("szut-link-server", "server.toml", 'listen="127.0.0.1:9898"', "9898"),
    ]:
        exe = name + (".exe" if os.name == "nt" else "")
        binary = shutil.copy2(Path(sys.argv[1]) / exe, folder / exe)
        config = folder / filename
        (work / filename).write_text(custom)
        assert marker in check(binary, "-c", filename)
        assert not config.exists()
        defaults = check(binary)
        assert marker not in defaults
        assert config.is_file()
        if name == "szut-link":
            assert [line.split() for line in defaults.splitlines()[1:]] == [
                ["*", "主节点", "10.18.47.77"],
                ["备用节点", "10.18.47.67"],
            ], defaults
            assert "* 备用节点 10.18.47.67" in check(binary, "--node", "备用节点")
            webvpn_nodes = config.read_text(encoding="utf-8").count("via = 'webvpn'")
            assert webvpn_nodes == (2 if os.name == "nt" else 0)
            supervised(binary, config)
            probe_deadline(binary, config)
        config.write_text(custom)
        assert marker in check(binary)
        assert config.read_text() == custom
        assert (work / filename).read_text() == custom
        print(name, "portable configuration OK")
