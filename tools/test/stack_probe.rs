//! In-memory IPv4 prototype for transparent TCP and UDP delivery.
#[cfg(test)]
mod tests {
    use smoltcp::{
        iface::{Config, Interface, SocketSet},
        phy::{Loopback, Medium},
        socket::{tcp, udp},
        time::Instant,
        wire::{HardwareAddress, IpAddress, IpCidr, Ipv4Address},
    };

    fn tcp_socket() -> tcp::Socket<'static> {
        tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0; 4096]),
            tcp::SocketBuffer::new(vec![0; 4096]),
        )
    }

    fn udp_socket() -> udp::Socket<'static> {
        let buffer = || udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 8], vec![0; 4096]);
        udp::Socket::new(buffer(), buffer())
    }

    #[test]
    fn transparent_unicast_and_half_close() {
        let mut wire = Loopback::new(Medium::Ip);
        let mut iface = Interface::new(Config::new(HardwareAddress::Ip), &mut wire, Instant::ZERO);
        let local = Ipv4Address::new(192, 0, 2, 1);
        let target = IpAddress::v4(198, 51, 100, 42);
        iface.update_ip_addrs(|list| list.push(IpCidr::new(local.into(), 24)).unwrap());
        iface.routes_mut().add_default_ipv4_route(local).unwrap();
        iface.set_any_ip(true);
        let mut sockets = SocketSet::new(vec![]);
        let mut listener = tcp_socket();
        listener.listen(8080).unwrap();
        let server = sockets.add(listener);
        let mut client = tcp_socket();
        client
            .connect(iface.context(), (target, 8080), 48000)
            .unwrap();
        let client = sockets.add(client);
        let mut receiver = udp_socket();
        receiver.bind(8081).unwrap();
        let receiver = sockets.add(receiver);
        let mut sender = udp_socket();
        sender.bind(48001).unwrap();
        sender.send_slice(b"ping", (target, 8081)).unwrap();
        sender.send_slice(&[], (target, 8081)).unwrap();
        sockets.add(sender);
        let mut pump = |sockets: &mut SocketSet<'_>, start: i64| {
            for tick in start..start + 20 {
                iface.poll(Instant::from_millis(tick * 10), &mut wire, sockets);
            }
        };
        pump(&mut sockets, 0);
        let udp = sockets.get_mut::<udp::Socket>(receiver);
        let (bytes, meta) = udp.recv().unwrap();
        assert_eq!(bytes, b"ping");
        assert_eq!(meta.local_address, Some(target));
        assert!(udp.recv().unwrap().0.is_empty());
        let tcp = sockets.get_mut::<tcp::Socket>(server);
        assert_eq!(tcp.local_endpoint().unwrap().addr, target);
        let tcp = sockets.get_mut::<tcp::Socket>(client);
        assert_eq!(tcp.send_slice(b"request").unwrap(), 7);
        tcp.close();
        pump(&mut sockets, 20);
        let mut bytes = [0; 7];
        let tcp = sockets.get_mut::<tcp::Socket>(server);
        assert_eq!(tcp.recv_slice(&mut bytes).unwrap(), 7);
        assert_eq!(&bytes, b"request");
        assert!(!tcp.may_recv());
        assert_eq!(tcp.send_slice(b"reply").unwrap(), 5);
        tcp.close();
        pump(&mut sockets, 40);
        assert_eq!(
            sockets
                .get_mut::<tcp::Socket>(client)
                .recv_slice(&mut bytes)
                .unwrap(),
            5
        );
        assert_eq!(&bytes[..5], b"reply");
    }
}
