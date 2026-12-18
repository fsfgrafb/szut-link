use serde::Deserialize;
use std::net::{Ipv4Addr, SocketAddrV4};

pub const DEFAULT_PORT: u16 = 8898;

pub fn endpoint(input: &str) -> Result<SocketAddrV4, String> {
    let address = match input.parse::<Ipv4Addr>() {
        Ok(ip) => SocketAddrV4::new(ip, DEFAULT_PORT),
        Err(_) => input.parse().map_err(|_| "expected IPv4 or IPv4:port")?,
    };
    if address.port() == 0 {
        return Err("port must be positive".into());
    }
    Ok(address)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    #[serde(default = "default_listener", deserialize_with = "listener")]
    pub listen: SocketAddrV4,
    #[serde(default = "server_idle")]
    pub udp_idle_secs: u64,
}

fn server_idle() -> u64 {
    150
}
fn default_listener() -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, DEFAULT_PORT)
}

fn listener<'de, D: serde::Deserializer<'de>>(input: D) -> Result<SocketAddrV4, D::Error> {
    endpoint(&String::deserialize(input)?).map_err(serde::de::Error::custom)
}

impl Server {
    pub fn parse(input: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(input)
    }
}

#[test]
fn optional_port() {
    assert_eq!(
        Server::parse("").unwrap().listen.to_string(),
        "0.0.0.0:8898"
    );
    assert_eq!(
        Server::parse("listen='127.0.0.1'").unwrap().listen.port(),
        8898
    );
    assert_eq!(endpoint("10.18.47.77").unwrap().port(), 8898);
    assert_eq!(endpoint("192.0.2.1:1234").unwrap().port(), 1234);
    assert!(endpoint("192.0.2.1:0").is_err());
}
