use super::{Config, logging};
use ipnet::{Ipv4Net, Ipv4Subnets};
use std::net::{IpAddr, Ipv4Addr};

#[cfg(any(unix, test))]
pub(super) fn route_prefix(line: &str) -> Option<Ipv4Net> {
    // iproute2 prints the route type before special destinations.
    let mut words = line.split_whitespace();
    let prefix = match words.next()? {
        "blackhole" | "unreachable" | "prohibit" | "throw" | "unicast" | "local" | "broadcast"
        | "multicast" | "anycast" | "nat" => words.next()?,
        prefix => prefix,
    };
    let net = prefix
        .parse::<Ipv4Net>()
        .ok()
        .or_else(|| prefix.parse::<Ipv4Addr>().ok().map(Into::into))?;
    (net.prefix_len() != 0).then_some(net)
}

pub(super) fn route_plan(
    config: &Config,
    endpoint: IpAddr,
    mut existing: Vec<Ipv4Net>,
) -> Vec<Ipv4Net> {
    existing.extend_from_slice(&config.exclude);
    // A dual-stack WebVPN gateway can use IPv6 for its transport. Only an
    // IPv4 transport peer can be caught by the IPv4 TUN routes.
    if let IpAddr::V4(ip) = endpoint.to_canonical() {
        existing.push(ip.into());
    }
    // Subtract sorted, disjoint ranges instead of scanning all exclusions
    // again at every prefix split. The result is sorted for route diffs.
    let excluded = Ipv4Net::aggregate(&existing);
    let mut result = Vec::new();
    'ranges: for net in Ipv4Net::aggregate(&config.routes) {
        let mut start = net.network();
        let end = net.broadcast();
        let first = excluded.partition_point(|n| n.broadcast() < start);
        for gap in &excluded[first..] {
            if gap.network() > end {
                break;
            }
            if start < gap.network() {
                let stop = Ipv4Addr::from(u32::from(gap.network()) - 1);
                result.extend(Ipv4Subnets::new(start, stop, 0));
            }
            if gap.broadcast() >= end {
                continue 'ranges;
            }
            start = Ipv4Addr::from(u32::from(gap.broadcast()) + 1);
        }
        result.extend(Ipv4Subnets::new(start, end, 0));
    }
    result
}

#[cfg(any(unix, test))]
pub(super) fn tun_route(line: &str) -> bool {
    let mut words = line.split_whitespace();
    words.any(|s| s == "dev") && words.next() == Some("szut0")
}

#[cfg(any(unix, test))]
pub(super) fn desired(config: &Config, endpoint: impl Into<IpAddr>, table: &str) -> Vec<Ipv4Net> {
    let existing = table
        .lines()
        .filter(|line| !tun_route(line))
        .filter_map(route_prefix)
        .collect();
    route_plan(config, endpoint.into(), existing)
}

pub(super) fn report_routes(previous: &mut Option<usize>, count: usize) {
    if previous.replace(count) != Some(count) {
        if count == 0 {
            logging::log("No active routes");
        } else {
            logging::log(&format!("Active routes {count}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Access, Node, check_probe_route};
    use super::*;
    use anyhow::Result;
    use std::net::Ipv6Addr;

    #[test]
    fn direct_measurement_cannot_loop_back_through_the_current_tunnel() -> Result<()> {
        let mut node = Node {
            name: "test".into(),
            address: "10.0.0.77:8898".into(),
            via: Access::Direct,
        };
        let plan = desired(&Config::default(), Ipv4Addr::new(192, 0, 2, 1), "");
        let e =
            check_probe_route(&node, |ip| Ok(plan.iter().any(|n| n.contains(&ip)))).unwrap_err();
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

    fn matches(c: &Config, dst: Ipv4Addr) -> bool {
        c.routes.iter().any(|n| n.contains(&dst)) && !c.exclude.iter().any(|n| n.contains(&dst))
    }

    #[test]
    fn default_range() {
        let r = Config::parse_settings("").unwrap();
        for first in 0..=255 {
            assert_eq!(matches(&r, Ipv4Addr::new(first, 18, 47, 77)), first == 10);
        }
    }

    #[test]
    fn exclusions_win() {
        let r = Config::parse_settings("routes = [\"10.0.0.0/8\"]\nexclude = [\"10.1.0.0/16\"]\n")
            .unwrap();
        assert!(matches(&r, [10, 18, 47, 77].into()));
        assert!(!matches(&r, [10, 1, 0, 1].into()));
        assert!(!matches(
            &Config::parse_settings("routes=[]").unwrap(),
            [10, 18, 47, 77].into()
        ));
    }

    #[test]
    fn reject_invalid_rules() {
        for s in ["route=[]", "routes=['10.0.0.0/33']", "routes=['::/0']"] {
            assert!(Config::parse_settings(s).is_err());
        }
    }

    #[test]
    fn sorted_prefixes_match_overlapping_rules_and_ipv4_edges() {
        for spec in [
            "routes=['0.0.0.0/0']",
            "routes=['0.0.0.0/0']\nexclude=['0.0.0.0/32','255.255.255.255/32']",
            "routes=['0.0.0.0/32','255.255.255.255/32']\nexclude=['0.0.0.0/0']",
            "routes=['10.0.1.10/24','10.0.1.0/25','10.0.2.0/24']\nexclude=['10.0.1.64/26','10.0.2.255/32','10.0.1.96/27']",
            "routes=['10.0.1.0/24','10.0.4.0/24']\nexclude=['10.0.0.0/16']",
        ] {
            let policy = Config::parse_settings(spec).unwrap();
            let plan = route_plan(&policy, Ipv6Addr::LOCALHOST.into(), vec![]);
            assert!(plan.is_sorted());
            assert!(plan.windows(2).all(|w| w[0].broadcast() < w[1].network()));
            for ip in (0x0a00_0000..=0x0a00_04ffu32)
                .chain([0, 1, u32::MAX - 1, u32::MAX])
                .map(Ipv4Addr::from)
            {
                assert_eq!(
                    matches(&policy, ip),
                    plan.iter().any(|n| n.contains(&ip)),
                    "{spec} at {ip}"
                );
            }
        }
    }

    #[test]
    fn retired_targets_never_install_routes() {
        let cfg = Config::parse(
            r#"routes = ["192.0.2.0/24"]
discovery = ["10.0.1.255","239.1.1.1"]
[[nodes]]
name="test"
address="127.0.0.1"
[ui]
broadcast=true
multicast=true
theme="dark"
[update]
enabled=false"#,
        )
        .unwrap();
        assert_eq!(desired(&cfg, Ipv4Addr::LOCALHOST, ""), cfg.routes);
        assert_eq!(cfg.ui.theme, "dark");
        assert!(!cfg.update.enabled);
    }

    #[test]
    fn keep_local_routes_and_endpoint_outside_tun() {
        let config = Config::parse_settings(r#"routes = ["192.0.2.0/24"]"#).unwrap();
        let routes = desired(
            &config,
            Ipv4Addr::new(192, 0, 2, 100),
            "192.0.2.0/26 dev eth0",
        );
        for (address, expected) in [
            ("192.0.2.1", false),
            ("192.0.2.100", false),
            ("192.0.2.101", true),
            ("198.51.100.1", false),
        ] {
            let address: std::net::Ipv4Addr = address.parse().unwrap();
            assert_eq!(routes.iter().any(|net| net.contains(&address)), expected);
        }
    }
}
