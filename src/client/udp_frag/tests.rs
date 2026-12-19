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
