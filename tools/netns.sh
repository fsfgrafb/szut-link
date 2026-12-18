#!/bin/bash
set -euo pipefail
if [[ ${1-} != inside ]]; then
  if [[ $EUID == 0 ]]; then exec unshare -n bash "$0" inside; fi
  exec unshare -Urn bash "$0" inside
fi
export XDG_STATE_HOME=$(mktemp -d)
export XDG_CONFIG_HOME=$XDG_STATE_HOME
trap 'jobs -pr | xargs -r kill 2>/dev/null || true' EXIT
ip link set lo up
unshare -n sleep 60 &
peer=$!
sleep 0.1
remote=(nsenter -t "$peer" -n)
ip link add client0 type veth peer name node0
ip link set node0 netns "$peer"
ip addr add 192.0.2.1/24 dev client0
ip link set client0 up
"${remote[@]}" ip link set lo up
"${remote[@]}" ip link set node0 up
"${remote[@]}" ip addr add 192.0.2.2/24 dev node0
"${remote[@]}" ip addr add 10.23.45.67/32 dev lo
"${remote[@]}" ./szut-link-server &
server=$!
"${remote[@]}" python3 -u - <<'PY' &
import asyncio
class Echo(asyncio.DatagramProtocol):
    def connection_made(self,t):self.t=t
    def datagram_received(self,b,addr):
        with self.t.get_extra_info("socket").dup() as sock:
            sock.sendto(str(addr[1]).encode() if b==b'port?' else b,addr)
async def tcp(r,w):
    while data:=await r.read(65536):
        w.write(data)
        await w.drain()
    w.write(b'EOF')
    await w.drain()
    w.close()
async def flood(reader,writer):
    try:
        block=b'x'*32768
        while True:
            writer.write(block)
            await writer.drain()
    except ConnectionError:
        pass
    finally:
        writer.close()
async def main():
    await asyncio.get_running_loop().create_datagram_endpoint(Echo,local_addr=('10.23.45.67',35001))
    server=await asyncio.start_server(tcp,'10.23.45.67',35000)
    bulk=await asyncio.start_server(flood,'10.23.45.67',35002)
    await asyncio.gather(server.serve_forever(),bulk.serve_forever())
asyncio.run(main())
PY
cat > "$XDG_STATE_HOME/test.toml" <<TOML
routes=['10.0.0.0/8']
exclude=['10.8.0.0/16']
ping_interval_secs=1
pong_timeout_secs=2
[[nodes]]
name='test'
address='192.0.2.2'
TOML
sleep .3
args=(-c "$XDG_STATE_HOME/test.toml")
if [[ ${SZUT_MODE:-single} == split ]]; then
  args+=(--low-latency)
  ./szut-link "${args[@]}" check | grep 'low latency / Split / 16 KiB'
fi
./szut-link "${args[@]}" probe
./szut-link "${args[@]}" &
client=$!
sleep .5
ip route get 10.23.45.67 | grep szut0
if ip route get 10.8.0.1 2>/dev/null; then exit 1; fi
python3 -u - <<'PY'
import socket,os,concurrent.futures
socket.setdefaulttimeout(5)
ip='10.23.45.67'
with socket.socket(type=socket.SOCK_DGRAM) as s:
    for n in [0,1,128,1300]:
        data=os.urandom(n)
        s.sendto(data,(ip,35001))
        assert s.recvfrom(2048)==(data,(ip,35001))
print("UDP OK")
def transfer(n):
    with socket.create_connection((ip,35000)) as s:
        data=os.urandom(n)
        s.sendall(data)
        s.shutdown(socket.SHUT_WR)
        reply=s.makefile('rb').read()
        assert reply==data+b'EOF',(len(reply),n)
transfer(123)
print("TCP half-close OK")
with concurrent.futures.ThreadPoolExecutor(8) as pool:
    list(pool.map(transfer,[65536]*8))
print("8 concurrent TCP OK")
transfer(1024*1024)
print("1 MiB OK")
PY
if [[ ${SZUT_MODE:-single} == split ]]; then
python3 -u - <<'PY'
import socket, subprocess, time, re
target="10.23.45.67"
# Only sockets in this temporary client namespace participate.
stats=subprocess.check_output(["ss","-HntioO","state","established","dst","192.0.2.2:8898"],text=True)
ports={}
for line in stats.splitlines():
    port=int(re.search(r"192\.0\.2\.1:(\d+)",line)[1])
    ports[port]=int(re.search(r"bytes_sent:(\d+)",line)[1])
assert len(ports)==2, stats
udp,tcp=sorted(ports,key=ports.get)
assert ports[tcp]>1_000_000 and ports[udp]<100_000,ports
# Backpressure from four readers must not prevent UDP echo or another TCP flow.
from contextlib import ExitStack
with ExitStack() as stack:
    blocked=[]
    for _ in range(4):
        sock=stack.enter_context(socket.socket())
        sock.setsockopt(socket.SOL_SOCKET,socket.SO_RCVBUF,4096)
        sock.settimeout(2)
        sock.connect((target,35002))
        assert sock.recv(1)==b'x'
        blocked.append(sock)
    game=stack.enter_context(socket.socket(type=socket.SOCK_DGRAM))
    game.settimeout(2)
    game.connect((target,35001))
    for i in range(50):
        data=i.to_bytes(4,'big')
        game.send(data)
        assert game.recv(64)==data
        time.sleep(.01)
    with socket.create_connection((target,35000),timeout=2) as probe:
        probe.sendall(b'ok')
        assert probe.recv(2,socket.MSG_WAITALL)==b'ok'
print("4 stalled readers: UDP and independent TCP OK")
def drop(port):
    subprocess.run(["ss","-Knt","dst","192.0.2.2:8898","sport","=",str(port)],check=True)
def check(stream):
    stream.sendall(b'x')
    assert stream.recv(1)==b'x'
with socket.create_connection((target,35000),timeout=2) as stream:
    check(stream)
    drop(udp)
    for _ in range(30):
        check(stream)
        time.sleep(.08)
print("TCP stream survived UDP failure")
with socket.socket(type=socket.SOCK_DGRAM) as game:
    game.settimeout(1)
    game.connect((target,35001))
    def source():
        game.send(b'port?')
        return game.recv(32)
    original=source()
    drop(tcp)
    for _ in range(30):
        assert source()==original
        time.sleep(.08)
with socket.create_connection((target,35000),timeout=2) as stream:
    check(stream)
print("UDP mapping survived TCP failure, both lanes recovered")
PY
grep -q 'UDP reconnected' "$XDG_STATE_HOME/szut-link/logs/current.log"
grep -q 'TCP reconnected' "$XDG_STATE_HOME/szut-link/logs/current.log"
fi
sleep 3
kill -TERM "$server"
wait "$server" || true
sleep .4
if ip link show szut0 2>/dev/null; then exit 1; fi
"${remote[@]}" ./szut-link-server &
sleep 2
ip route get 10.23.45.67 | grep szut0
python3 - <<'PY'
import socket
with socket.create_connection(("10.23.45.67",35000),timeout=3) as sock:
    sock.sendall(b"again")
    sock.shutdown(socket.SHUT_WR)
    assert sock.makefile("rb").read()==b"againEOF"
PY
echo "Reconnect OK"
ip link show szut0 >/dev/null
kill -TERM "$client"
wait "$client"
if ip link show szut0 2>/dev/null; then exit 1; fi
test "$(cat "$XDG_STATE_HOME/szut-link/last-node")" = test
test -s "$XDG_STATE_HOME/szut-link/logs/current.log"
test -s "$XDG_STATE_HOME/szut-link-server/logs/current.log"
echo "TUN cleanup and state OK"

./szut-link -c "$XDG_STATE_HOME/test.toml" check | grep 'standard / Single / 64 KiB'
python3 - <<'PY'
import subprocess,os
with subprocess.Popen(["./szut-link","-c",os.environ["XDG_STATE_HOME"]+"/test.toml","--exit-on-eof"], stdin=subprocess.PIPE,stderr=subprocess.PIPE,text=True) as proc:
    try:
        assert any("Tunnel ready" in line for line in proc.stderr)
        proc.stdin.close()
        assert proc.wait(5)==0
    finally:
        if proc.poll() is None:proc.kill()
PY
if ip link show szut0 2>/dev/null; then exit 1; fi
echo "Supervisor shutdown and default mode OK"
