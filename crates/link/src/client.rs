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
    pub mode: Mode,
    #[serde(skip)]
    low_latency: bool,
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
#[derive(Clone, Copy, Deserialize, Debug, Default, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    #[default]
    Single,
    Split,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            nodes: vec![],
            mode: Mode::default(),
            low_latency: false,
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
    pub fn enable_low_latency(&mut self) {
        self.low_latency = true;
        self.mode = Mode::Split;
    }
    fn block(&self) -> Block {
        #[cfg(feature = "bench-netns")]
        match std::env::var("SZUT_BENCH_BLOCK").as_deref() {
            Ok("16") => return Block::Small,
            Ok("32") => return Block::Medium,
            Ok("64") => return Block::Large,
            _ => {}
        }
        if self.low_latency {
            Block::Small
        } else {
            Block::Large
        }
    }
    pub fn description(&self) -> String {
        format!(
            "{} / {:?} / {} KiB",
            if self.low_latency {
                "low latency"
            } else {
                "standard"
            },
            self.mode,
            self.block().size() / 1024
        )
    }

    pub fn parse(input: &str) -> Result<Self> {
        let config: Self = toml::from_str(input)?;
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

async fn connect_session(
    config: &Config,
    node: &Node,
    cookie: &str,
) -> Result<(Socket, Option<Socket>)> {
    Ok(match config.mode {
        Mode::Single => (connect(node, cookie, config.block()).await?, None),
        Mode::Split => {
            let (tcp, udp) = tokio::try_join!(
                connect(node, cookie, config.block()),
                connect(node, cookie, config.block())
            )?;
            (tcp, Some(udp))
        }
    })
}

pub async fn probe(config: &Config, node: &Node, cookie: &str) -> Result<()> {
    let (mut tcp, udp) = connect_session(config, node, cookie).await?;
    if let Some(mut udp) = udp {
        tokio::try_join!(tcp.close(None), udp.close(None))?;
    } else {
        tcp.close(None).await?;
    }
    Ok(())
}

pub async fn run(
    config: &Config,
    node: &Node,
    latest: &tokio::sync::watch::Receiver<String>,
    retry: &mpsc::Sender<()>,
    mut stop: tokio::sync::oneshot::Receiver<()>,
) -> Result<()> {
    let cookie = latest.borrow().clone();
    let (ws, extra) = connect_session(config, node, &cookie).await?;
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
    if let Some(second) = &extra {
        ensure!(
            second.get_ref().get_ref().peer_addr()?.ip() == peer,
            "node address changed during handshake"
        );
    }
    let tun = create_tun(config, peer)?;
    logging::log(&format!("Tunnel ready ({})", config.description()));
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
    let (shutdown, stopping) = tokio::sync::watch::channel(false);
    let session = Session {
        stopping,
        recovering: std::sync::atomic::AtomicBool::new(false),
        config,
        node,
        latest,
        retry,
        peer,
        tun: &tun,
    };
    let lanes = async {
        if let Some(second) = extra {
            let mut no_udp = futures_util::stream::pending();
            let mut no_tcp = futures_util::stream::pending();
            tokio::try_join!(
                session.supervise("TCP", ws, &mut listener, &mut no_udp),
                session.supervise("UDP", second, &mut no_tcp, &mut datagrams)
            )?;
            Ok(())
        } else {
            session.serve(ws, &mut listener, &mut datagrams).await
        }
    };
    tokio::pin!(lanes);
    tokio::select! {
        _=&mut stop=>{
            shutdown.send_replace(true);
            let _=timeout(Duration::from_secs(2),&mut lanes).await;
            return Ok(());
        },
        r=runner.unwrap()=>r?,
        r=receive=>r?,
        r=transmit=>r?,
        r=&mut lanes=>return r,
    }
    bail!("TUN stopped")
}

struct Session<'a> {
    stopping: tokio::sync::watch::Receiver<bool>,
    recovering: std::sync::atomic::AtomicBool,
    config: &'a Config,
    node: &'a Node,
    latest: &'a tokio::sync::watch::Receiver<String>,
    retry: &'a mpsc::Sender<()>,
    peer: std::net::Ipv4Addr,
    tun: &'a AsyncFd<File>,
}

type Accepted = (netstack_smoltcp::TcpStream, SocketAddr, SocketAddr);
type Datagram = (Vec<u8>, SocketAddr, SocketAddr);

impl Session<'_> {
    async fn supervise(
        &self,
        name: &str,
        mut ws: Socket,
        listener: &mut (impl futures_util::Stream<Item = Accepted> + Unpin),
        datagrams: &mut (impl futures_util::Stream<Item = Datagram> + Unpin),
    ) -> Result<()> {
        let mut delay = 1;
        loop {
            let start = std::time::Instant::now();
            let failure = self.serve(ws, listener, datagrams).await;
            if *self.stopping.borrow() {
                return Ok(());
            }
            // If both sockets fail, release the routes and use the outer backoff.
            ensure!(
                !self
                    .recovering
                    .swap(true, std::sync::atomic::Ordering::Relaxed),
                "both transports offline"
            );
            if start.elapsed().as_secs() >= 30 {
                delay = 1;
            }
            if let Err(error) = failure {
                logging::log(&format!("{name} disconnected: {error}"));
            }
            let _ = self.retry.try_send(());
            let reconnect = async {
                loop {
                    tokio::time::sleep(Duration::from_secs(delay)).await;
                    delay = (delay * 2).min(30);
                    let cookie = self.latest.borrow().clone();
                    match connect(self.node, &cookie, self.config.block()).await {
                        Ok(socket) => return socket,
                        Err(error) => {
                            logging::log(&format!("{name} retry failed: {error}"));
                            let _ = self.retry.try_send(());
                        }
                    }
                }
            };
            tokio::pin!(reconnect);
            // Keep draining the failed protocol so the shared stack cannot stall.
            let mut stop = self.stopping.clone();
            ws = loop {
                tokio::select! {
                    _=stop.changed()=>return Ok(()),
                    socket=&mut reconnect=>break socket,
                    Some(_)=listener.next()=>{},
                    Some(_)=datagrams.next()=>{},
                }
            };
            ensure!(
                ws.get_ref().get_ref().peer_addr()?.ip() == self.peer,
                "node address changed, rebuilding routes"
            );
            self.recovering
                .store(false, std::sync::atomic::Ordering::Relaxed);
            logging::log(&format!("{name} reconnected"));
        }
    }

    async fn serve(
        &self,
        ws: Socket,
        listener: &mut (impl futures_util::Stream<Item = Accepted> + Unpin),
        datagrams: &mut (impl futures_util::Stream<Item = Datagram> + Unpin),
    ) -> Result<()> {
        let config = self.config;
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
        let mut stop = self.stopping.clone();
        loop {
            tokio::select! {
                _=stop.changed()=>{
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
                    let block=config.block();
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
                            DATA=>{last_seen.insert(frame.id,std::time::Instant::now());reply_udp(self.tun,dest,src,&frame.data).await?;}
                            CLOSE=>{addresses.remove(&frame.id);udp_ids.remove(&(src,dest));last_seen.remove(&frame.id);}
                            _=>{}
                        }
                    }else{dispatch(&mut flows,frame,&out).await?;}
                }
            }
        }
    }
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
    fn low_latency_only_applies_to_current_run() {
        let node = "[[nodes]]\nname='test'\naddress='192.0.2.1'";
        let mut cfg = Config::parse(node).unwrap();
        assert_eq!(cfg.mode, Mode::Single);
        assert_eq!(cfg.block(), Block::Large);
        cfg.enable_low_latency();
        assert_eq!(cfg.mode, Mode::Split);
        assert_eq!(cfg.block(), Block::Small);
        assert!(!Config::parse(node).unwrap().low_latency);
        assert_eq!(
            Config::parse(&format!("mode='split'\n{node}"))
                .unwrap()
                .mode,
            Mode::Split
        );
        assert_eq!(
            Config::parse(&format!("mode='single'\n{node}"))
                .unwrap()
                .mode,
            Mode::Single
        );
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
