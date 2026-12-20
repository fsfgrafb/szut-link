use super::*;
use crate::logging;
use anyhow::Context;
use ipnet::Ipv4Net;
use netstack_smoltcp::StackBuilder;
use std::{cell::Cell, net::Ipv4Addr};
#[cfg(unix)]
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::{fs::OpenOptionsExt, io::AsRawFd},
};
#[cfg(unix)]
use tokio::io::unix::AsyncFd;

pub use crate::config::client::{Access, Config, Node};

use std::net::IpAddr;

mod flow_log;
mod health;
#[cfg(test)]
mod route_tests;
mod streams;
mod udp_frag;

#[cfg(unix)]
fn ip(args: &[&str]) -> Result<String> {
    let result = std::process::Command::new("ip")
        .args(args)
        .output()
        .context("iproute2 required")?;
    ensure!(
        result.status.success(),
        "ip {:?}: {}",
        args,
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(String::from_utf8(result.stdout)?)
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows::{Tun, create_tun, via_tun, watch_routes, write_packet};
#[cfg(unix)]
type Tun = AsyncFd<File>;
#[cfg(unix)]
async fn read_packet(t: &Tun, b: &mut [u8]) -> Result<usize> {
    Ok(
        t.async_io(tokio::io::Interest::READABLE, |mut fd| fd.read(b))
            .await?,
    )
}
#[cfg(unix)]
async fn write_packet(t: &Tun, b: &[u8]) -> Result<usize> {
    let n = t
        .async_io(tokio::io::Interest::WRITABLE, |mut fd| fd.write(b))
        .await?;
    ensure!(n == b.len(), "short TUN write");
    Ok(n)
}
#[cfg(any(unix, test))]
fn route_prefix(line: &str) -> Option<Ipv4Net> {
    // iproute2 prints the route type before special destinations.
    let mut words = line.split_whitespace();
    let prefix = match words.next()? {
        "blackhole" | "unreachable" | "prohibit" | "throw" | "unicast" | "local" | "broadcast"
        | "multicast" | "anycast" | "nat" => words.next()?,
        prefix => prefix,
    };
    let net = prefix
        .parse::<Ipv4Net>()
        .ok()
        .or_else(|| prefix.parse::<Ipv4Addr>().ok().map(Into::into))?;
    (net.prefix_len() != 0).then_some(net)
}

fn route_plan(config: &Config, endpoint: IpAddr, mut existing: Vec<Ipv4Net>) -> Vec<Ipv4Net> {
    existing.extend_from_slice(&config.exclude);
    // A dual-stack WebVPN gateway can use IPv6 for its transport. Only an
    // IPv4 transport peer can be caught by the IPv4 TUN routes.
    if let IpAddr::V4(ip) = endpoint.to_canonical() {
        existing.push(ip.into());
    }
    crate::routes::Routes {
        routes: config.routes.clone(),
        exclude: existing,
    }
    .prefixes()
}

#[cfg(any(unix, test))]
fn tun_route(line: &str) -> bool {
    let mut words = line.split_whitespace();
    words.any(|s| s == "dev") && words.next() == Some("szut0")
}

#[cfg(any(unix, test))]
fn desired(config: &Config, endpoint: impl Into<IpAddr>, table: &str) -> Vec<Ipv4Net> {
    let existing = table
        .lines()
        .filter(|line| !tun_route(line))
        .filter_map(route_prefix)
        .collect();
    route_plan(config, endpoint.into(), existing)
}

fn report_routes(previous: &mut Option<usize>, count: usize) {
    if previous.replace(count) != Some(count) {
        if count == 0 {
            logging::log("No active routes");
        } else {
            logging::log(&format!("Active routes {count}"));
        }
    }
}

#[cfg(unix)]
fn sync_routes(config: &Config, endpoint: IpAddr) -> Result<usize> {
    let table = ip(&["-4", "route", "show", "table", "main"])?;
    let wanted = desired(config, endpoint, &table);
    let current: std::collections::HashSet<Ipv4Net> = table
        .lines()
        .filter(|line| tun_route(line))
        .filter_map(route_prefix)
        .collect();
    // Cover unaffected addresses before splitting/removing a broad prefix.
    for n in wanted.iter().filter(|n| !current.contains(n)) {
        ip(&["route", "add", &n.to_string(), "dev", "szut0"])?;
    }
    for n in current.iter().filter(|n| wanted.binary_search(n).is_err()) {
        ip(&["route", "del", &n.to_string(), "dev", "szut0"])?;
    }
    Ok(wanted.len())
}
#[cfg(unix)]
async fn watch_routes(config: &Config, endpoint: IpAddr, _tun: &Tun) -> Result<()> {
    use tokio::io::{AsyncBufReadExt, BufReader};
    #[cfg(feature = "bench-netns")]
    if std::env::var_os("SZUT_BENCH_TUN").is_some() {
        return std::future::pending().await;
    }
    let mut child = tokio::process::Command::new("ip")
        .args(["-4", "monitor", "route", "address", "link"])
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut previous = None;
    report_routes(&mut previous, sync_routes(config, endpoint)?);
    while let Some(line) = lines.next_line().await? {
        if line.contains("szut0") {
            continue;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        while let Ok(Ok(Some(_))) = timeout(Duration::from_millis(10), lines.next_line()).await {}
        report_routes(&mut previous, sync_routes(config, endpoint)?);
        logging::log("Routes recalculated");
    }
    bail!("ip monitor stopped")
}
#[cfg(unix)]
fn create_tun(config: &Config, endpoint: IpAddr) -> Result<AsyncFd<File>> {
    #[cfg(feature = "bench-netns")]
    if let Ok(fd) = std::env::var("SZUT_BENCH_TUN") {
        // Reopen the inherited descriptor through a duplicate owned by this session.
        use std::os::fd::FromRawFd;
        let fd: i32 = fd.parse()?;
        ensure!(fd >= 3, "invalid TUN fd");
        let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 3) };
        if copy < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // SAFETY: fcntl created a new descriptor. The fixture owns the original.
        let file = unsafe { File::from_raw_fd(copy) };
        return Ok(unsafe { AsyncFd::register(file) }?);
    }
    let tun = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK)
        .open("/dev/net/tun")?;
    // SAFETY: ifreq is a zero-initialized C union and the kernel copies it during ioctl.
    let mut req: libc::ifreq = unsafe { std::mem::zeroed() };
    for (c, b) in req.ifr_name.iter_mut().zip(b"szut0") {
        *c = *b as _;
    }
    req.ifr_ifru.ifru_flags = (libc::IFF_TUN | libc::IFF_NO_PI | libc::IFF_TUN_EXCL) as _;
    if unsafe { libc::ioctl(tun.as_raw_fd(), libc::TUNSETIFF as _, &mut req) } < 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    ip(&[
        "link",
        "set",
        "szut0",
        "mtu",
        &udp_frag::MTU.to_string(),
        "up",
    ])?;
    ip(&["addr", "add", "198.18.0.1/32", "dev", "szut0"])?;
    sync_routes(config, endpoint)?;
    // SAFETY: the owned, nonblocking TUN file keeps a stable descriptor until deregistration.
    Ok(unsafe { AsyncFd::register(tun) }?)
}

async fn connect(node: &Node, cookie: &str, block: Block) -> Result<(Socket, Duration)> {
    let endpoint = crate::config::endpoint(&node.address).map_err(anyhow::Error::msg)?;
    #[cfg(not(feature = "webvpn"))]
    let _ = cookie;
    let connect = async {
        match node.via {
            Access::Direct => tokio_tungstenite::connect_async_with_config(
                format!("ws://{endpoint}/"),
                None,
                true,
            )
            .await
            .map_err(anyhow::Error::from),
            #[cfg(not(feature = "webvpn"))]
            Access::Webvpn => bail!("WebVPN support is disabled"),
            #[cfg(feature = "webvpn")]
            Access::Webvpn => tokio_tungstenite::connect_async_with_config(
                crate::webvpn::request(endpoint, cookie)?,
                None,
                true,
            )
            .await
            .map_err(|err| match err {
                tokio_tungstenite::tungstenite::Error::Http(response) => {
                    anyhow::anyhow!("WebVPN handshake HTTP {}", response.status())
                }
                other => other.into(),
            }),
        }
    };
    let (mut ws, _) = timeout(Duration::from_secs(12), connect).await??;
    // Time the node's binary protocol reply, not a Pong a proxy can generate.
    let start = std::time::Instant::now();
    handshake(&mut ws, Some(block)).await?;
    Ok((ws, start.elapsed()))
}

type Socket = WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

#[cfg(unix)]
fn via_tun(ipv4: Ipv4Addr) -> Result<bool> {
    let route = ip(&["-4", "route", "get", &ipv4.to_string()])?;
    Ok(route.lines().any(tun_route))
}

fn check_probe_route(node: &Node, via: impl FnOnce(Ipv4Addr) -> Result<bool>) -> Result<()> {
    if node.via == Access::Direct {
        let address = crate::config::endpoint(&node.address).map_err(anyhow::Error::msg)?;
        let ip = *address.ip();
        ensure!(
            ip.is_loopback() || !via(ip)?,
            "direct probe would use active tunnel"
        );
    }
    Ok(())
}

pub async fn probe(node: &Node, cookie: &str) -> Result<Duration> {
    check_probe_route(node, via_tun)?;
    let (mut ws, rtt) = connect(node, cookie, Block::Large).await?;
    ws.close(None).await?;
    Ok(rtt)
}

pub struct Monitor {
    writer: flow_log::Writer,
    enabled: bool,
    foreground: tokio::sync::watch::Receiver<bool>,
    control: tokio::sync::watch::Sender<bool>,
    ready_since: Option<std::time::Instant>,
}
impl Monitor {
    pub fn new(enabled: bool) -> Self {
        let (control, foreground) = tokio::sync::watch::channel(true);
        Self {
            writer: flow_log::Writer::new(enabled),
            enabled,
            control,
            foreground,
            ready_since: None,
        }
    }
    pub fn visibility(&self) -> tokio::sync::watch::Sender<bool> {
        self.control.clone()
    }
    pub fn uptime(&self) -> Duration {
        self.ready_since.map(|t| t.elapsed()).unwrap_or_default()
    }
}

pub async fn run(
    config: &Config,
    node: &Node,
    cookie: &str,
    mut stop: tokio::sync::oneshot::Receiver<()>,
    monitor: &mut Monitor,
) -> Result<()> {
    monitor.ready_since = None;
    let (ws, initial_rtt) = connect(node, cookie, Block::Large).await?;
    let peer = ws.get_ref().get_ref().peer_addr()?.ip();
    let (stack, runner, udp, tcp_listener) = StackBuilder::default()
        .enable_tcp(true)
        .enable_udp(true)
        .mtu(udp_frag::MTU)
        .build()?;
    let mut listener = tcp_listener.context("TCP disabled")?;
    let (mut datagrams, _replies) = udp.context("UDP disabled")?.split();
    let (mut sink, mut packets) = stack.split();
    #[cfg(windows)]
    let (tun, mut reader) = create_tun(config, peer).await?;
    #[cfg(unix)]
    let tun = create_tun(config, peer)?;
    monitor.ready_since = Some(std::time::Instant::now());
    logging::log("Tunnel ready");
    let up = Cell::new(0u64);
    let down = Cell::new(0u64);
    let (echo_tx, mut echo_rx) = mpsc::channel(32);
    let receive = async {
        #[cfg(unix)]
        let mut buf = vec![0; 65535];
        let mut fragments = udp_frag::Reassembly::default();
        loop {
            #[cfg(windows)]
            let packet = reader.recv().await.context("adapter stopped")?;
            #[cfg(unix)]
            let packet = {
                let n = read_packet(&tun, &mut buf).await?;
                std::borrow::Cow::Borrowed(&buf[..n])
            };
            up.set(up.get() + packet.len() as u64);
            if packet.len() >= 20 && packet[9] == 1 {
                if config.icmp
                    && let Some(request) = Echo::parse(&packet)
                {
                    let _ = echo_tx.try_send(request);
                }
                continue;
            }
            if let Some(packet) = fragments.accept(packet) {
                sink.send(packet).await?;
            }
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    };
    let transmit = async {
        while let Some(pkt) = packets.next().await {
            let pkt = pkt?;
            let n = write_packet(&tun, &pkt).await?;
            down.set(down.get() + n as u64);
        }
        Ok::<(), anyhow::Error>(())
    };
    let serve = async {
        let (out, queue) = mpsc::channel(queue_capacity());
        let (tx, mut frames) = mpsc::channel(queue_capacity());
        let mut network = JoinSet::new();
        network.spawn(transport(
            ws,
            queue,
            tx,
            Duration::from_secs(config.pong_timeout_secs),
        ));
        let mut streams = streams::Streams::default();
        let mut journal = monitor.writer.session();
        let open_timeout = Duration::from_secs(config.flow_open_timeout_secs);
        let mut commands = Commands::new(&out);
        let slot = out.reserve();
        tokio::pin!(slot);
        let mut lost = DatagramLoss::default();
        let mut udp_ids = HashMap::new();
        let mut addresses = HashMap::new();
        let mut last_seen = HashMap::new();
        let mut echoes = HashMap::<u32, Echo>::new();
        let mut id = 0u32;
        let mut timer = tokio::time::interval(Duration::from_secs(1));
        let mut rtt = format!("{:.2}", initial_rtt.as_secs_f64() * 1000.0);
        let mut report = std::time::Instant::now();
        let mut health = health::Health::new(report);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _=&mut stop=>{
                    let _=timeout(Duration::from_millis(500),async{
                        let _=out.send(Message::Close(None).into()).await;
                        let _=network.join_next().await;
                    }).await;
                    return Ok(());
                }
                Some(result)=network.join_next()=>{result??;bail!("transport stopped");}
                permit=&mut slot, if commands.waiting()=>{
                    commands.flush_one(permit?);
                    slot.set(out.reserve());
                }
                _=timer.tick()=>{
                    let now=std::time::Instant::now();
                    if let Some(probe_id)=health.expire(config,now)? {
                        commands.close(probe_id)?;
                        rtt="timeout".into();
                    }
                    let report_ms = if *monitor.foreground.borrow() { 900 } else { 4900 };
                    if monitor.enabled && report.elapsed().as_millis() >= report_ms {
                        let elapsed=report.elapsed().as_secs_f64();
                        let sent=up.replace(0);
                        let received=down.replace(0);
                        let health_state=if health.responding() {"responding"} else {"silent"};
                        eprintln!("STATS {} {} {} {} {} {} {:.0}",(sent as f64/elapsed) as u64,(received as f64/elapsed) as u64,rtt,sent,received,health_state,elapsed);
                        report=std::time::Instant::now();
                    }
                    // READY comes from the node. No UDP payload leaves it.
                    if !cfg!(feature="bench-netns") && health.due(config,now) {
                        id=id.checked_add(1).context("exhausted flow ids")?;
                        let mut probe=packet(UDP,id,b"127.0.0.1:9");
                        probe.sent=Some(health.begin(id));
                        commands.post(probe)?;
                    }
                    if let Some(sent)=health.ping_due(config,now)? {
                        commands.post(Outbound{ msg: Message::Ping(Default::default()), sent:Some(sent) })?;
                    }
                    echoes.retain(|_,v|v.created.elapsed().as_secs()<6);
                    let expired:Vec<u32>=last_seen.iter().filter_map(|(&i,t):(&u32,&std::time::Instant)|
                        (t.elapsed().as_secs()>=config.udp_idle_secs || journal.timed_out(i,open_timeout)).then_some(i)).collect();
                    for i in expired{
                        if let Some(pair)=addresses.remove(&i){udp_ids.remove(&pair);}
                        last_seen.remove(&i);
                        journal.end(i,false);
                        commands.close(i)?;
                    }
                }
                Some(done)=streams.jobs.join_next()=>{
                    let done=done?;
                    journal.end(done.1,done.2.is_err());
                    streams.finish(done,&mut commands)?;
                }
                Some((stream,_,_))=listener.next()=>{
                    if let Some(target)=streams.open(stream,&mut id,&mut commands,&out,config)? {
                        journal.pending(id,TCP,target);
                    }
                }
                Some(req)=echo_rx.recv()=>{
                    if echoes.len()<128{
                        id=id.checked_add(1).context("exhausted flow ids")?;
                        commands.post(packet(ECHO,id,&req.data))?;
                        echoes.insert(id,req);
                    }
                }
                Some((payload,src,dest))=datagrams.next()=>{
                    let pair=(src,dest);
                    let known=udp_ids.get(&pair).copied();
                    let i=match known{
                        Some(i)=>i,
                        None=>id.checked_add(1).context("exhausted flow ids")?,
                    };
                    if !commands.datagram(i,known.is_none().then_some(dest),&payload)? {
                        lost.dropped();
                        continue;
                    }
                    if known.is_none(){
                        id=i;
                        journal.pending(id,UDP,dest);
                        udp_ids.insert(pair,id);
                        addresses.insert(id,pair);
                    }
                    last_seen.insert(i,std::time::Instant::now());
                }
                Some(frame)=frames.recv()=>{
                    if frame.id==0{health.pong();}
                    else if let Some(elapsed)=health.node_frame(frame.id) {
                        rtt=if frame.op==READY {format!("{:.2}",elapsed.as_secs_f64()*1000.0)} else {"timeout".into()};
                        commands.close(frame.id)?;
                    }
                    else if frame.op==ECHO{
                        if let Some(req)=echoes.remove(&frame.id){
                            let packet=req.reply()?;
                            let n=write_packet(&tun,&packet).await?;
                            down.set(down.get()+n as u64);
                        }
                    }
                    else if let Some(&(src,dest))=addresses.get(&frame.id){
                        match frame.op{
                            READY=>journal.ready(frame.id),
                            DATA=>{
                                last_seen.insert(frame.id,std::time::Instant::now());
                                let n=reply_udp(&tun,dest,src,&frame.data).await?;
                                down.set(down.get()+n as u64);
                            }
                            CLOSE=>{
                                journal.end(frame.id,frame.data.as_ref()==UDP_ERROR);
                                addresses.remove(&frame.id);udp_ids.remove(&(src,dest));last_seen.remove(&frame.id);
                            }
                            _=>{}
                        }
                    }else{
                        if frame.op==READY {journal.ready(frame.id);}
                        dispatch(&mut streams.flows,frame,&mut commands)?;
                    }
                }
            }
        }
    };
    tokio::select! {
        r=watch_routes(config,peer,&tun)=>r?,
        r=runner.unwrap()=>r?,
        r=receive=>r?,
        r=transmit=>r?,
        r=serve=>return r,
    }
    bail!("TUN stopped")
}

struct Echo {
    created: std::time::Instant,
    src: [u8; 4],
    data: Vec<u8>,
}
impl Echo {
    fn parse(packet: &[u8]) -> Option<Self> {
        let ip = etherparse::Ipv4Slice::from_slice(packet).ok()?;
        let body = ip.payload();
        if body.fragmented
            || body.ip_number.0 != 1
            || body.payload.len() < 8
            || body.payload[..2] != [8, 0]
        {
            return None;
        }
        let mut data = ip.header().destination().to_vec();
        data.extend_from_slice(body.payload);
        Some(Self {
            created: std::time::Instant::now(),
            src: ip.header().source(),
            data,
        })
    }
    fn reply(&self) -> Result<Vec<u8>> {
        let d = &self.data;
        let builder = etherparse::PacketBuilder::ipv4([d[0], d[1], d[2], d[3]], self.src, 64)
            .icmpv4_echo_reply(
                u16::from_be_bytes([d[8], d[9]]),
                u16::from_be_bytes([d[10], d[11]]),
            );
        let mut packet = Vec::new();
        builder.write(&mut packet, &d[12..])?;
        Ok(packet)
    }
}

// The stack's UDP writer silently discards zero-length payloads.
// Build the return packet explicitly so empty datagrams survive.
async fn reply_udp(
    tun: &Tun,
    source: SocketAddr,
    target: SocketAddr,
    data: &[u8],
) -> Result<usize> {
    let (SocketAddr::V4(src), SocketAddr::V4(dst)) = (source, target) else {
        bail!("expected IPv4")
    };
    let builder = etherparse::PacketBuilder::ipv4(src.ip().octets(), dst.ip().octets(), 64)
        .udp(src.port(), dst.port());
    let mut packet = Vec::with_capacity(builder.size(data.len()));
    builder.write(&mut packet, data)?;
    if packet.len() <= udp_frag::MTU {
        return write_packet(tun, &packet).await;
    }
    let mut written = 0;
    for part in udp_frag::split(&packet)? {
        let n = write_packet(tun, &part?).await?;
        if n == 0 {
            break; // Wintun dropped this fragment. The rest cannot be reassembled.
        }
        written += n;
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn probe_waits_for_node_protocol_reply() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let node = Node {
            name: "test".into(),
            address: listener.local_addr().unwrap().to_string(),
            via: Access::Direct,
        };
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            let hello = socket.next().await.unwrap().unwrap();
            assert_eq!(hello, Block::Large.hello());
            tokio::time::sleep(Duration::from_millis(50)).await;
            socket.send(hello).await.unwrap();
            assert!(matches!(socket.next().await, Some(Ok(Message::Close(_)))));
        });
        let elapsed = probe(&node, "").await.unwrap();
        assert!(elapsed >= Duration::from_millis(45));
        server.await.unwrap();
    }

    #[cfg(feature = "webvpn")]
    #[tokio::test]
    async fn webvpn_never_falls_back_to_reachable_local_node() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let node = Node {
            name: "test".into(),
            address: listener.local_addr().unwrap().to_string(),
            via: Access::Webvpn,
        };
        tokio::select! {
            _ = listener.accept() => panic!("unexpected direct connection"),
            result = probe(&node, "") => assert!(result.unwrap_err().to_string().contains("Cookie")),
        }
    }

    #[test]
    fn migrate_old_connection_modes() {
        let node = "[[nodes]]\nname='test'\naddress='192.0.2.1'";
        for mode in ["single", "split"] {
            let cfg = Config::parse(&format!("mode='{mode}'\n{node}")).unwrap();
            assert_eq!(cfg.used_split(), mode == "split");
        }
        assert!(Config::parse(&format!("mode='invalid'\n{node}")).is_err());
    }

    #[test]
    fn restore_node_or_fall_back() {
        let cfg = Config::parse(
            "[[nodes]]\nname='a'\naddress='192.0.2.1'\n[[nodes]]\nname='b'\naddress='192.0.2.2'",
        )
        .unwrap();
        assert_eq!(cfg.select(None, None).unwrap().name, "a");
        assert_eq!(cfg.select(None, Some("b")).unwrap().name, "b");
        assert_eq!(cfg.select(None, Some("deleted")).unwrap().name, "a");
        assert_eq!(cfg.select(Some("a"), Some("b")).unwrap().name, "a");
        assert!(cfg.select(Some("deleted"), None).is_err());
        assert!(Config::parse("nodes=[]").is_err());
        assert!(Config::parse("default_node='b'").is_err());
    }

    #[test]
    fn retired_targets_never_install_routes() {
        let cfg = Config::parse(
            r#"routes = ["192.0.2.0/24"]
discovery = ["10.0.1.255","239.1.1.1"]
[[nodes]]
name="test"
address="127.0.0.1"
[ui]
broadcast=true
multicast=true
theme="dark"
[update]
enabled=false"#,
        )
        .unwrap();
        assert_eq!(desired(&cfg, Ipv4Addr::LOCALHOST, ""), cfg.routes);
        assert_eq!(cfg.ui.theme, "dark");
        assert!(!cfg.update.enabled);
    }

    #[test]
    fn keep_local_routes_and_endpoint_outside_tun() {
        let routes = desired(
            &Config::default(),
            Ipv4Addr::new(10, 18, 47, 77),
            "10.7.0.0/16 dev eth0",
        );
        for (address, expected) in [
            ("10.7.0.1", false),
            ("10.18.47.77", false),
            ("10.18.47.78", true),
            ("11.0.0.1", false),
        ] {
            let address: std::net::Ipv4Addr = address.parse().unwrap();
            assert_eq!(routes.iter().any(|net| net.contains(&address)), expected);
        }
    }
}
