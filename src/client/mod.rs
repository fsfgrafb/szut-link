use super::*;
use crate::logging;
use anyhow::Context;
use ipnet::Ipv4Net;
use netstack_smoltcp::StackBuilder;
use serde::Deserialize;
use std::{cell::Cell, net::Ipv4Addr};
#[cfg(unix)]
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::{fs::OpenOptionsExt, io::AsRawFd},
};
#[cfg(unix)]
use tokio::io::unix::AsyncFd;

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub name: String,
    pub address: String,
    #[serde(default)]
    pub via: Access,
}

#[derive(Deserialize, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    // Accept v0.1.0 configuration without restoring the retired second connection.
    #[serde(rename = "mode")]
    legacy_mode: Option<String>,
    pub nodes: Vec<Node>,
    routes: Vec<Ipv4Net>,
    exclude: Vec<Ipv4Net>,
    discovery: Vec<Ipv4Addr>,
    pub ui: crate::config::Options,
    pub update: crate::config::Update,
    icmp: bool,
    pub ping_interval_secs: u64,
    pub pong_timeout_secs: u64,
    pub udp_idle_secs: u64,
    pub refresh_interval_secs: u64,
}
#[derive(Deserialize, Debug, Default, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    #[default]
    Direct,
    #[cfg(feature = "webvpn")]
    Webvpn,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            nodes: vec![],
            legacy_mode: None,
            routes: vec!["10.0.0.0/8".parse().unwrap()],
            exclude: vec![],
            discovery: vec![],
            ui: Default::default(),
            update: Default::default(),
            icmp: true,
            ping_interval_secs: 60,
            pong_timeout_secs: 60,
            udp_idle_secs: 120,
            refresh_interval_secs: 600,
        }
    }
}
impl Config {
    pub fn used_split(&self) -> bool {
        self.legacy_mode.as_deref() == Some("split")
    }
    pub fn parse(input: &str) -> Result<Self> {
        let mut config: Self = toml::from_str(input)?;
        config.discovery.retain(|ip| {
            if ip.is_multicast() {
                config.ui.multicast.unwrap_or(true)
            } else {
                config.ui.broadcast.unwrap_or(true)
            }
        });
        ensure!(
            matches!(
                config.legacy_mode.as_deref(),
                None | Some("single" | "split")
            ),
            "invalid legacy mode"
        );
        let mut names = std::collections::HashSet::new();
        ensure!(!config.nodes.is_empty(), "add at least one node");
        for node in &config.nodes {
            ensure!(
                !node.name.trim().is_empty() && names.insert(&node.name),
                "invalid or duplicate node name"
            );
            crate::config::endpoint(&node.address).map_err(anyhow::Error::msg)?;
        }
        ensure!(
            config.ping_interval_secs > 0
                && config.pong_timeout_secs > 0
                && config.udp_idle_secs > 0
                && config.refresh_interval_secs > 0,
            "timeouts must be positive"
        );
        Ok(config)
    }
    pub fn select(&self, explicit: Option<&str>, previous: Option<&str>) -> Result<&Node> {
        let find = |name: &str| self.nodes.iter().find(|n| n.name == name);
        if let Some(name) = explicit {
            return find(name).context("unknown node");
        }
        previous
            .and_then(find)
            .or_else(|| self.nodes.first())
            .context("add at least one node")
    }
}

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

fn subtract(net: Ipv4Net, excluded: &[Ipv4Net], result: &mut Vec<Ipv4Net>) {
    if excluded.iter().any(|other| other.contains(&net)) {
        return;
    }
    if excluded.iter().any(|other| net.contains(other)) {
        for part in net.subnets(net.prefix_len() + 1).unwrap() {
            subtract(part, excluded, result);
        }
    } else {
        result.push(net);
    }
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
use windows::{Tun, create_tun, read_packet, watch_routes, write_packet};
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
async fn write_packet(t: &Tun, b: &[u8]) -> Result<()> {
    let n = t
        .async_io(tokio::io::Interest::WRITABLE, |mut fd| fd.write(b))
        .await?;
    ensure!(n == b.len(), "short TUN write");
    Ok(())
}
fn desired(config: &Config, endpoint: Ipv4Addr, table: &str) -> Vec<Ipv4Net> {
    let mut excluded = config.exclude.clone();
    excluded.push(endpoint.into());
    for line in table.lines() {
        if line.split_whitespace().any(|x| x == "szut0") {
            continue;
        }
        let Some(prefix) = line.split_whitespace().next() else {
            continue;
        };
        if let Ok(net) = prefix.parse::<Ipv4Net>() {
            excluded.push(net);
        } else if let Ok(addr) = prefix.parse::<std::net::Ipv4Addr>() {
            excluded.push(addr.into());
        }
    }
    let mut routes = Vec::new();
    let mut include = config.routes.clone();
    include.extend(config.discovery.iter().copied().map(Ipv4Net::from));
    for net in Ipv4Net::aggregate(&include) {
        subtract(net, &excluded, &mut routes);
    }
    routes
}
#[cfg(unix)]
fn sync_routes(config: &Config, endpoint: Ipv4Addr) -> Result<()> {
    let table = ip(&["-4", "route", "show", "table", "main"])?;
    let wanted = desired(config, endpoint, &table);
    let current: Vec<Ipv4Net> = table
        .lines()
        .filter(|line| line.contains(" dev szut0 "))
        .filter_map(|line| {
            let prefix = line.split_whitespace().next()?;
            prefix
                .parse()
                .ok()
                .or_else(|| prefix.parse::<Ipv4Addr>().ok().map(Into::into))
        })
        .collect();
    for n in current.iter().filter(|n| !wanted.contains(n)) {
        ip(&["route", "del", &n.to_string(), "dev", "szut0"])?;
    }
    for n in wanted.iter().filter(|n| !current.contains(n)) {
        ip(&["route", "add", &n.to_string(), "dev", "szut0"])?;
    }
    Ok(())
}
#[cfg(unix)]
async fn watch_routes(config: &Config, endpoint: Ipv4Addr, _tun: &Tun) -> Result<()> {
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
    sync_routes(config, endpoint)?;
    while let Some(line) = lines.next_line().await? {
        if line.contains("szut0") {
            continue;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        while let Ok(Ok(Some(_))) = timeout(Duration::from_millis(10), lines.next_line()).await {}
        sync_routes(config, endpoint)?;
        logging::log("Routes recalculated");
    }
    bail!("ip monitor stopped")
}
#[cfg(unix)]
fn create_tun(config: &Config, endpoint: std::net::Ipv4Addr) -> Result<AsyncFd<File>> {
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
    ip(&["link", "set", "szut0", "mtu", "1400", "up"])?;
    ip(&["addr", "add", "198.18.0.1/32", "dev", "szut0"])?;
    sync_routes(config, endpoint)?;
    // SAFETY: the owned, nonblocking TUN file keeps a stable descriptor until deregistration.
    Ok(unsafe { AsyncFd::register(tun) }?)
}

async fn connect(node: &Node, cookie: &str, block: Block) -> Result<Socket> {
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
    handshake(&mut ws, Some(block)).await?;
    Ok(ws)
}

type Socket = WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>;

pub async fn probe(node: &Node, cookie: &str) -> Result<Duration> {
    let mut ws = connect(node, cookie, Block::Large).await?;
    let now = std::time::Instant::now();
    ws.send(Message::Ping(b"probe".as_slice().into())).await?;
    timeout(Duration::from_secs(5), async {
        while let Some(msg) = ws.next().await {
            if matches!(msg?,Message::Pong(ref data) if &data[..]==b"probe") {
                return Ok(());
            }
        }
        bail!("missing Pong")
    })
    .await??;
    let rtt = now.elapsed();
    ws.close(None).await?;
    Ok(rtt)
}

pub struct Monitor(bool);
impl Monitor {
    pub fn new(enabled: bool) -> Self {
        Self(enabled)
    }
}
pub async fn run(
    config: &Config,
    node: &Node,
    cookie: &str,
    mut stop: tokio::sync::oneshot::Receiver<()>,
    monitor: &mut Monitor,
) -> Result<()> {
    let ws = connect(node, cookie, Block::Large).await?;
    let peer = ws.get_ref().get_ref().peer_addr()?;
    let std::net::IpAddr::V4(peer) = peer.ip() else {
        bail!("IPv4 transport required")
    };
    let discovery = config.discovery.clone();
    let standard = netstack_smoltcp::IpFilters::with_non_broadcast();
    let (stack, runner, udp, tcp_listener) = StackBuilder::default()
        .set_ip_filters(netstack_smoltcp::IpFilters::new())
        .add_ip_filter_fn(move |src, dst| {
            standard.is_allowed(src, dst)
                || matches!(dst,std::net::IpAddr::V4(ip) if discovery.contains(ip))
        })
        .enable_tcp(true)
        .enable_udp(true)
        .mtu(1400)
        .build()?;
    let mut listener = tcp_listener.context("TCP disabled")?;
    let (mut datagrams, _replies) = udp.context("UDP disabled")?.split();
    let (mut sink, mut packets) = stack.split();
    #[cfg(windows)]
    let tun = create_tun(config, peer).await?;
    #[cfg(unix)]
    let tun = create_tun(config, peer)?;
    logging::log("Tunnel ready");
    let up = Cell::new(0u64);
    let down = Cell::new(0u64);
    let (echo_tx, mut echo_rx) = mpsc::channel(32);
    let receive = async {
        let mut buf = vec![0; 65535];
        loop {
            let n = read_packet(&tun, &mut buf).await?;
            up.set(up.get() + n as u64);
            if n >= 20 && buf[9] == 1 {
                if config.icmp
                    && let Some(request) = Echo::parse(&buf[..n])
                {
                    let _ = echo_tx.try_send(request);
                }
                continue;
            }
            sink.send(buf[..n].to_vec()).await?;
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    };
    let transmit = async {
        while let Some(pkt) = packets.next().await {
            let pkt = pkt?;
            write_packet(&tun, &pkt).await?;
            down.set(down.get() + pkt.len() as u64);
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
        let mut jobs = Jobs::new();
        let mut flows = Flows::new();
        let mut udp_ids = HashMap::new();
        let mut addresses = HashMap::new();
        let mut last_seen = HashMap::new();
        let mut echoes = HashMap::<u32, Echo>::new();
        let mut id = 0u32;
        let mut timer = tokio::time::interval(Duration::from_secs(1));
        let mut ping = std::time::Instant::now();
        let mut pending = false;
        let mut rtt = String::from("-");
        let mut report = std::time::Instant::now();
        let mut first = monitor.0;

        loop {
            tokio::select! {
                _=&mut stop=>{
                    let _=out.send(Message::Close(None)).await;
                    let _=network.join_next().await;
                    return Ok(());
                }
                Some(result)=network.join_next()=>{result??;bail!("transport stopped");}
                _=timer.tick()=>{
                    if monitor.0 && report.elapsed().as_millis()>=900{
                        let elapsed=report.elapsed().as_secs_f64();
                        let sent=up.replace(0);let received=down.replace(0);println!("STATS {} {} {} {} {} {}",(sent as f64/elapsed) as u64,(received as f64/elapsed) as u64,rtt,flows.len()+udp_ids.len(),sent,received);
                        report=std::time::Instant::now();
                    }
                    if pending && ping.elapsed().as_secs()>=config.pong_timeout_secs {bail!("Pong timeout");}
                    if first || (!pending && ping.elapsed().as_secs()>=if monitor.0{config.ping_interval_secs.min(5)}else{config.ping_interval_secs}){first=false;
                        out.send(Message::Ping(Default::default())).await?;
                        pending=true;
                        ping=std::time::Instant::now();
                    }
                    echoes.retain(|_,v|v.created.elapsed().as_secs()<6);
                    let expired:Vec<u32>=last_seen.iter().filter_map(|(&i,t):(&u32,&std::time::Instant)|(t.elapsed().as_secs()>=config.udp_idle_secs).then_some(i)).collect();
                    for i in expired{
                        if let Some(pair)=addresses.remove(&i){udp_ids.remove(&pair);}
                        last_seen.remove(&i);
                        send(&out,CLOSE,i,&[]).await?;
                    }
                }
                Some(done)=jobs.join_next()=>{finish(done,&mut flows,&out).await?;}
                Some((stream,_,dest))=listener.next()=>{
                    id=id.checked_add(1).context("exhausted flow ids")?;
                    let mut rx=register(&mut flows,id);
                    send(&out,TCP,id,dest.to_string().as_bytes()).await?;
                    let writer=out.clone();
                    let block=Block::Large;
                    jobs.spawn(async move{
                        let result=match rx.recv().await{
                            Some((READY,_))=>tcp(stream,block,id,rx,&writer).await,
                            _=>Err(anyhow::anyhow!("target unavailable"))
                        };
                        (id,result)
                    });
                }
                Some(req)=echo_rx.recv()=>{
                    if echoes.len()<128{
                        id=id.checked_add(1).context("exhausted flow ids")?;
                        send(&out,ECHO,id,&req.data).await?;
                        echoes.insert(id,req);
                    }
                }
                Some((payload,src,dest))=datagrams.next()=>{
                    let pair=(src,dest);
                    let i=if let Some(&i)=udp_ids.get(&pair){i}else{
                        id=id.checked_add(1).context("exhausted flow ids")?;
                        let group=matches!(dest.ip(),std::net::IpAddr::V4(ip) if config.discovery.contains(&ip));
                        send(&out,if group{DISCOVER}else{UDP},id,dest.to_string().as_bytes()).await?;
                        udp_ids.insert(pair,id);
                        addresses.insert(id,pair);
                        id
                    };
                    last_seen.insert(i,std::time::Instant::now());
                    send(&out,DATA,i,&payload).await?;
                }
                Some(frame)=frames.recv()=>{
                    if frame.id==0{if pending{rtt=format!("{:.2}",ping.elapsed().as_secs_f64()*1000.0);}pending=false;}
                    else if frame.op==ECHO{
                        if let Some(req)=echoes.remove(&frame.id){
                            let packet=req.reply()?;
                            write_packet(&tun,&packet).await?;
                            down.set(down.get()+packet.len() as u64);
                        }
                    }
                    else if let Some(&(src,dest))=addresses.get(&frame.id){
                        match frame.op{
                            RESPONSE if frame.data.len()>=6 && matches!(dest.ip(),std::net::IpAddr::V4(ip) if config.discovery.contains(&ip))=>{
                                let d=&frame.data;
                                let peer=SocketAddr::from(([d[0],d[1],d[2],d[3]],u16::from_be_bytes([d[4],d[5]])));
                                reply_udp(&tun,peer,src,&d[6..]).await?;
                                down.set(down.get()+d.len() as u64+22);
                            }
                            DATA=>{last_seen.insert(frame.id,std::time::Instant::now());reply_udp(&tun,dest,src,&frame.data).await?;down.set(down.get()+frame.data.len() as u64+28);}
                            CLOSE=>{addresses.remove(&frame.id);udp_ids.remove(&(src,dest));last_seen.remove(&frame.id);}
                            _=>{}
                        }
                    }else{dispatch(&mut flows,frame,&out).await?;}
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
async fn reply_udp(tun: &Tun, source: SocketAddr, target: SocketAddr, data: &[u8]) -> Result<()> {
    let (SocketAddr::V4(src), SocketAddr::V4(dst)) = (source, target) else {
        bail!("expected IPv4")
    };
    let builder = etherparse::PacketBuilder::ipv4(src.ip().octets(), dst.ip().octets(), 64)
        .udp(src.port(), dst.port());
    let mut packet = Vec::with_capacity(builder.size(data.len()));
    builder.write(&mut packet, data)?;
    write_packet(tun, &packet).await
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn keep_local_routes_and_endpoint_outside_tun() {
        let mut routes = vec![];
        subtract(
            "10.0.0.0/8".parse().unwrap(),
            &[
                "10.7.0.0/16".parse().unwrap(),
                "10.18.47.77/32".parse().unwrap(),
            ],
            &mut routes,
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

#[cfg(test)]
mod discovery_tests {
    use super::Config;
    #[test]
    fn switches_only_enable_configured_destinations() {
        let input = r#"discovery = ["10.0.1.255","239.1.1.1"]
[[nodes]]
name="test"
address="127.0.0.1"
[ui]
multicast=false
theme="dark"
[update]
enabled=false"#;
        let cfg = Config::parse(input).unwrap();
        assert_eq!(cfg.discovery.len(), 1);
        assert!(!cfg.discovery[0].is_multicast());
        assert!(!cfg.update.enabled);
    }
}
