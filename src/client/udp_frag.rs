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
mod tests {
    use super::*;

    fn packet(size: usize) -> Vec<u8> {
        let data: Vec<_> = (0..size).map(|i| i as u8).collect();
        let mut packet = Vec::new();
        etherparse::PacketBuilder::ipv4([192, 0, 2, 1], [192, 0, 2, 2], 64)
            .udp(123, 456)
            .write(&mut packet, &data)
            .unwrap();
        packet
    }

    fn fragments(size: usize) -> Vec<Vec<u8>> {
        split(&packet(size))
            .unwrap()
            .collect::<Result<_>>()
            .unwrap()
    }

    #[test]
    fn udp_mtu_boundary_and_reverse_order_round_trip() {
        let mut cache = Reassembly::default();
        for size in [0, 1372] {
            let ip = packet(size);
            assert_eq!(cache.accept(&ip).unwrap(), ip);
            let original = ip.as_ptr();
            let moved = cache.accept(ip).unwrap();
            assert_eq!(moved.as_ptr(), original);
        }
        for size in [1373, 1472, 4096, 65507] {
            let mut parts = fragments(size);
            for part in &parts {
                let header = Ipv4HeaderSlice::from_slice(part).unwrap().to_header();
                assert!(part.len() <= MTU && !header.dont_fragment);
                assert_eq!(header.header_checksum, header.calc_header_checksum());
                assert_eq!(usize::from(header.total_len), part.len());
            }
            while parts.len() > 1 {
                assert!(cache.accept(parts.pop().unwrap()).is_none());
            }
            let full = cache.accept(&parts[0]).unwrap();
            let ip = Ipv4HeaderSlice::from_slice(&full).unwrap();
            assert!(!ip.is_fragmenting_payload());
            assert_eq!(ip.header_checksum(), ip.to_header().calc_header_checksum());
            assert_eq!(&full[20..], &packet(size)[20..]);
            assert!(cache.0.is_empty());
        }
    }

    #[test]
    fn incomplete_overlapping_and_corrupt_fragments_are_never_delivered() {
        let mut cache = Reassembly::default();
        let mut parts = fragments(1472);
        assert!(cache.accept(&parts[0]).is_none());
        assert!(cache.accept(&parts[0]).is_none());
        assert!(cache.0.is_empty());
        *parts[1].last_mut().unwrap() ^= 1;
        assert!(cache.accept(&parts[1]).is_none());
        assert!(cache.accept(&parts[0]).is_none());
        assert!(cache.0.is_empty());
    }

    #[test]
    fn bounded_cache_expires_and_does_not_mix_datagram_ids() {
        let mut cache = Reassembly::default();
        let pending = (0..=MAX_DATAGRAMS)
            .map(|_| fragments(1472))
            .collect::<Vec<_>>();
        for parts in &pending[..MAX_DATAGRAMS] {
            assert!(cache.accept(&parts[1]).is_none());
        }
        assert_eq!(cache.0.len(), MAX_DATAGRAMS);
        let last = pending.last().unwrap();
        assert!(cache.accept(&last[1]).is_none());
        assert_eq!(cache.0.len(), MAX_DATAGRAMS);
        assert!(cache.accept(&last[0]).is_some());
        assert_eq!(cache.0.len(), MAX_DATAGRAMS - 1);
        for d in cache.0.values_mut() {
            d.created -= LIFETIME;
        }
        assert!(cache.accept(&last[0]).is_none());
        assert_eq!(cache.0.len(), 1);
        assert!(cache.accept(&last[1]).is_some());
    }

    #[tokio::test]
    async fn stack_receives_one_datagram_with_the_original_ports() -> Result<()> {
        use futures_util::{FutureExt, SinkExt, StreamExt};
        let (mut stack, _, socket, _) = netstack_smoltcp::StackBuilder::default()
            .enable_udp(true)
            .mtu(MTU)
            .build()?;
        let (mut datagrams, _writer) = socket.unwrap().split();
        let mut cache = Reassembly::default();
        for size in [1373, 1472, 65507] {
            for part in fragments(size).iter().rev() {
                if let Some(full) = cache.accept(part) {
                    stack.send(full).await?;
                }
            }
            let (data, src, dest) = datagrams.next().now_or_never().flatten().unwrap();
            assert_eq!(src, "192.0.2.1:123".parse()?);
            assert_eq!(dest, "192.0.2.2:456".parse()?);
            assert_eq!(data, packet(size)[28..]);
            assert!(datagrams.next().now_or_never().is_none());
        }
        Ok(())
    }
}
