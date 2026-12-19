import asyncio, os, time
from websockets.asyncio.server import serve

async def echo(ws):
    start = time.monotonic()
    print('open',ws.id,flush=True)
    try:
        async for data in ws:
            if data == b'szut-link-test':
                await ws.send(data)
            else:
                await ws.close()
    finally:
        print('close',ws.id,round(time.monotonic()-start,2),ws.close_code,flush=True)

async def main():
    async with serve(echo,'0.0.0.0',int(os.environ.get('SZUT_TEST_PORT','8898')),ping_interval=None,compression=None,max_size=128):
        await asyncio.sleep(int(os.environ.get("SZUT_TEST_SECONDS", "3600")))
asyncio.run(main())
