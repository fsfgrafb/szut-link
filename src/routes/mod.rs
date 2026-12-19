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

fn defaults() -> Vec<Ipv4Net> {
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
}
