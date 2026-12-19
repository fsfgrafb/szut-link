"""Measure UDP RTT through the test /32 with a dedicated echo fixture."""

import json
import math
import os
import socket
import time


def measure(sock, count=3000):
    samples = []
    start = time.perf_counter()
    for i in range(count):
        packet = i.to_bytes(4, "big") + os.urandom(124)
        sent = time.perf_counter()
        sock.send(packet)
        try:
            while True:
                remaining = sent + 0.25 - time.perf_counter()
                if remaining <= 0:
                    break
                sock.settimeout(remaining)
                if sock.recv(1024) == packet:
                    samples.append((time.perf_counter() - sent) * 1000)
                    break
        except TimeoutError:
            pass
        if i + 1 == min(count, 5) and not samples:
            raise TimeoutError("No UDP echoes. Check the test route and fixture.")
        time.sleep(max(0, sent + 0.02 - time.perf_counter()))

    samples.sort()
    return {
        "received": len(samples),
        "failed": count - len(samples),
        "elapsed_s": round(time.perf_counter() - start, 2),
        **{
            f"p{p}_ms": round(samples[math.ceil(len(samples) * p / 100) - 1], 2)
            for p in (50, 95, 99, 100)
        },
    }


if __name__ == "__main__":
    with socket.socket(type=socket.SOCK_DGRAM) as udp:
        udp.connect(("192.0.2.111", 35001))
        report = measure(udp)
        print(json.dumps(report))
        raise SystemExit(int(bool(report["failed"])))
