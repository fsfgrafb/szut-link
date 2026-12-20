use anyhow::{Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use std::{collections::HashMap, net::SocketAddr, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    sync::mpsc,
    task::JoinSet,
    time::timeout,
};
use tokio_tungstenite::{WebSocketStream, tungstenite::Message};

#[cfg(feature = "client")]
#[path = "../client/mod.rs"]
pub mod client;
#[cfg(feature = "server")]
#[path = "../server/mod.rs"]
pub mod server;
const HELLO: &[u8] = b"SZUT-LINK/1";
const TCP: u8 = 1;
const UDP: u8 = 2;
const DATA: u8 = 3;
const FIN: u8 = 4;
const CLOSE: u8 = 5;
// An empty CLOSE remains a normal UDP shutdown. Older peers ignore the body.
const UDP_ERROR: &[u8] = b"error";
const READY: u8 = 6;
const CREDIT: u8 = 7;
const ECHO: u8 = 8;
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

mod queue;
use queue::*;
type Inbox = mpsc::Receiver<(u8, Payload)>;
struct Flow {
    kind: u8,
    dropped: u32,
    sender: mpsc::Sender<(u8, Payload)>,
}
type Flows = HashMap<u32, Flow>;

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
    // A slow local reader or a pending shutdown must not block reverse traffic,
    // its CREDITs or an abort. The peer can have at most WINDOW DATA in flight.
    let (to_writer, mut packets) = mpsc::channel::<(u8, Payload)>(WINDOW + 1);
    let download = async {
        while let Some((op, data)) = packets.recv().await {
            if op == FIN {
                write.shutdown().await?;
                return Ok::<_, anyhow::Error>(());
            }
            write.write_all(&data).await?;
            send(out, CREDIT, id, &[]).await?;
        }
        bail!("flow aborted")
    };
    tokio::pin!(upload, download);
    let (mut sent_fin, mut queued_fin, mut drained) = (false, false, false);
    while !(sent_fin && drained) {
        tokio::select! {
            result = &mut upload, if !sent_fin => { result?; sent_fin = true; }
            result = &mut download, if !drained => { result?; drained = true; }
            // CLOSE after both FINs is normal. Drain pending DATA before returning.
            packet = rx.recv(), if !(sent_fin && queued_fin) => match packet {
                Some((op @ (DATA | FIN), data)) if !queued_fin => {
                    queued_fin = op == FIN;
                    ensure!(to_writer.try_send((op, data)).is_ok(), "TCP window exceeded");
                }
                Some((CREDIT, _)) if credits.available_permits() < WINDOW => credits.add_permits(1),
                _ => bail!("flow aborted"),
            }
        }
    }
    Ok(())
}

fn register(flows: &mut Flows, id: u32, kind: u8) -> Inbox {
    let (sender, rx) = mpsc::channel(2 * WINDOW + 3);
    flows.insert(
        id,
        Flow {
            kind,
            dropped: 0,
            sender,
        },
    );
    rx
}

struct Incoming {
    id: u32,
    op: u8,
    data: Payload,
}

async fn transport<S: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    ws: WebSocketStream<S>,
    mut outgoing: mpsc::Receiver<Outbound>,
    incoming: mpsc::Sender<Incoming>,
    write_timeout: Duration,
) -> Result<()> {
    let (mut writer, mut reader) = ws.split();
    #[cfg(feature = "bench-netns")]
    let copy = std::env::var_os("SZUT_BENCH_COPY").is_some();
    #[cfg(not(feature = "bench-netns"))]
    let copy = true;
    let write = async {
        while let Some(Outbound { msg, sent }) = outgoing.recv().await {
            let closing = msg.is_close();
            timeout(write_timeout, writer.send(msg)).await??;
            if let Some(sent) = sent {
                let _ = sent.set(std::time::Instant::now());
            }
            if closing {
                break;
            }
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

fn dispatch(flows: &mut Flows, frame: Incoming, commands: &mut Commands) -> Result<()> {
    let Incoming { id, op, data } = frame;
    if op == CLOSE {
        flows.remove(&id);
        return Ok(());
    }
    if let Some(flow) = flows.get_mut(&id) {
        match flow.sender.try_send((op, data)) {
            Ok(()) => {}
            // Drop only the excess datagram. Rebinding changes the source port.
            Err(mpsc::error::TrySendError::Full(_)) if flow.kind == UDP && op == DATA => {
                flow.dropped = flow.dropped.saturating_add(1);
                // Report the first loss and subsequent doublings, never every packet.
                if flow.dropped.is_power_of_two() {
                    crate::logging::log(&format!(
                        "UDP flow {id} queue full, dropped {} datagrams so far",
                        flow.dropped
                    ));
                }
            }
            Err(_) => {
                flows.remove(&id);
                commands.close(id)?;
            }
        }
    }
    Ok(())
}

fn finish(id: u32, result: Result<()>, flows: &mut Flows, commands: &mut Commands) -> Result<()> {
    if let Some(flow) = flows.remove(&id) {
        if let Err(e) = result {
            commands.failed(flow.kind, id, &e);
            if flow.kind == UDP {
                return commands.post(packet(CLOSE, id, UDP_ERROR));
            }
        }
        commands.close(id)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_tungstenite::tungstenite::protocol::Role;

    fn frame(op: u8, data: &'static [u8]) -> Incoming {
        Incoming {
            id: 1,
            op,
            data: data.into(),
        }
    }

    #[tokio::test]
    async fn saturated_writer_keeps_reading_and_preserves_control_order() -> Result<()> {
        timeout(Duration::from_secs(2), async {
            let (a, b) = tokio::io::duplex(128);
            let mut peer = WebSocketStream::from_raw_socket(a, Role::Client, None).await;
            let socket = WebSocketStream::from_raw_socket(b, Role::Server, None).await;
            let (out, queue) = mpsc::channel(1);
            let (tx, mut received) = mpsc::channel(1);
            let mut commands = Commands::new(&out);
            send(&out, DATA, 1, &[1; 1024]).await?;
            let stamp = Stamp::default();
            let mut probe = packet(UDP, 2, b"127.0.0.1:9");
            probe.sent = Some(stamp.clone());
            commands.post(probe)?;
            commands.close(1)?;
            assert!(commands.waiting());
            let task = tokio::spawn(transport(socket, queue, tx, Duration::from_secs(3)));
            commands.flush_one(out.reserve().await?);
            // The DATA frame cannot fit in the duplex pipe. Incoming frames
            // must still be processed, and the queued probe has no deadline.
            peer.send(Message::binary([CREDIT, 0, 0, 0, 1].as_slice()))
                .await?;
            assert_eq!(received.recv().await.unwrap().op, CREDIT);
            assert!(stamp.get().is_none());
            assert_eq!(peer.next().await.unwrap()?.into_data()[0], DATA);
            commands.flush_one(out.reserve().await?);
            assert!(!commands.waiting());
            assert_eq!(peer.next().await.unwrap()?.into_data()[0], UDP);
            assert_eq!(peer.next().await.unwrap()?.into_data()[0], CLOSE);
            assert!(stamp.get().is_some());
            drop(commands);
            drop(out);
            task.await??;
            Ok::<_, anyhow::Error>(())
        })
        .await?
    }

    #[cfg(feature = "client")]
    #[tokio::test]
    async fn full_udp_queue_never_opens_a_mapping_without_its_payload() -> Result<()> {
        let (out, mut queue) = mpsc::channel(1);
        let mut commands = Commands::new(&out);
        let target = Some("192.0.2.1:9000".parse()?);
        send(&out, DATA, 1, b"busy").await?;
        commands.post(packet(TCP, 2, b"192.0.2.1:80"))?;
        assert!(commands.datagram(3, target, b"")?);
        assert!(!commands.datagram(4, target, b"lost")?);
        assert!(commands.datagram(3, None, b"last")?);
        assert!(!commands.datagram(3, None, b"lost")?);
        commands.close(3)?;
        queue.try_recv()?;
        for (op, id) in [(TCP, 2), (UDP, 3), (DATA, 3), (DATA, 3), (CLOSE, 3)] {
            commands.flush_one(out.try_reserve()?);
            let data = queue.try_recv()?.msg.into_data();
            assert_eq!(&data[..5], &[op, 0, 0, 0, id]);
        }
        assert!(!commands.waiting());
        assert!(commands.datagram(1, None, b"next")?);
        assert_eq!(&queue.try_recv()?.msg.into_data()[5..], b"next");
        Ok(())
    }

    #[tokio::test]
    async fn udp_close_marks_only_socket_errors() -> Result<()> {
        let (tx, mut out) = mpsc::channel(2);
        let mut commands = Commands::new(&tx);
        let mut flows = Flows::new();
        for (id, result, expected) in [
            (1, Ok(()), &[][..]),
            (2, Err(anyhow::anyhow!("socket error")), UDP_ERROR),
        ] {
            let _rx = register(&mut flows, id, UDP);
            finish(id, result, &mut flows, &mut commands)?;
            let frame = out.try_recv()?.msg.into_data();
            assert_eq!(frame[0], CLOSE);
            assert_eq!(&frame[5..], expected);
        }
        Ok(())
    }

    #[tokio::test]
    async fn only_udp_survives_a_full_inbox() -> Result<()> {
        for kind in [UDP, TCP] {
            let mut flows = Flows::new();
            let mut rx = register(&mut flows, 1, kind);
            let (tx, mut out) = mpsc::channel(2);
            let mut commands = Commands::new(&tx);
            for _ in 0..=rx.capacity() {
                dispatch(&mut flows, frame(DATA, b"x"), &mut commands)?;
            }
            if kind == UDP {
                assert!(flows.contains_key(&1) && out.is_empty());
                assert_eq!(flows[&1].dropped, 1);
                while rx.try_recv().is_ok() {}
                dispatch(&mut flows, frame(DATA, b"next"), &mut commands)?;
                assert_eq!(rx.try_recv()?.1.as_ref(), b"next");
                drop(rx);
                dispatch(&mut flows, frame(DATA, b"x"), &mut commands)?;
            }
            assert!(flows.is_empty());
            assert_eq!(out.try_recv()?.msg.into_data()[0], CLOSE);
        }
        Ok(())
    }

    #[tokio::test]
    async fn reverse_traffic_progresses_during_write_and_shutdown() -> Result<()> {
        for (buffered, abort) in [(false, true), (true, true), (true, false)] {
            let (local, mut app) = tokio::io::duplex(1);
            // Without buffering write_all stalls. With buffering shutdown stalls
            // while flushing the final bytes, just like a delayed TCP half-close.
            let stream = tokio::io::BufWriter::with_capacity(if buffered { 8 } else { 1 }, local);
            let (tx, mut out) = mpsc::channel(4);
            let mut commands = Commands::new(&tx);
            let mut flows = Flows::new();
            let rx = register(&mut flows, 1, TCP);
            let peer = async {
                dispatch(&mut flows, frame(DATA, b"abc"), &mut commands)?;
                if buffered {
                    assert_eq!(out.recv().await.unwrap().msg.into_data()[0], CREDIT);
                    dispatch(&mut flows, frame(FIN, b""), &mut commands)?;
                }
                assert_eq!(app.read_u8().await?, b'a');
                for i in 0..=WINDOW as u8 {
                    app.write_u8(i).await?;
                    let packet = out.recv().await.unwrap().msg.into_data();
                    assert_eq!(packet.as_ref(), &[DATA, 0, 0, 0, 1, i]);
                    dispatch(&mut flows, frame(CREDIT, b""), &mut commands)?;
                }
                if !abort {
                    app.shutdown().await?;
                    assert_eq!(out.recv().await.unwrap().msg.into_data()[0], FIN);
                }
                dispatch(&mut flows, frame(CLOSE, b""), &mut commands)?;
                if !abort {
                    let mut rest = Vec::new();
                    app.read_to_end(&mut rest).await?;
                    assert_eq!(rest, b"bc");
                }
                Ok::<_, anyhow::Error>(())
            };
            let (flow, peer) = timeout(Duration::from_secs(2), async {
                tokio::join!(tcp(stream, Block::Small, 1, rx, &tx), peer)
            })
            .await?;
            peer?;
            if abort {
                assert_eq!(flow.unwrap_err().to_string(), "flow aborted");
            } else {
                flow?;
            }
        }
        Ok(())
    }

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
