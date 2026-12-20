"""Publish GitHub's existing assets. Retrying an interrupted run fills only missing files."""

from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from time import sleep
from urllib.error import HTTPError
from urllib.request import urlopen


REPO = "fsfgrafb/szut-link"
API = f"https://gitee.com/api/v5/repos/{REPO}/releases"


def read(path):
    for attempt in range(4):
        try:
            with urlopen(API + path, timeout=15) as response:
                return json.load(response)
        except OSError as e:
            if attempt == 3 or isinstance(e, HTTPError) and e.code < 500:
                raise
            print("Retrying Gitee metadata", path, flush=True)
            sleep(2 ** attempt)


def publish(path, *, metadata=None, file=None):
    # Only send credentials in the request body, never in URLs or process arguments.
    token = os.environ["GITEE_TOKEN"]
    # At 10 KiB/s the GUI takes about 40 minutes. Reserve 5 minutes for verification.
    cmd = ["curl", "--fail", "--silent", "--show-error", "--http1.1",
           "--connect-timeout", "20", "--speed-limit", "1024", "--speed-time", "90",
           "--max-time", "3000" if file else "60", API + path]
    if file is not None:
        cmd += ["-H", "Expect:", "-F", "access_token=<-", "-F", f"file=@{file}",
                "-w", "%{stderr}HTTP %{response_code} uploaded %{size_upload} bytes in %{time_total}s\n"]
        payload = token
    else:
        cmd += ["--retry", "3", "-X", "PATCH" if path else "POST", "--json", "@-"]
        payload = json.dumps(dict(metadata, access_token=token))
    return json.loads(subprocess.check_output(cmd, input=payload.encode()))


def mirror(folder):
    release = json.loads((folder / "release.json").read_bytes())
    tag = release["tag_name"]
    if not re.fullmatch(r"v\d+\.\d+\.\d+", tag) or release["prerelease"] or release["draft"]:
        raise ValueError("Expected a stable release")
    version = tag[1:]
    names = ["szut-link-gui.exe", "release.sig", "szut-link.exe", "szut-link-server.exe",
             f"szut-link_{version}_amd64.deb", f"szut-link-server_{version}_amd64.deb"]
    expected = {a["name"]: a["digest"] for a in release["assets"]}
    files = {name: folder / "assets" / name for name in names}
    for name, file in files.items():
        if "sha256:" + hashlib.sha256(file.read_bytes()).hexdigest() != expected[name]:
            raise ValueError(f"Unexpected GitHub digest for {name}")

    body = release["body"].replace(f"https://github.com/{REPO}/releases/download/",
                                   f"https://gitee.com/{REPO}/releases/download/")
    fields = dict(tag_name=tag, name=release["name"], body=body)
    try:
        current = read(f"/tags/{tag}")
    except HTTPError as error:
        if error.code != 404:
            raise
        current = None
    # A pushed tag without a release can also return HTTP 200 with JSON null.
    if current is None:
        current = publish("", metadata=dict(fields, prerelease=True, target_commitish="main"))
    path = f"/{int(current['id'])}"
    attachments = path + "/attach_files"
    existing = {a["name"] for a in read(attachments) or []}

    def sync(name):
        for attempt in range(3):
            if name in existing:
                break
            try:
                print("Uploading", name, flush=True)
                publish(attachments, file=files[name])
                break
            except subprocess.CalledProcessError as err:
                if attempt == 2 or (attempt and err.returncode == 28):
                    raise
                # The server may have accepted a file before our connection timed out.
                sleep(5)
                if any(a["name"] == name for a in read(attachments) or []):
                    break
        # Check public downloads too, including assets left by a previous run.
        url = f"https://gitee.com/{REPO}/releases/download/{tag}/{name}"
        for attempt in range(3):
            try:
                with urlopen(url, timeout=90) as response:
                    digest = hashlib.file_digest(response, "sha256").hexdigest()
                break
            except OSError:
                if attempt == 2:
                    raise
                sleep(5)
        if "sha256:" + digest != expected[name]:
            raise ValueError(f"Gitee attachment differs from GitHub: {name}")
        print("Verified", name, flush=True)

    with ThreadPoolExecutor(max_workers=2) as pool:
        list(pool.map(sync, names))
    if current.get("prerelease") or current["body"] != body:
        publish(path, metadata=dict(fields, prerelease=False))
    if read("/latest")["tag_name"] != tag:
        raise RuntimeError("Gitee has not exposed the latest version yet")
    print(f"Published https://gitee.com/{REPO}/releases/tag/{tag}")


if __name__ == "__main__":
    mirror(Path(sys.argv[1]))
