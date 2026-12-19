use anyhow::{Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use std::{collections::HashMap, net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpStream, UdpSocket},
    sync::mpsc,
    task::JoinSet,
    time::timeout,
};
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};

#[cfg(feature = "client")]
pub mod client;
pub mod logging;
pub mod server;
#[cfg(feature = "webvpn")]
pub mod webvpn;
const HELLO: &[u8] = b"SZUT-LINK/1";
const TCP: u8 = 1;
const UDP: u8 = 2;
const DATA: u8 = 3;
const FIN: u8 = 4;
const CLOSE: u8 = 5;
const READY: u8 = 6;
const CREDIT: u8 = 7;
const ECHO: u8 = 8;
const DISCOVER: u8 = 9;
const RESPONSE: u8 = 10;
const WINDOW: usize = 16;
type Payload = tokio_tungstenite::tungstenite::Bytes;

fn queue_capacity() -> usize {
    #[cfg(feature = "bench-netns")]
    if std::env::var("SZUT_BENCH_QUEUE").as_deref() == Ok("128") {
        return 128;
    }
    32
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Block {
    Small,
    Medium,
    Large,
}

impl Block {
    fn size(self) -> usize {
        match self {
            Self::Small => 16384,
            Self::Medium => 32768,
            Self::Large => 65536,
        }
    }

    fn hello(self) -> Message {
        Message::binary(match self {
            Self::Small => HELLO,
            Self::Medium => b"SZUT-LINK/1:32",
            Self::Large => b"SZUT-LINK/1:64",
        })
    }
}

type Out = mpsc::Sender<Message>;
type Inbox = mpsc::Receiver<(u8, Payload)>;
type Flows = HashMap<u32, mpsc::Sender<(u8, Payload)>>;

// The server echoes only supported read sizes. A session cannot change its size later.
async fn handshake<S: AsyncRead + AsyncWrite + Unpin>(
    ws: &mut WebSocketStream<S>,
    request: Option<Block>,
) -> Result<Block> {
    if let Some(block) = request {
        ws.send(block.hello()).await?;
    }
    let msg = timeout(Duration::from_secs(10), ws.next())
        .await?
        .ok_or_else(|| anyhow::anyhow!("peer closed during handshake"))??;
    let selected = [Block::Small, Block::Medium, Block::Large]
        .into_iter()
        .find(|b| msg == b.hello())
        .ok_or_else(|| anyhow::anyhow!("unsupported protocol"))?;
    if let Some(block) = request {
        ensure!(selected == block, "node did not accept requested read size");
    } else {
        ws.send(selected.hello()).await?;
    }
    Ok(selected)
}

async fn send(out: &Out, kind: u8, id: u32, data: &[u8]) -> Result<()> {
    let mut buf = Vec::with_capacity(5 + data.len());
    buf.push(kind);
    buf.extend_from_slice(&id.to_be_bytes());
    buf.extend_from_slice(data);
    out.send(Message::binary(buf)).await?;
    Ok(())
}

async fn tcp<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    block: Block,
    id: u32,
    mut rx: Inbox,
    out: &Out,
) -> Result<()> {
    let (mut read, mut write) = tokio::io::split(stream);
    let credits = tokio::sync::Semaphore::new(WINDOW);
    let upload = async {
        let mut buf = vec![0; block.size()];
        loop {
            credits.acquire().await?.forget();
            let n = read.read(&mut buf).await?;
            if n == 0 {
                return send(out, FIN, id, &[]).await;
            }
            send(out, DATA, id, &buf[..n]).await?;
        }
    };
    tokio::pin!(upload);
    let (mut sent_fin, mut received_fin) = (false, false);
    while !(sent_fin && received_fin) {
        tokio::select! {
            result=&mut upload,if !sent_fin=>{result?;sent_fin=true;}
            packet=rx.recv()=>match packet{
                Some((DATA,data)) if !received_fin=>{
                    write.write_all(&data).await?;
                    send(out,CREDIT,id,&[]).await?;
                }
                Some((CREDIT,_)) if credits.available_permits()<WINDOW=>credits.add_permits(1),
                Some((FIN,_)) if !received_fin=>{write.shutdown().await?;received_fin=true;}
                _=>bail!("flow aborted")
            }
        }
    }
    Ok(())
}

fn register(flows: &mut Flows, id: u32) -> Inbox {
    let (tx, rx) = mpsc::channel(2 * WINDOW + 3);
    flows.insert(id, tx);
    rx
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

struct Incoming {
    id: u32,
    op: u8,
    data: Payload,
}

async fn transport<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    ws: WebSocketStream<S>,
    mut outgoing: mpsc::Receiver<Message>,
    incoming: mpsc::Sender<Incoming>,
    write_timeout: Duration,
) -> Result<()> {
    let (mut writer, mut reader) = ws.split();
    #[cfg(feature = "bench-netns")]
    let copy = std::env::var_os("SZUT_BENCH_COPY").is_some();
    #[cfg(not(feature = "bench-netns"))]
    let copy = true;
    let write = async {
        while let Some(msg) = outgoing.recv().await {
            timeout(write_timeout, writer.send(msg)).await??;
        }
        Ok::<_, anyhow::Error>(())
    };
    let read = async {
        while let Some(msg) = reader.next().await {
            let frame = match msg? {
                Message::Binary(buf) => {
                    ensure!((5..=65541).contains(&buf.len()), "invalid message size");
                    let id = u32::from_be_bytes(buf[1..5].try_into()?);
                    ensure!(id != 0, "invalid flow id");
                    Incoming {
                        id,
                        op: buf[0],
                        data: if copy {
                            buf[5..].to_vec().into()
                        } else {
                            buf.slice(5..)
                        },
                    }
                }
                Message::Close(_) => {
                    let _ = reader.next().await;
                    break;
                }
                Message::Pong(_) => Incoming {
                    id: 0,
                    op: 0,
                    data: Payload::new(),
                },
                Message::Ping(_) => continue,
                _ => bail!("unexpected frame"),
            };
            incoming.send(frame).await?;
        }
        Ok::<_, anyhow::Error>(())
    };

    tokio::select! {r=write=>r,r=read=>r}
}

async fn dispatch(flows: &mut Flows, frame: Incoming, out: &Out) -> Result<()> {
    let Incoming { id, op, data } = frame;
    if op == CLOSE {
        flows.remove(&id);
        return Ok(());
    }
    if let Some(channel) = flows.get(&id)
        && channel.try_send((op, data)).is_err()
    {
        flows.remove(&id);
        send(out, CLOSE, id, &[]).await?;
    }
    Ok(())
}

type Jobs = JoinSet<(u32, Result<()>)>;
async fn finish(
    jobs_result: Result<(u32, Result<()>), tokio::task::JoinError>,
    flows: &mut Flows,
    out: &Out,
) -> Result<u32> {
    let (id, _) = jobs_result?;
    if flows.remove(&id).is_some() {
        send(out, CLOSE, id, &[]).await?;
    }
    Ok(id)
}

#[cfg(test)]
mod negotiation_tests {
    use super::*;
    use tokio_tungstenite::tungstenite::protocol::Role;

    #[tokio::test]
    async fn negotiated_blocks_round_trip() {
        for block in [Block::Small, Block::Medium, Block::Large] {
            let (a, b) = tokio::io::duplex(128 * 1024);
            let mut client = WebSocketStream::from_raw_socket(a, Role::Client, None).await;
            let mut server = WebSocketStream::from_raw_socket(b, Role::Server, None).await;
            let pair = tokio::try_join!(
                handshake(&mut client, Some(block)),
                handshake(&mut server, None)
            )
            .unwrap();
            assert_eq!(pair, (block, block));
            let (out, queue) = mpsc::channel(2);
            let (tx, mut incoming) = mpsc::channel(2);
            let task = tokio::spawn(transport(server, queue, tx, Duration::from_secs(2)));
            let mut data = vec![DATA, 0, 0, 0, 1];
            data.resize(block.size() + 5, 42);
            client.send(Message::binary(data)).await.unwrap();
            let received = timeout(Duration::from_secs(2), incoming.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(received.data.len(), block.size());
            assert!(received.data.iter().all(|b| *b == 42));
            drop(out);
            task.await.unwrap().unwrap();
        }
    }

    #[tokio::test]
    async fn reject_unknown_size() {
        let (a, b) = tokio::io::duplex(1024);
        let mut client = WebSocketStream::from_raw_socket(a, Role::Client, None).await;
        let mut server = WebSocketStream::from_raw_socket(b, Role::Server, None).await;
        client
            .send(Message::binary(b"SZUT-LINK/1:128".as_slice()))
            .await
            .unwrap();
        assert!(handshake(&mut server, None).await.is_err());
    }
}
