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
"${remote[@]}" ip addr add 10.23.46.1/24 dev node0
"${remote[@]}" ip route add 239.23.45.67/32 dev node0 src 10.23.46.1
"${remote[@]}" ./szut-link-server -c /dev/null &
server=$!
"${remote[@]}" python3 -u - <<'PY' &
import asyncio,socket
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
    sock=socket.socket(type=socket.SOCK_DGRAM)
    sock.bind(("",35003))
    sock.setsockopt(socket.IPPROTO_IP,socket.IP_ADD_MEMBERSHIP,socket.inet_aton("239.23.45.67")+socket.inet_aton("10.23.46.1"))
    await asyncio.get_running_loop().create_datagram_endpoint(Echo,sock=sock)
    await asyncio.get_running_loop().create_datagram_endpoint(Echo,local_addr=('10.23.45.67',35001))
    server=await asyncio.start_server(tcp,'10.23.45.67',35000)
    bulk=await asyncio.start_server(flood,'10.23.45.67',35002)
    await asyncio.gather(server.serve_forever(),bulk.serve_forever())
asyncio.run(main())
PY
cat > "$XDG_STATE_HOME/test.toml" <<TOML
routes=['10.0.0.0/8']
exclude=['10.8.0.0/16']
discovery=['10.23.46.255','239.23.45.67']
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
for dest in ("10.23.46.255","239.23.45.67"):
    with socket.socket(type=socket.SOCK_DGRAM) as s:
        s.setsockopt(socket.SOL_SOCKET,socket.SO_BROADCAST,1)
        s.sendto(b"find",(dest,35003))
        data,peer=s.recvfrom(2048)
        assert data==b"find" and peer[0]!=dest and peer[1]==35003
        print("Discovery",dest,peer,"OK")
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
import socket,os,concurrent.futures
socket.setdefaulttimeout(5)
ip='10.23.45.67'
with socket.socket(type=socket.SOCK_DGRAM) as s:
    for n in [0,1,128,1300,1372]:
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
