"""Check portable configuration without creating routes or opening listeners."""

import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path


def check(binary, *args):
    return subprocess.check_output([binary, *args, "check"], cwd=work, text=True)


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
        assert marker not in check(binary)
        assert config.is_file()
        config.write_text(custom)
        assert marker in check(binary)
        assert config.read_text() == custom
        assert (work / filename).read_text() == custom
        print(name, "portable configuration OK")
