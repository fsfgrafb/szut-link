use super::*;
use anyhow::Context;
use ipnet::Ipv4Net;
use netstack_smoltcp::StackBuilder;
use serde::Deserialize;
use std::{
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::{fs::OpenOptionsExt, io::AsRawFd},
    process::Command,
};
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
        let config: Self = toml::from_str(input)?;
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
            szut_config::endpoint(&node.address).map_err(anyhow::Error::msg)?;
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

fn ip(args: &[&str]) -> Result<String> {
    let result = Command::new("ip")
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
    let mut excluded = config.exclude.clone();
    excluded.push(endpoint.into());
    for line in ip(&["-4", "route", "show", "table", "main"])?.lines() {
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
    for net in Ipv4Net::aggregate(&config.routes) {
        subtract(net, &excluded, &mut routes);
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
    for net in &routes {
        ip(&["route", "add", &net.to_string(), "dev", "szut0"])?;
    }
    logging::log(&format!("szut0 ready, {} routes", routes.len()));
    // SAFETY: the owned, nonblocking TUN file keeps a stable descriptor until deregistration.
    Ok(unsafe { AsyncFd::register(tun) }?)
}

async fn connect(node: &Node, cookie: &str, block: Block) -> Result<Socket> {
    let endpoint = szut_config::endpoint(&node.address).map_err(anyhow::Error::msg)?;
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

pub async fn probe(node: &Node, cookie: &str) -> Result<()> {
    let mut ws = connect(node, cookie, Block::Large).await?;
    ws.close(None).await?;
    Ok(())
}

pub async fn run(
    config: &Config,
    node: &Node,
    cookie: &str,
    mut stop: tokio::sync::oneshot::Receiver<()>,
) -> Result<()> {
    let ws = connect(node, cookie, Block::Large).await?;
    let peer = ws.get_ref().get_ref().peer_addr()?;
    let std::net::IpAddr::V4(peer) = peer.ip() else {
        bail!("IPv4 transport required")
    };
    let (stack, runner, udp, tcp_listener) = StackBuilder::default()
        .enable_tcp(true)
        .enable_udp(true)
        .mtu(1400)
        .build()?;
    let mut listener = tcp_listener.context("TCP disabled")?;
    let (mut datagrams, _replies) = udp.context("UDP disabled")?.split();
    let (mut sink, mut packets) = stack.split();
    let tun = create_tun(config, peer)?;
    logging::log("Tunnel ready");
    let receive = async {
        let mut buf = vec![0; 65535];
        loop {
            let n = tun
                .async_io(tokio::io::Interest::READABLE, |mut fd| fd.read(&mut buf))
                .await?;
            sink.send(buf[..n].to_vec()).await?;
        }
        #[allow(unreachable_code)]
        Ok::<(), anyhow::Error>(())
    };
    let transmit = async {
        while let Some(pkt) = packets.next().await {
            let pkt = pkt?;
            let n = tun
                .async_io(tokio::io::Interest::WRITABLE, |mut fd| fd.write(&pkt))
                .await?;
            ensure!(n == pkt.len(), "short TUN write");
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
        let mut id = 0u32;
        let mut timer = tokio::time::interval(Duration::from_secs(1));
        let mut ping = std::time::Instant::now();
        let mut pending = false;

        loop {
            tokio::select! {
                _=&mut stop=>{
                    let _=out.send(Message::Close(None)).await;
                    let _=network.join_next().await;
                    return Ok(());
                }
                Some(result)=network.join_next()=>{result??;bail!("transport stopped");}
                _=timer.tick()=>{
                    if pending && ping.elapsed().as_secs()>=config.pong_timeout_secs {bail!("Pong timeout");}
                    if !pending && ping.elapsed().as_secs()>=config.ping_interval_secs{
                        out.send(Message::Ping(Default::default())).await?;
                        pending=true;
                        ping=std::time::Instant::now();
                    }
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
                Some((payload,src,dest))=datagrams.next()=>{
                    let pair=(src,dest);
                    let i=if let Some(&i)=udp_ids.get(&pair){i}else{
                        id=id.checked_add(1).context("exhausted flow ids")?;
                        send(&out,UDP,id,dest.to_string().as_bytes()).await?;
                        udp_ids.insert(pair,id);
                        addresses.insert(id,pair);
                        id
                    };
                    last_seen.insert(i,std::time::Instant::now());
                    send(&out,DATA,i,&payload).await?;
                }
                Some(frame)=frames.recv()=>{
                    if frame.id==0{pending=false;}
                    else if let Some(&(src,dest))=addresses.get(&frame.id){
                        match frame.op{
                            DATA=>{last_seen.insert(frame.id,std::time::Instant::now());reply_udp(&tun,dest,src,&frame.data).await?;}
                            CLOSE=>{addresses.remove(&frame.id);udp_ids.remove(&(src,dest));last_seen.remove(&frame.id);}
                            _=>{}
                        }
                    }else{dispatch(&mut flows,frame,&out).await?;}
                }
            }
        }
    };
    tokio::select! {
        r=runner.unwrap()=>r?,
        r=receive=>r?,
        r=transmit=>r?,
        r=serve=>return r,
    }
    bail!("TUN stopped")
}

// The stack's UDP writer silently discards zero-length payloads.
// Build the return packet explicitly so empty datagrams survive.
async fn reply_udp(
    tun: &AsyncFd<File>,
    source: SocketAddr,
    target: SocketAddr,
    data: &[u8],
) -> Result<()> {
    let (SocketAddr::V4(src), SocketAddr::V4(dst)) = (source, target) else {
        bail!("expected IPv4")
    };
    let builder = etherparse::PacketBuilder::ipv4(src.ip().octets(), dst.ip().octets(), 64)
        .udp(src.port(), dst.port());
    let mut packet = Vec::with_capacity(builder.size(data.len()));
    builder.write(&mut packet, data)?;
    let n = tun
        .async_io(tokio::io::Interest::WRITABLE, |mut fd| fd.write(&packet))
        .await?;
    ensure!(n == packet.len(), "short UDP write");
    Ok(())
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
