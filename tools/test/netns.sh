#!/bin/bash
set -euo pipefail
if [[ ${1-} != inside ]]; then
  if [[ $EUID == 0 ]]; then exec unshare -n bash "$0" inside; fi
  exec unshare -Urn bash "$0" inside
fi
test "$(ip -o link show | wc -l)" = 1 && ip link show lo >/dev/null || exit 1
export XDG_STATE_HOME=$(mktemp -d)
export XDG_CONFIG_HOME=$XDG_STATE_HOME
trap 'jobs -pr | xargs -r kill 2>/dev/null || true' EXIT
ip link set lo up
sh -c 'echo 0 0 > /proc/sys/net/ipv4/ping_group_range'
unshare -n sleep 60 &
peer=$!
sleep 0.1
remote=(nsenter -t "$peer" -n)
ip link add client0 type veth peer name node0
ip link set node0 netns "$peer"
ip addr add 192.0.2.1/24 dev client0
ip link set client0 up
"${remote[@]}" ip link set lo up
"${remote[@]}" sh -c 'echo 0 0 > /proc/sys/net/ipv4/ping_group_range'
"${remote[@]}" ip link set node0 up
"${remote[@]}" ip addr add 192.0.2.2/24 dev node0
"${remote[@]}" ip addr add 10.23.45.67/32 dev lo
"${remote[@]}" ./szut-link-server -c /dev/null &
server=$!
"${remote[@]}" python3 -u - <<'PY' &
import asyncio, os
from pathlib import Path
class Echo(asyncio.DatagramProtocol):
    def connection_made(self,t):self.t=t
    def datagram_received(self,b,addr):
        with self.t.get_extra_info("socket").dup() as sock:
            sock.sendto(b,addr)
async def tcp(r,w):
    while data:=await r.read(65536):
        w.write(data)
        await w.drain()
    w.write(b'EOF')
    await w.drain()
    w.close()
async def remote_fin(r,w):
    # Receive the upload while the application still keeps its write half open.
    w.write(b"ready")
    w.write_eof()
    try:
        token = await asyncio.wait_for(r.readexactly(32), 4)
        Path(os.environ['XDG_STATE_HOME'], 'after-fin').write_bytes(token)
    finally:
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
    reverse=await asyncio.start_server(remote_fin,'10.23.45.67',35003)
    await asyncio.gather(server.serve_forever(),bulk.serve_forever(),reverse.serve_forever())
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
./szut-link "${args[@]}" probe
./szut-link "${args[@]}" &
client=$!
sleep .5
ip route get 10.23.45.67 | grep szut0
cat > "$XDG_STATE_HOME/candidate.toml" <<TOML
[[nodes]]
name='direct'
address='10.23.45.67'
TOML
if ./szut-link -c "$XDG_STATE_HOME/candidate.toml" probe 2>"$XDG_STATE_HOME/probe.log"; then exit 1; fi
grep -q 'direct probe would use active tunnel' "$XDG_STATE_HOME/probe.log"
echo "Direct node probe cannot ride the active tunnel OK"
if ip route get 10.8.0.1 2>/dev/null; then exit 1; fi
ip route add 10.23.44.0/24 dev client0
sleep .8
ip route get 10.23.44.1 | grep client0
ip route del 10.23.44.0/24 dev client0
sleep .8
ip route get 10.23.44.1 | grep szut0
echo "Route recalculation OK"
python3 -u - <<'PY'
import socket,struct
socket.setdefaulttimeout(3)
with socket.socket(socket.AF_INET,socket.SOCK_DGRAM,socket.IPPROTO_ICMP) as s:
    s.sendto(struct.pack("!BBHHH",8,0,0,0,27)+b"hello",("10.23.45.67",0))
    data,peer=s.recvfrom(2048)
    assert peer[0]=="10.23.45.67" and data[0]==0 and data[6:]==b"\x00\x1bhello"
    print("ICMP OK")
PY
# Independent namespaces let both clients allocate flow 1 to the same target.
unshare -n sleep 45 &
other=$!
sleep .1
second=(nsenter -t "$other" -n)
ip link add client1 type veth peer name node1
ip link set node1 netns "$peer"
ip link set client1 netns "$other"
"${remote[@]}" ip addr add 192.0.2.6/30 dev node1
"${remote[@]}" ip link set node1 up
"${second[@]}" ip link set lo up
"${second[@]}" ip addr add 192.0.2.5/30 dev client1
"${second[@]}" ip link set client1 up
sed s/192.0.2.2/192.0.2.6/ "$XDG_STATE_HOME/test.toml" > "$XDG_STATE_HOME/other.toml"
XDG_STATE_HOME="$XDG_STATE_HOME/other" "${second[@]}" ./szut-link -c "$XDG_STATE_HOME/other.toml" &
other_client=$!
sleep .6
cat > "$XDG_STATE_HOME/peer.py" <<'PY'
import os,socket
socket.setdefaulttimeout(4)
host="10.23.45.67"
with socket.create_connection((host,35000)) as tcp,socket.socket(type=socket.SOCK_DGRAM) as udp:
    udp.connect((host,35001))
    for i in range(50):
        token=os.urandom(96)
        tcp.sendall(token)
        udp.send(token)
        assert tcp.recv(len(token),socket.MSG_WAITALL)==token
        assert udp.recv(256)==token
PY
"${second[@]}" python3 "$XDG_STATE_HOME/peer.py" &
other_test=$!
python3 "$XDG_STATE_HOME/peer.py"
wait "$other_test"
kill -KILL "$other_client"
wait "$other_client" || true
sleep .2
if "${second[@]}" ip link show szut0 2>/dev/null; then exit 1; fi
python3 "$XDG_STATE_HOME/peer.py"
echo "Multi-client flow isolation and forced exit OK"
python3 -u - <<'PY'
import socket,os,concurrent.futures,time
from pathlib import Path
socket.setdefaulttimeout(5)
ip='10.23.45.67'
with socket.socket(type=socket.SOCK_DGRAM) as s:
    # Linux IP_MTU_DISCOVER = IP_PMTUDISC_DONT for the fragmentation cases.
    s.setsockopt(socket.IPPROTO_IP,getattr(socket,"IP_MTU_DISCOVER",10),0)
    for n in [0,1,128,1300,1372,1373,1472,4096,32768]:
        data=os.urandom(n)
        s.sendto(data,(ip,35001))
        assert s.recvfrom(65535)==(data,(ip,35001))
    for _ in range(10):
        packets = {os.urandom(128) for _ in range(16)}
        for data in packets:
            s.sendto(data,(ip,35001))
        assert {s.recv(256) for _ in packets} == packets
print("UDP fragmentation and short bursts OK")
with socket.create_connection((ip,35003)) as s:
    assert s.makefile('rb').read() == b"ready"
    token = os.urandom(32)
    s.sendall(token)
    receipt = Path(os.environ['XDG_STATE_HOME'], 'after-fin')
    for _ in range(150):
        if receipt.exists() and receipt.read_bytes() == token:
            break
        time.sleep(.02)
    else:
        raise RuntimeError("reverse TCP after FIN did not reach the target")
print("TCP remote half-close OK")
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
python3 -u - <<'PY'
import socket, time
target="10.23.45.67"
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
PY
sleep 3
kill -TERM "$server"
wait "$server" || true
sleep .4
if ip link show szut0 2>/dev/null; then exit 1; fi
"${remote[@]}" ./szut-link-server -c /dev/null &
restarted=$!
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

./szut-link -c "$XDG_STATE_HOME/test.toml" check | grep 'Single / 64 KiB'
NODE_PID="$restarted" python3 - <<'PY'
import os,signal,subprocess,time
from pathlib import Path
root = Path(os.environ["XDG_STATE_HOME"])
state = root/"szut-link"/"last-node"
cfg = root/"watchdog.toml"
# The peer goes silent well before WebSocket Ping is due. Only the
# application-level watchdog can trigger this reconnect in the allotted time.
cfg.write_text("probe_interval_secs=1\nprobe_timeout_secs=1\nprobe_misses=2\n"
               "routes=['10.23.45.67/32']\n[[nodes]]\nname='A'\naddress='192.0.2.2'\n")
server = int(os.environ["NODE_PID"])
log = root/"watchdog.log"
def wait_for(text,count=1):
    deadline = time.monotonic()+9
    while time.monotonic()<deadline:
        if log.read_text().count(text)>=count:
            return
        time.sleep(.05)
    raise RuntimeError(log.read_text())
with log.open("w") as stream, subprocess.Popen(["./szut-link","-c",cfg,"--exit-on-eof"], stdin=subprocess.PIPE,stderr=stream,stdout=subprocess.DEVNULL) as proc:
    try:
        wait_for("Tunnel ready")
        wait_for("STATS ")
        assert log.read_text().index('Tunnel ready') < log.read_text().index('STATS ')
        os.kill(server,signal.SIGSTOP)
        try:
            wait_for("Disconnected: node unresponsive")
        finally:
            os.kill(server,signal.SIGCONT)
        wait_for("Tunnel ready",2)
        state.write_text("B")
        proc.stdin.close()
        assert proc.wait(5)==0
        assert state.read_text()=="B"
    finally:
        if proc.poll() is None:proc.kill()
PY
if ip link show szut0 2>/dev/null; then exit 1; fi
echo "Node watchdog, supervised shutdown and last-node preservation OK"
