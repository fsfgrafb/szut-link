//! IPv4 fragments belong on the TUN side. The UDP socket and WebSocket
//! both exchange whole datagrams, even when they exceed the interface MTU.
use anyhow::Result;
use etherparse::{IpFragOffset, Ipv4Header, Ipv4HeaderSlice, UdpSlice};
use std::{
    borrow::Cow,
    collections::{BTreeMap, HashMap},
    sync::atomic::{AtomicU16, Ordering},
    time::{Duration, Instant},
};

pub(super) const MTU: usize = 1400;
const MAX_DATAGRAMS: usize = 32;
const MAX_PARTS: usize = 128;
const LIFETIME: Duration = Duration::from_secs(15);
type Key = ([u8; 4], [u8; 4], u16);

struct Pending {
    created: Instant,
    header: Option<Ipv4Header>,
    parts: BTreeMap<usize, Vec<u8>>,
    received: usize,
    end: Option<usize>,
}

#[derive(Default)]
pub(super) struct Reassembly(HashMap<Key, Pending>);

impl Reassembly {
    pub(super) fn accept<'a>(&mut self, packet: impl Into<Cow<'a, [u8]>>) -> Option<Vec<u8>> {
        let packet = packet.into();
        // Keep ordinary packets on the original path, without a timer or a
        // lookup. A nonzero fragment offset or MF marks a fragmented packet.
        if packet.len() < 20 || packet[0] >> 4 != 4 {
            return None;
        }
        if packet[9] != 17 || (packet[6] & 0x3f == 0 && packet[7] == 0) {
            return Some(packet.into_owned());
        }
        let ip = Ipv4HeaderSlice::from_slice(&packet).ok()?;
        let payload = packet.get(ip.slice().len()..usize::from(ip.total_len()))?;
        let start = usize::from(ip.fragments_offset().byte_offset());
        let end = start + payload.len();
        let key = (ip.source(), ip.destination(), ip.identification());
        let now = Instant::now();
        self.0
            .retain(|_, d| now.duration_since(d.created) < LIFETIME);
        // Reject an inconsistent datagram as a unit. Disjoint byte ranges
        // bound retained payload to <64 KiB per ID even with sparse offsets.
        let mut d = self.0.remove(&key).unwrap_or_else(|| Pending {
            created: now,
            header: None,
            parts: BTreeMap::new(),
            received: 0,
            end: None,
        });
        if payload.is_empty()
            || ip.dont_fragment()
            || (ip.more_fragments() && !payload.len().is_multiple_of(8))
            || end > usize::from(u16::MAX) - Ipv4Header::MIN_LEN
            || d.parts.len() >= MAX_PARTS
            || d.end.is_some_and(|limit| end > limit)
            || d.parts
                .range(..end)
                .next_back()
                .is_some_and(|(&pos, bytes)| pos + bytes.len() > start)
        {
            return None;
        }
        if !ip.more_fragments() {
            if d.end.is_some() || d.parts.last_key_value().is_some_and(|(&pos, _)| pos >= end) {
                return None;
            }
            d.end = Some(end);
        }
        if start == 0 {
            d.header = Some(ip.to_header());
        }
        d.parts.insert(start, payload.to_vec());
        d.received += payload.len();
        if d.end != Some(d.received) {
            // Don't let a burst of incomplete datagrams block fresh traffic
            // until expiry. Only a valid new fragment can displace an entry.
            if self.0.len() >= MAX_DATAGRAMS
                && let Some((&oldest, _)) = self.0.iter().min_by_key(|(_, d)| d.created)
            {
                self.0.remove(&oldest);
            }
            self.0.insert(key, d);
            return None;
        }
        let mut header = d.header?;
        header.more_fragments = false;
        header.set_payload_len(d.received).ok()?;
        let mut packet = Vec::with_capacity(usize::from(header.total_len));
        header.write(&mut packet).ok()?;
        let offset = packet.len();
        for bytes in d.parts.into_values() {
            packet.extend_from_slice(&bytes);
        }
        let udp = UdpSlice::from_slice(&packet[offset..]).ok()?;
        if usize::from(udp.length()) != d.received
            || (udp.checksum() != 0
                && udp
                    .to_header()
                    .calc_checksum_ipv4(&header, udp.payload())
                    .ok()?
                    != udp.checksum())
        {
            return None;
        }
        Some(packet)
    }
}

// PacketBuilder has already computed the UDP checksum over the complete
// datagram. Only the IPv4 header checksum changes for each fragment.
pub(super) fn split(packet: &[u8]) -> Result<impl Iterator<Item = Result<Vec<u8>>> + '_> {
    static NEXT_ID: AtomicU16 = AtomicU16::new(1);
    let mut header = Ipv4HeaderSlice::from_slice(packet)?.to_header();
    header.identification = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    header.dont_fragment = false;
    let payload = &packet[header.header_len()..];
    let step = (MTU - header.header_len()) & !7;
    Ok(payload.chunks(step).enumerate().map(move |(index, data)| {
        let start = index * step;
        header.fragment_offset = IpFragOffset::try_new((start / 8) as u16)?;
        header.more_fragments = start + data.len() < payload.len();
        header.set_payload_len(data.len())?;
        let mut part = Vec::with_capacity(usize::from(header.total_len));
        header.write(&mut part)?;
        part.extend_from_slice(data);
        Ok(part)
    }))
}

#[cfg(test)]
mod tests;
