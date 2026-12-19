#!/usr/bin/env python3
"""Run an offline Release soak in two private Linux network namespaces."""

import asyncio
import contextlib
import fcntl
import hashlib
import json
import os
import signal
import socket
import statistics
import subprocess as sp
import sys
import time
from datetime import datetime
from pathlib import Path

TARGET = "10.23.45.67"
STATE = Path("status.json")
STOP = False


def stop(*_):
    global STOP
    STOP = True


async def fixture():
    class Echo(asyncio.DatagramProtocol):
        def connection_made(self, transport):
            self.transport = transport

        def datagram_received(self, data, peer):
            self.transport.sendto(data, peer)

    async def echo(reader, writer):
        try:
            while data := await reader.read(65536):
                writer.write(data)
                await writer.drain()
        finally:
            writer.close()

    async def http(reader, writer):
        try:
            await reader.readuntil(b"\r\n\r\n")
            writer.write(
                b"HTTP/1.1 200 OK\r\nContent-Length: 65536\r\nConnection: close\r\n\r\n"
                + bytes(range(256)) * 256
            )
            await writer.drain()
        finally:
            writer.close()

    await asyncio.get_running_loop().create_datagram_endpoint(
        Echo, local_addr=(TARGET, 35001)
    )
    a = await asyncio.start_server(echo, TARGET, 35000)
    b = await asyncio.start_server(http, TARGET, 35002)
    await asyncio.gather(a.serve_forever(), b.serve_forever())


def check(*args):
    return sp.check_output(args, text=True, timeout=8).strip()


def stats(pid):
    data = Path(f"/proc/{pid}/stat").read_text().split()
    return int(data[23]) * os.sysconf("SC_PAGE_SIZE") // 1024, (
        int(data[13]) + int(data[14])
    ) / os.sysconf("SC_CLK_TCK")


@contextlib.contextmanager
def child(args, log):
    proc = sp.Popen(args, stdout=log, stderr=log)
    try:
        yield proc
    finally:
        if proc.poll() is None:
            proc.terminate()
            try:
                proc.wait(4)
            except sp.TimeoutExpired:
                proc.kill()
                proc.wait()


def page():
    with socket.create_connection((TARGET, 35002), timeout=4) as s:
        s.sendall(b"GET / HTTP/1.1\r\nHost: test\r\n\r\n")
        reply = s.makefile("rb").read()
        if reply.split(b"\r\n\r\n", 1)[-1] != bytes(range(256)) * 256:
            raise ValueError("HTTP mismatch")


def save(state, event):
    state.update(event=event, time=datetime.now().isoformat(timespec="seconds"))
    line = json.dumps(state)
    tmp = STATE.with_suffix(".tmp")
    tmp.write_text(line)
    tmp.replace(STATE)
    if event != "running" or state["seconds"] - state.get("recorded", -60) >= 60:
        state["recorded"] = state["seconds"]
        with Path("history.jsonl").open("a") as f:
            print(line, file=f, flush=True)


def session(state, stack, log):
    # Persist neither host routes nor the test sockets.
    check("ip", "link", "set", "lo", "up")
    peer = stack.enter_context(child(["unshare", "-n", "sleep", "infinity"], log))
    remote = ["nsenter", "-t", str(peer.pid), "-n"]
    time.sleep(0.15)
    check("ip", "link", "add", "cl0", "type", "veth", "peer", "name", "nd0")
    check("ip", "link", "set", "nd0", "netns", str(peer.pid))
    for pre, dev, addr in (([], "cl0", "192.0.2.1"), (remote, "nd0", "192.0.2.2")):
        check(*pre, "ip", "addr", "add", addr + "/24", "dev", dev)
        check(*pre, "ip", "link", "set", dev, "up")
    check(*remote, "ip", "link", "set", "lo", "up")
    check(*remote, "ip", "addr", "add", TARGET + "/32", "dev", "lo")
    Path("server.toml").write_text('listen="192.0.2.2:8898"\n')
    Path("client.toml").write_text(
        'routes=["10.23.45.67/32"]\n[[nodes]]\nname="soak"\naddress="192.0.2.2"\n'
    )
    server = stack.enter_context(
        child([*remote, "./szut-link-server", "-c", "server.toml"], log)
    )
    target = stack.enter_context(
        child([*remote, sys.executable, __file__, "fixture"], log)
    )
    time.sleep(0.4)
    client = stack.enter_context(child(["./szut-link", "-c", "client.toml"], log))
    time.sleep(0.6)
    if "szut0" not in check("ip", "route", "get", TARGET):
        raise RuntimeError("no TUN route")
    tcp = stack.enter_context(socket.create_connection((TARGET, 35000), timeout=3))
    stream = stack.enter_context(tcp.makefile("rb"))
    udp = stack.enter_context(socket.socket(type=socket.SOCK_DGRAM))
    udp.connect((TARGET, 35001))
    udp.settimeout(2)
    start = last = time.monotonic()
    base = state["seconds"]
    samples = []
    previous = [stats(p.pid)[1] for p in (client, server)]
    tick = 0
    state.update(sessions=state.get("sessions", 0) + 1, continuous=0)
    save(state, "connected")
    while not STOP and not Path("pause").exists():
        if any(p.poll() != None for p in (client, server, target)):
            raise RuntimeError("child exited")
        data = os.urandom(128)
        before = time.monotonic()
        udp.send(data)
        if udp.recv(256) != data:
            raise ValueError("UDP mismatch")
        samples.append((time.monotonic() - before) * 1000)
        state["udp"] += 1
        if tick % 5 == 0:
            tcp.sendall(data)
            if stream.read(len(data)) != data:
                raise ValueError("TCP mismatch")
            state["tcp"] += 1
        if tick % 150 == 0:
            page()
            state["http"] += 1
        now = time.monotonic()
        state["continuous"] = int(now - start)
        state["longest"] = max(state["longest"], state["continuous"])
        state["seconds"] = min(state["goal"], base + state["continuous"])
        if now - last >= 10 or tick == 0 or state["seconds"] >= state["goal"]:
            state["udp_p99_ms"] = round(
                statistics.quantiles(samples, n=100, method="inclusive")[98]
                if len(samples) > 1
                else samples[0],
                2,
            )
            state["max_udp_ms"] = max(
                state.get("max_udp_ms", 0), round(max(samples), 2)
            )
            samples.clear()
            for i, p in enumerate((client, server)):
                rss, cpu = stats(p.pid)
                name = ("client", "server")[i]
                state[name + "_rss_kib"] = rss
                state[name + "_peak_kib"] = max(state.get(name + "_peak_kib", 0), rss)
                state[name + "_cpu"] = round(
                    100 * (cpu - previous[i]) / max(0.1, now - last), 2
                )
                previous[i] = cpu
            last = now
            save(state, "running")
        if state["seconds"] >= state["goal"]:
            break
        tick += 1
        time.sleep(max(0, 0.2 - (time.monotonic() - before)))


def main():
    if os.stat("/proc/self/ns/net").st_ino == os.stat("/proc/1/ns/net").st_ino:
        raise RuntimeError("run in an isolated network namespace")
    os.umask(0o077)
    os.environ["XDG_STATE_HOME"] = str(Path.cwd() / "state")
    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    with open("lock", "w") as lock, open("service.log", "a") as log:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        stamp = hashlib.sha256()
        for file in ("szut-link", "szut-link-server"):
            stamp.update(Path(file).read_bytes())
        state = (
            json.loads(STATE.read_text())
            if STATE.exists()
            else {
                "goal": int(os.environ.get("SOAK_SECONDS", "86400")),
                "seconds": 0,
                "udp": 0,
                "tcp": 0,
                "http": 0,
                "longest": 0,
                "failures": 0,
                "build": stamp.hexdigest(),
            }
        )
        if state["build"] != stamp.hexdigest():
            raise RuntimeError("changed binaries, use a fresh directory")
        state.update(pid=os.getpid())
        while state["seconds"] < state["goal"] and not STOP:
            if Path("pause").exists():
                save(state, "paused")
                while Path("pause").exists() and not STOP:
                    time.sleep(1)
                continue
            try:
                save(state, "starting")
                with contextlib.ExitStack() as stack:
                    session(state, stack, log)
            except (OSError, ValueError, RuntimeError, sp.SubprocessError) as exc:
                state["failures"] += 1
                state["last_error"] = str(exc)[:160]
                save(state, "error")
                if state["failures"] >= 5:
                    raise
                time.sleep(3)
        save(state, "stopped" if STOP else "finished")


if __name__ == "__main__":
    if len(sys.argv) > 1 and sys.argv[1] == "fixture":
        asyncio.run(fixture())
    elif len(sys.argv) > 1 and sys.argv[1] == "isolated":
        main()
    else:
        os.execvp("unshare", ["unshare", "-Urn", sys.executable, __file__, "isolated"])
