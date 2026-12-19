use super::*;
use crate::logging;
use std::net::{IpAddr, Ipv4Addr};
use tokio::net::{TcpListener, UdpSocket};
use tokio_tungstenite::accept_async;

fn unicast(ip: Ipv4Addr) -> bool {
    !ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast()
}

// Linux ping sockets validate the responder and assign their own identifier.
async fn echo(data: Payload, id: u32, out: &Out) -> Result<()> {
    use socket2::{Domain, Protocol, Socket, Type};
    ensure!(
        (12..=1404).contains(&data.len()) && data[4..6] == [8, 0],
        "bad echo"
    );
    let target = Ipv4Addr::new(data[0], data[1], data[2], data[3]);
    ensure!(unicast(target), "invalid ping target");
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::ICMPV4))?;
    socket.set_nonblocking(true)?;
    let socket = UdpSocket::from_std(socket.into())?;
    socket.connect((target, 0)).await?;
    socket.send(&data[4..]).await?;
    let mut reply = [0; 1400];
    let n = timeout(Duration::from_secs(5), socket.recv(&mut reply)).await??;
    ensure!(
        n == data.len() - 4 && reply[..2] == [0, 0] && reply[6..n] == data[10..],
        "unexpected echo"
    );
    send(out, ECHO, id, &[]).await
}

fn keepalive(stream: &TcpStream) -> std::io::Result<()> {
    // Reap a vanished TCP peer without treating a quiet application as dead.
    let probes = socket2::TcpKeepalive::new().with_time(Duration::from_secs(120));
    #[cfg(any(target_os = "linux", windows))]
    let probes = probes.with_interval(Duration::from_secs(15));
    socket2::SockRef::from(stream).set_tcp_keepalive(&probes)
}

async fn session(stream: TcpStream, idle: Duration) -> Result<()> {
    stream.set_nodelay(true)?;
    keepalive(&stream)?;
    let mut ws = timeout(Duration::from_secs(10), accept_async(stream)).await??;
    let block = handshake(&mut ws, None).await?;
    let (out, queue) = mpsc::channel(queue_capacity());
    let (tx, mut frames) = mpsc::channel(queue_capacity());
    let mut flows = Flows::new();
    let mut jobs = JoinSet::new();
    let mut echoes = JoinSet::new();
    let mut commands = Commands::new(&out);
    let slot = out.reserve();
    tokio::pin!(slot);
    let mut network = JoinSet::new();
    network.spawn(transport(ws, queue, tx, Duration::from_secs(60)));

    let mut last = 0;
    loop {
        tokio::select! {
            Some(r)=network.join_next()=>return r?,
            permit=&mut slot, if commands.waiting()=>{
                commands.flush_one(permit?);
                slot.set(out.reserve());
            }
            Some(done)=jobs.join_next()=>{
                let (id, result)=done?;
                finish(id,result,&mut flows,&mut commands)?;
            }
            Some(done)=echoes.join_next()=>{let _=done?;}
            Some(frame)=frames.recv()=>{
                if frame.id==0{continue;}
                if matches!(frame.op,TCP|UDP|ECHO){
                    let Incoming{id,op,data}=frame;
                    ensure!(id>last,"reused flow ID");
                    last=id;
                    if op==ECHO{
                        #[cfg(feature="bench-netns")]
                        ensure!(std::env::var_os("SZUT_BENCH_HOST").is_none(),"outside test fixture");
                        if echoes.len()<512{
                            let writer=out.clone();
                            echoes.spawn(async move{echo(data,id,&writer).await});
                        }
                        continue;
                    }
                    let addr:SocketAddr=std::str::from_utf8(&data)?.parse()?;
                    if addr.port()==0 || !matches!(addr.ip(), IpAddr::V4(ip) if unicast(ip)) {
                        commands.close(id)?;
                        continue;
                    }
                    #[cfg(feature="bench-netns")]
                    if let Ok(host)=std::env::var("SZUT_BENCH_HOST"){
                        ensure!(addr.ip().to_string()==host && matches!((op,addr.port()),(TCP,35000)|(UDP,35001)),"outside test fixture");
                    }
                    let rx=register(&mut flows,id,op);
                    let writer=out.clone();
                    jobs.spawn(async move{(id,serve_flow(block,addr,op,id,rx,&writer,idle).await)});
                }else if matches!(frame.op,DATA|CLOSE|FIN|CREDIT){
                    dispatch(&mut flows,frame,&mut commands)?;
                }
            }
        }
    }
}

async fn accept_next<T, F: Future<Output = std::io::Result<T>>>(
    mut accept: impl FnMut() -> F,
) -> T {
    let mut failures = 0u32;
    loop {
        match accept().await {
            Ok(accepted) => return accepted,
            Err(e) => {
                failures = failures.saturating_add(1);
                if failures.is_power_of_two() {
                    logging::log(&format!("Accept failed ({failures}): {e}, retrying"));
                }
                // Avoid spinning on persistent errors such as exhausted FDs.
                let delay = 25u64 << failures.saturating_sub(1).min(6);
                tokio::time::sleep(Duration::from_millis(delay)).await;
            }
        }
    }
}

pub async fn run(config: crate::config::Server) -> Result<()> {
    let listener = TcpListener::bind(config.listen).await?;
    logging::log(&format!("Listening on {}", listener.local_addr()?));
    let idle = Duration::from_secs(config.udp_idle_secs);
    loop {
        let (stream, peer) = accept_next(|| listener.accept()).await;
        tokio::spawn(async move {
            logging::log(&format!("Connected {peer}"));
            if let Err(error) = session(stream, idle).await {
                logging::log(&format!("{peer} {error}"));
            }
        });
    }
}

// Until READY the only valid peer action is cancellation. A dropped sender
// must interrupt both a slow connect and a READY waiting for writer capacity.
async fn open_tcp<T>(
    dial: impl Future<Output = std::io::Result<T>>,
    id: u32,
    rx: &mut Inbox,
    out: &Out,
) -> Result<Option<T>> {
    tokio::select! {
        biased;
        _ = rx.recv() => Ok(None),
        result = async {
            let stream = timeout(Duration::from_secs(10), dial).await??;
            send(out, READY, id, &[]).await?;
            Ok(Some(stream))
        } => result,
    }
}

// Only hold the scratch buffer while copying a ready datagram into its frame.
// Idle mappings (including node probes) need no 64 KiB allocation each.
thread_local! {
    static UDP_BUFFER: std::cell::RefCell<Vec<u8>> = std::cell::RefCell::new(vec![0; 65535]);
}

async fn serve_flow(
    block: Block,
    addr: SocketAddr,
    op: u8,
    id: u32,
    mut rx: Inbox,
    out: &Out,
    idle: Duration,
) -> Result<()> {
    if op == TCP {
        let dial = async {
            let stream = TcpStream::connect(addr).await?;
            stream.set_nodelay(true)?;
            keepalive(&stream)?;
            Ok(stream)
        };
        let Some(stream) = open_tcp(dial, id, &mut rx, out).await? else {
            return Ok(());
        };
        return tcp(stream, block, id, rx, out).await;
    }
    let socket = UdpSocket::bind("0.0.0.0:0").await?;
    socket.connect(addr).await?;
    send(out, READY, id, &[]).await?;
    loop {
        tokio::select! {
            packet=rx.recv()=>match packet{
                Some((DATA,data))=>{socket.send(&data).await?;}
                _=>return Ok(())
            },
            ready=socket.readable()=>{
                ready?;
                let reply = UDP_BUFFER.with_borrow_mut(|buf| {
                    socket.try_recv(buf).map(|n| packet(DATA, id, &buf[..n]))
                });
                match reply {
                    Ok(frame) => out.send(frame).await?,
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {},
                    Err(e) => return Err(e.into()),
                }
            }
            _=tokio::time::sleep(idle)=>return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn transient_accept_failure_does_not_end_the_listener() {
        let mut attempts = 0;
        let accepted = accept_next(|| {
            attempts += 1;
            std::future::ready(if attempts == 1 {
                Err(std::io::ErrorKind::ConnectionAborted.into())
            } else {
                Ok(42)
            })
        })
        .await;
        assert_eq!((attempts, accepted), (2, 42));
    }

    #[tokio::test]
    async fn closing_before_or_during_dial_never_sends_ready() -> Result<()> {
        let (out, mut queue) = mpsc::channel(1);
        let (tx, mut rx) = mpsc::channel(1);
        drop(tx);
        let never_dial = async { panic!("cancelled flow dialled") };
        assert!(
            open_tcp::<()>(never_dial, 1, &mut rx, &out)
                .await?
                .is_none()
        );
        let (tx, mut rx) = mpsc::channel(1);
        let dial = open_tcp::<()>(std::future::pending(), 2, &mut rx, &out);
        tokio::pin!(dial);
        assert!(futures_util::poll!(&mut dial).is_pending());
        drop(tx);
        assert!(timeout(Duration::from_secs(1), dial).await??.is_none());
        assert!(queue.is_empty());

        send(&out, DATA, 5, b"full").await?;
        let (tx, mut rx) = mpsc::channel(1);
        let ready = open_tcp(std::future::ready(Ok(())), 3, &mut rx, &out);
        tokio::pin!(ready);
        assert!(futures_util::poll!(&mut ready).is_pending());
        drop(tx);
        assert!(timeout(Duration::from_secs(1), ready).await??.is_none());
        assert_eq!(queue.try_recv()?.msg.into_data()[0], DATA);
        assert!(queue.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn accepted_socket_enables_tcp_keepalive() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let _peer = TcpStream::connect(listener.local_addr()?).await?;
        let (stream, _) = listener.accept().await?;
        keepalive(&stream)?;
        assert!(socket2::SockRef::from(&stream).keepalive()?);
        Ok(())
    }

    #[test]
    fn only_unicast_targets() {
        for ip in [
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::BROADCAST,
            Ipv4Addr::new(239, 1, 1, 1),
        ] {
            assert!(!unicast(ip));
        }
        assert!(unicast(Ipv4Addr::LOCALHOST));
        assert!(unicast(Ipv4Addr::new(192, 0, 2, 1)));
    }
}
