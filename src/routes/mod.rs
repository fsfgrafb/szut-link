use ipnet::Ipv4Net;
use serde::Deserialize;
use std::net::Ipv4Addr;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Routes {
    #[serde(default = "defaults")]
    pub routes: Vec<Ipv4Net>,
    #[serde(default)]
    pub exclude: Vec<Ipv4Net>,
}

pub(crate) fn defaults() -> Vec<Ipv4Net> {
    vec![Ipv4Net::new(Ipv4Addr::new(10, 0, 0, 0), 8).unwrap()]
}

impl Routes {
    pub fn parse(input: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(input)
    }

    pub fn matches(&self, dst: Ipv4Addr) -> bool {
        self.routes.iter().any(|n| n.contains(&dst))
            && !self.exclude.iter().any(|n| n.contains(&dst))
    }

    // Subtract sorted, disjoint ranges instead of scanning all exclusions
    // again at every prefix split. The result is sorted for route diffs.
    #[cfg(feature = "client")]
    pub(crate) fn prefixes(&self) -> Vec<Ipv4Net> {
        use ipnet::Ipv4Subnets;
        let excluded = Ipv4Net::aggregate(&self.exclude);
        let mut result = Vec::new();
        'ranges: for net in Ipv4Net::aggregate(&self.routes) {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_range() {
        let r = Routes::parse("").unwrap();
        for first in 0..=255 {
            assert_eq!(r.matches(Ipv4Addr::new(first, 18, 47, 77)), first == 10);
        }
    }

    #[test]
    fn exclusions_win() {
        let r = Routes::parse("routes = [\"10.0.0.0/8\"]\nexclude = [\"10.1.0.0/16\"]\n").unwrap();
        assert!(r.matches([10, 18, 47, 77].into()));
        assert!(!r.matches([10, 1, 0, 1].into()));
        assert!(
            !Routes::parse("routes=[]")
                .unwrap()
                .matches([10, 18, 47, 77].into())
        );
    }

    #[test]
    fn reject_invalid_rules() {
        for s in ["route=[]", "routes=['10.0.0.0/33']", "routes=['::/0']"] {
            assert!(Routes::parse(s).is_err());
        }
    }

    #[cfg(feature = "client")]
    #[test]
    fn sorted_prefixes_match_overlapping_rules_and_ipv4_edges() {
        for spec in [
            "routes=['0.0.0.0/0']",
            "routes=['0.0.0.0/0']\nexclude=['0.0.0.0/32','255.255.255.255/32']",
            "routes=['0.0.0.0/32','255.255.255.255/32']\nexclude=['0.0.0.0/0']",
            "routes=['10.0.1.10/24','10.0.1.0/25','10.0.2.0/24']\nexclude=['10.0.1.64/26','10.0.2.255/32','10.0.1.96/27']",
            "routes=['10.0.1.0/24','10.0.4.0/24']\nexclude=['10.0.0.0/16']",
        ] {
            let policy = Routes::parse(spec).unwrap();
            let plan = policy.prefixes();
            assert!(plan.is_sorted());
            assert!(plan.windows(2).all(|w| w[0].broadcast() < w[1].network()));
            for ip in (0x0a00_0000..=0x0a00_04ffu32)
                .chain([0, 1, u32::MAX - 1, u32::MAX])
                .map(Ipv4Addr::from)
            {
                assert_eq!(
                    policy.matches(ip),
                    plan.iter().any(|n| n.contains(&ip)),
                    "{spec} at {ip}"
                );
            }
        }
    }
}
