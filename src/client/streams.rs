use super::*;
use std::collections::HashSet;

type Pair = (SocketAddr, SocketAddr);
type Done = (Pair, u32, Result<()>);

#[derive(Default)]
pub(super) struct Streams {
    active: HashSet<Pair>,
    pub flows: Flows,
    pub jobs: JoinSet<Done>,
}

impl Streams {
    pub fn open(
        &mut self,
        stream: netstack_smoltcp::TcpStream,
        last: &mut u32,
        commands: &mut Commands,
        out: &Out,
        config: &Config,
    ) -> Result<Option<SocketAddr>> {
        // smoltcp still sees retransmitted SYNs so it can repeat its SYN-ACK.
        // Its listener may give us another stream for the same live tuple.
        let pair = (*stream.local_addr(), *stream.remote_addr());
        if !self.active.insert(pair) {
            return Ok(None);
        }
        let id = last.checked_add(1).context("exhausted flow ids")?;
        *last = id;
        let mut rx = register(&mut self.flows, id, TCP);
        commands.post(packet(TCP, id, pair.1.to_string().as_bytes()))?;
        let writer = out.clone();
        let open_timeout = Duration::from_secs(config.flow_open_timeout_secs);
        self.jobs.spawn(async move {
            let result = match timeout(open_timeout, rx.recv()).await {
                Ok(Some((READY, _))) => tcp(stream, Block::Large, id, rx, &writer).await,
                Err(_) => Err(anyhow::anyhow!("flow open timeout")),
                _ => Err(anyhow::anyhow!("target unavailable")),
            };
            (pair, id, result)
        });
        Ok(Some(pair.1))
    }

    pub fn finish(&mut self, (pair, id, _): Done, commands: &mut Commands) -> Result<()> {
        self.active.remove(&pair);
        // Client errors were already recorded by the nonblocking flow journal.
        super::finish(id, Ok(()), &mut self.flows, commands)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn repeated_syn_opens_once_until_the_previous_stream_finishes() -> Result<()> {
        let (mut stack, runner, _, listener) = StackBuilder::default().enable_tcp(true).build()?;
        let mut listener = listener.unwrap();
        let mut syn = Vec::new();
        etherparse::PacketBuilder::ipv4([192, 0, 2, 1], [192, 0, 2, 2], 64)
            .tcp(32123, 80, 50, 4096)
            .syn()
            .write(&mut syn, &[])?;
        let (out, mut frames) = mpsc::channel(8);
        let mut commands = Commands::new(&out);
        let mut streams = Streams::default();
        let mut id = 0;
        let exercise = async {
            for expected in [1, 1, 2] {
                stack.send(syn.clone()).await?;
                let (stream, _, _) = listener.next().await.unwrap();
                streams.open(stream, &mut id, &mut commands, &out, &Config::default())?;
                assert_eq!(id, expected);
                if frames.is_empty() {
                    assert_eq!(streams.flows.len(), 1);
                    streams.flows.remove(&id);
                    let done = streams.jobs.join_next().await.unwrap()?;
                    streams.finish(done, &mut commands)?;
                } else {
                    let data = frames.try_recv()?.msg.into_data();
                    assert_eq!(data[0], TCP);
                    assert_eq!(&data[1..5], &expected.to_be_bytes());
                    assert_eq!(&data[5..], b"192.0.2.2:80");
                }
            }
            Ok::<_, anyhow::Error>(())
        };
        tokio::select! {
            result = runner.unwrap() => bail!("stack stopped: {result:?}"),
            result = timeout(Duration::from_secs(2), exercise) => result?,
        }
    }
}
