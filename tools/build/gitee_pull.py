"""Fetch and verify the six GitHub assets for Gitee Go's release step."""

from concurrent.futures import ThreadPoolExecutor
import hashlib
from http.client import IncompleteRead
import json
from pathlib import Path
import re
import sys
from time import sleep
import tomllib
from urllib.error import HTTPError
from urllib.request import Request, urlopen


REPO = "fsfgrafb/szut-link"
OUT = Path("dist/gitee")


def fetch(url, size=None, *, redirect=False):
    for attempt in range(3):
        try:
            req = Request(url, headers={"User-Agent": "SZUT-Link-release"})
            with urlopen(req, timeout=60) as response:
                if redirect:
                    return response.geturl()
                limit = size or 64 * 1024 * 1024
                data = response.read(limit + 1)
                if not data or len(data) > limit or (size and len(data) != size):
                    raise OSError(f"Size mismatch for {url}, expected {size} bytes, got {len(data)}")
                return data
        except (OSError, IncompleteRead) as error:
            if attempt == 2 or (isinstance(error, HTTPError) and error.code < 500
                                and error.code not in (404, 408)):
                raise
            print("Retrying", url, flush=True)
            sleep(2 ** (attempt + 1))


def release_info(tag, mirror):
    try:
        return json.loads(fetch(f"https://api.github.com/repos/{REPO}/releases/tags/{tag}"))
    except HTTPError as error:
        if error.code not in (403, 429):
            raise
    # Shared runners can exhaust the anonymous API quota. GitHub also publishes
    # a digest next to each download on its HTML release page.
    print("Using public GitHub release checksums", flush=True)
    base = f"https://github.com/{REPO}/releases"
    if fetch(f"{base}/latest", redirect=True) != f"{base}/tag/{tag}":
        raise ValueError(f"Expected the current stable GitHub release {tag}")
    page = fetch(f"{base}/expanded_assets/{tag}").decode()
    prefix = f' href="/{REPO}/releases/download/{tag}/'
    assets = []
    for entry in page.split(prefix)[1:]:
        name = entry.split('"', 1)[0]
        digest = re.search(r'>(sha256:[0-9a-f]{64})<', entry)
        if not digest:
            raise ValueError(f"Missing public checksum for {name}")
        assets.append(dict(name=name, digest=digest[1], size=None))
    body = "\n\n".join(f"[{item['name']}]({mirror}{item['name']})"
                       for item in assets if item["name"] != "release.sig")
    return dict(tag_name=tag, draft=False, prerelease=False, body=body, assets=assets)


def main(expected_version):
    version = tomllib.loads(Path("Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]
    if not re.fullmatch(r"\d+\.\d+\.\d+", version) or version != expected_version:
        raise ValueError("LINK_VERSION must match the stable Cargo.toml version")
    tag = f"v{version}"
    mirror = f"https://gitee.com/{REPO}/releases/download/{tag}/"
    release = release_info(tag, mirror)
    if release["tag_name"] != tag or release["draft"] or release["prerelease"]:
        raise ValueError(f"Expected a published GitHub release for {tag}")
    names = ["szut-link-gui.exe", "szut-link.exe", "szut-link-server.exe", "release.sig",
             f"szut-link_{version}_amd64.deb", f"szut-link-server_{version}_amd64.deb"]
    assets = {item["name"]: item for item in release["assets"]}
    if len(release["assets"]) != len(names) or set(assets) != set(names):
        raise ValueError(f"Unexpected GitHub assets for {tag}")
    source = f"https://github.com/{REPO}/releases/download/{tag}/"
    notes = release["body"].replace(source, mirror)
    if OUT.exists() and {p.name for p in OUT.iterdir()} - set(names) - {"notes.md"}:
        raise ValueError(f"Unexpected files in {OUT}, start with a clean release directory")

    def download(name):
        asset = assets[name]
        if ((asset["size"] is not None and asset["size"] <= 0)
                or not re.fullmatch(r"sha256:[a-f0-9]{64}", asset.get("digest") or "")):
            raise ValueError(f"Missing size or SHA-256 for {name}")
        data = fetch(source + name, asset["size"])
        if "sha256:" + hashlib.sha256(data).hexdigest() != asset["digest"]:
            raise ValueError(f"SHA-256 mismatch for {name}")
        print("Verified", name, len(data), flush=True)
        return name, data

    with ThreadPoolExecutor(max_workers=3) as pool:
        files = dict(pool.map(download, names))
    OUT.mkdir(parents=True, exist_ok=True)
    for name, data in files.items():
        (OUT / name).write_bytes(data)
    (OUT / "notes.md").write_text(notes, encoding="utf-8")


if __name__ == "__main__":
    main(sys.argv[1])
