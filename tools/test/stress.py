"""Reproducible, bounded concurrency ramp against a local echo fixture."""
import argparse
import asyncio
import json
import math
import time

from websockets.asyncio.client import connect


async def stage(count, rounds, port):
    ready = asyncio.Barrier(count)
    rtt = []
    errors = []

    async def peer():
        try:
            async with connect(f"ws://127.0.0.1:{port}", proxy=None,
                               open_timeout=10, close_timeout=1, compression=None) as ws:
                await asyncio.wait_for(ready.wait(), 15)
                for _ in range(rounds):
                    start = time.perf_counter()
                    await ws.send(b"szut-link-test")
                    if await asyncio.wait_for(ws.recv(), 5) != b"szut-link-test":
                        raise ValueError("bad echo")
                    rtt.append((time.perf_counter() - start) * 1000)
        except Exception as exc:
            errors.append(type(exc).__name__)
            await ready.abort()

    begin = time.monotonic()
    await asyncio.gather(*(peer() for _ in range(count)))
    rtt.sort()
    print(json.dumps(dict(clients=count, errors=len(errors), first_error=next(iter(errors), None),
                          samples=len(rtt), elapsed=time.monotonic() - begin,
                          p99_ms=rtt[math.ceil(len(rtt) * .99) - 1] if rtt else None,
                          worst_ms=max(rtt, default=None))), flush=True)
    return not errors


async def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--levels", type=int, nargs="+", default=[1, 16, 64, 128, 256])
    parser.add_argument("--rounds", type=int, default=50)
    parser.add_argument("--port", type=int, default=8898)
    args = parser.parse_args()
    if min(args.levels) < 1 or args.rounds < 1:
        parser.error("positive levels and rounds required")
    for n in args.levels:
        if not await stage(n, args.rounds, args.port):
            raise SystemExit(1)


if __name__ == "__main__":
    asyncio.run(main())
