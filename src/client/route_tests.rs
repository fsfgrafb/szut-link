use super::*;
use std::net::Ipv6Addr;

#[test]
fn direct_measurement_cannot_loop_back_through_the_current_tunnel() -> Result<()> {
    let mut node = Node {
        name: "test".into(),
        address: "10.0.0.77:8898".into(),
        via: Access::Direct,
    };
    let plan = desired(&Config::default(), Ipv4Addr::new(192, 0, 2, 1), "");
    let e = check_probe_route(&node, |ip| Ok(plan.iter().any(|n| n.contains(&ip)))).unwrap_err();
    assert_eq!(e.to_string(), "direct probe would use active tunnel");
    check_probe_route(&node, |_| Ok(false))?;
    node.via = Access::Webvpn;
    check_probe_route(&node, |_| {
        panic!("WebVPN does not probe the private IP directly")
    })?;
    assert!(tun_route("10.0.0.77 dev szut0 src 198.18.0.1"));
    assert!(tun_route("10.0.0.77 dev szut0"));
    assert!(!tun_route("10.0.0.77 dev szut01"));
    Ok(())
}

#[test]
fn ipv6_transport_preserves_ipv4_routes() {
    let config = Config::default();
    let peer = Ipv4Addr::new(10, 1, 2, 3);
    assert_eq!(desired(&config, Ipv6Addr::LOCALHOST, ""), config.routes);
    let direct = desired(&config, peer, "");
    assert!(!direct.iter().any(|n| n.contains(&peer)));
    assert_eq!(desired(&config, peer.to_ipv6_mapped(), ""), direct);
}

#[test]
fn special_routes_and_host_routes_are_preserved_on_network_change() {
    let config = Config::default();
    let peer = Ipv4Addr::LOCALHOST;
    let table = "default via 10.2.0.1 dev eth0\n10.0.0.0/8 dev szut0 scope link\n";
    assert_eq!(desired(&config, peer, table), config.routes);
    for kind in ["blackhole", "unreachable", "prohibit", "throw"] {
        let changed = format!("{table}{kind} 10.1.0.0/16 metric 5\n10.3.0.42 dev eth1\n");
        let routes = desired(&config, peer, &changed);
        let captured = |addr: [u8; 4]| routes.iter().any(|n| n.contains(&Ipv4Addr::from(addr)));
        assert!(!captured([10, 1, 0, 3]));
        assert!(!captured([10, 3, 0, 42]));
        assert!(captured([10, 3, 0, 43]));
    }
    assert!(desired(&config, peer, "10.0.0.0/8 dev vpn0").is_empty());
}
