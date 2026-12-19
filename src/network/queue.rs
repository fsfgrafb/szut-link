//! All frames use the same writer FIFO. A flow may wait for a slot, but the
//! session loop must keep reading replies, handling timers and accepting stop.
use super::*;
use std::{
    collections::VecDeque,
    sync::{Arc, OnceLock},
    time::Instant,
};

pub(super) type Stamp = Arc<OnceLock<Instant>>;
pub(super) type Out = mpsc::Sender<Outbound>;

#[derive(Debug)]
pub(super) struct Outbound {
    pub msg: Message,
    pub sent: Option<Stamp>,
}

impl From<Message> for Outbound {
    fn from(msg: Message) -> Self {
        Self { msg, sent: None }
    }
}

pub(super) fn packet(kind: u8, id: u32, data: &[u8]) -> Outbound {
    let mut buf = Vec::with_capacity(5 + data.len());
    buf.push(kind);
    buf.extend_from_slice(&id.to_be_bytes());
    buf.extend_from_slice(data);
    Message::binary(buf).into()
}

pub(super) async fn send(out: &Out, kind: u8, id: u32, data: &[u8]) -> Result<()> {
    out.send(packet(kind, id, data)).await?;
    Ok(())
}

pub(super) struct Commands {
    out: Out,
    pending: VecDeque<Outbound>,
    failures: u32,
}

impl Commands {
    pub fn new(out: &Out) -> Self {
        Self {
            out: out.clone(),
            pending: VecDeque::new(),
            failures: 0,
        }
    }

    pub fn waiting(&self) -> bool {
        !self.pending.is_empty()
    }

    // Keep the reserve future pinned in the caller so unrelated events don't
    // lose our FIFO position. DATA is separately limited below.
    pub fn post(&mut self, mut item: Outbound) -> Result<()> {
        if self.pending.is_empty() {
            match self.out.try_send(item) {
                Ok(()) => return Ok(()),
                Err(mpsc::error::TrySendError::Closed(_)) => bail!("writer stopped"),
                Err(mpsc::error::TrySendError::Full(frame)) => item = frame,
            }
        }
        ensure!(self.pending.len() < 4096, "control queue stalled");
        self.pending.push_back(item);
        Ok(())
    }

    pub fn flush_one(&mut self, slot: mpsc::Permit<'_, Outbound>) {
        slot.send(self.pending.pop_front().expect("pending command"));
    }

    pub fn close(&mut self, id: u32) -> Result<()> {
        self.post(packet(CLOSE, id, &[]))
    }

    #[cfg(feature = "client")]
    pub fn datagram(&mut self, id: u32, addr: Option<SocketAddr>, payload: &[u8]) -> Result<bool> {
        // Take a fair turn even if TCP is using every writer slot. Admit an
        // OPEN and its first DATA together, in order with other flow IDs.
        // Keep this backlog short; stale datagrams have little value.
        if self.pending.len() + 1 + usize::from(addr.is_some()) > 4 {
            return Ok(false);
        }
        if let Some(addr) = addr {
            self.post(packet(UDP, id, addr.to_string().as_bytes()))?;
        }
        self.post(packet(DATA, id, payload))?;
        Ok(true)
    }

    pub fn failed(&mut self, kind: u8, id: u32, error: &anyhow::Error) {
        self.failures = self.failures.saturating_add(1);
        if self.failures.is_power_of_two() {
            let protocol = if kind == TCP { "TCP" } else { "UDP" };
            crate::logging::log(&format!(
                "{protocol} flow {id} failed: {error} ({} failures)",
                self.failures
            ));
        }
    }
}

#[cfg(feature = "client")]
#[derive(Default)]
pub(super) struct DatagramLoss(u32);

#[cfg(feature = "client")]
impl DatagramLoss {
    pub fn dropped(&mut self) {
        self.0 = self.0.saturating_add(1);
        if self.0.is_power_of_two() {
            crate::logging::log(&format!(
                "UDP output queue full, dropped {} datagrams",
                self.0
            ));
        }
    }
}
