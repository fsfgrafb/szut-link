use super::*;
use crate::logging;
use tokio::net::TcpListener;
use tokio::net::UdpSocket;
use tokio_tungstenite::accept_async;

// Linux ping sockets validate the responder and assign their own identifier.
async fn echo(data: Payload, id: u32, out: &Out) -> Result<()> {
    use socket2::{Domain, Protocol, Socket, Type};
    ensure!(
        (12..=1404).contains(&data.len()) && data[4..6] == [8, 0],
        "bad echo"
    );
    let target = std::net::Ipv4Addr::new(data[0], data[1], data[2], data[3]);
    ensure!(
        !target.is_multicast() && !target.is_broadcast(),
        "invalid ping target"
    );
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

async fn session(stream: TcpStream, idle: Duration) -> Result<()> {
    stream.set_nodelay(true)?;
    let mut ws = timeout(Duration::from_secs(10), accept_async(stream)).await??;
    let block = handshake(&mut ws, None).await?;
    let (out, queue) = mpsc::channel(queue_capacity());
    let (tx, mut frames) = mpsc::channel(queue_capacity());
    let mut flows = Flows::new();
    let mut jobs = Jobs::new();
    let mut network = JoinSet::new();
    network.spawn(transport(ws, queue, tx, Duration::from_secs(60)));

    let mut last = 0;
    loop {
        tokio::select! {
            Some(r)=network.join_next()=>return r?,
            Some(done)=jobs.join_next()=>{finish(done,&mut flows,&out).await?;}
            Some(frame)=frames.recv()=>{
                if frame.id==0{continue;}
                if matches!(frame.op,TCP|UDP|DISCOVER|ECHO){
                    let Incoming{id,op,data}=frame;
                    ensure!(id>last,"reused flow ID");
                    last=id;
                    if op==ECHO{
                        #[cfg(feature="bench-netns")]
                        ensure!(std::env::var_os("SZUT_BENCH_HOST").is_none(),"outside test fixture");
                        if jobs.len()<512{
                            let writer=out.clone();
                            jobs.spawn(async move{(id,echo(data,id,&writer).await)});
                        }
                        continue;
                    }
                    let addr:SocketAddr=std::str::from_utf8(&data)?.parse()?;
                    ensure!(addr.is_ipv4() && addr.port()!=0,"bad target");
                    #[cfg(feature="bench-netns")]
                    if let Ok(host)=std::env::var("SZUT_BENCH_HOST"){
                        ensure!(addr.ip().to_string()==host && matches!((op,addr.port()),(TCP,35000)|(UDP,35001)),"outside test fixture");
                    }
                    let rx=register(&mut flows,id);
                    let writer=out.clone();
                    jobs.spawn(async move{(id,serve_flow(block,addr,op,id,rx,&writer,idle).await)});
                }else{dispatch(&mut flows,frame,&out).await?;}
            }
        }
    }
}

pub async fn run(config: crate::config::Server) -> Result<()> {
    let listener = TcpListener::bind(config.listen).await?;
    logging::log(&format!("Listening on {}", listener.local_addr()?));
    let idle = Duration::from_secs(config.udp_idle_secs);
    loop {
        let (stream, peer) = listener.accept().await?;
        tokio::spawn(async move {
            logging::log(&format!("Connected {peer}"));
            if let Err(error) = session(stream, idle).await {
                logging::log(&format!("{peer} {error}"));
            }
        });
    }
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
        let stream = timeout(Duration::from_secs(10), TcpStream::connect(addr)).await??;
        stream.set_nodelay(true)?;
        send(out, READY, id, &[]).await?;
        return tcp(stream, block, id, rx, out).await;
    }
    let socket = UdpSocket::bind("0.0.0.0:0").await?;
    if op == DISCOVER {
        socket.set_broadcast(true)?;
        socket.set_multicast_ttl_v4(1)?;
        let mut buf = vec![0; 65535];
        loop {
            tokio::select! {
                packet=rx.recv()=>match packet{
                    Some((DATA,data))=>{socket.send_to(&data,addr).await?;}
                    _=>return Ok(())
                },
                received=socket.recv_from(&mut buf[6..])=>{
                    let (len,peer)=received?;
                    if let SocketAddr::V4(peer)=peer{
                        buf[..4].copy_from_slice(&peer.ip().octets());
                        buf[4..6].copy_from_slice(&peer.port().to_be_bytes());
                        send(out,RESPONSE,id,&buf[..6+len]).await?;
                    }
                },
                _=tokio::time::sleep(idle)=>return Ok(()),
            }
        }
    }
    socket.connect(addr).await?;
    send(out, READY, id, &[]).await?;
    let mut buf = vec![0; 65535];
    loop {
        tokio::select! {
            packet=rx.recv()=>match packet{
                Some((DATA,data))=>{socket.send(&data).await?;}
                _=>return Ok(())
            },
            n=socket.recv(&mut buf)=>send(out,DATA,id,&buf[..n?]).await?,
            _=tokio::time::sleep(idle)=>return Ok(()),
        }
    }
}
