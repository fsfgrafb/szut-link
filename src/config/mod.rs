#[cfg(any(feature = "client", feature = "gui"))]
pub mod client;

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

use anyhow::Context;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

#[cfg(all(windows, any(feature = "gui", feature = "webvpn")))]
const CLIENT_DEFAULT: &str =
    "[[nodes]]\nname = '主节点'\naddress = '10.18.47.77'\nvia = 'webvpn'\n";
#[cfg(not(all(windows, any(feature = "gui", feature = "webvpn"))))]
const CLIENT_DEFAULT: &str = "[[nodes]]\nname = '主节点'\naddress = '10.18.47.77'\n";
const SERVER_DEFAULT: &str = "listen = '0.0.0.0:8898'\nudp_idle_secs = 150\n";

fn installed(dir: &Path) -> bool {
    cfg!(target_os = "linux") && matches!(dir.to_str(), Some("/usr/bin" | "/usr/local/bin"))
}

fn create_default(path: &Path, contents: &str) -> anyhow::Result<()> {
    match fs::File::create_new(path) {
        Ok(mut f) => f.write_all(contents.as_bytes()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
    .with_context(|| {
        format!(
            "Cannot create {}. Use a writable directory or -c FILE",
            path.display()
        )
    })
}

pub fn client_path() -> anyhow::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    let dir = exe.parent().context("missing executable directory")?;
    let file = if installed(dir) {
        let folder = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
            .context("missing home directory")?
            .join("szut-link");
        fs::create_dir_all(&folder)?;
        folder.join("client.toml")
    } else {
        dir.join("client.toml")
    };
    if !file.try_exists()? {
        create_default(&file, CLIENT_DEFAULT)?;
    }
    Ok(file)
}

pub fn server_text() -> anyhow::Result<String> {
    let exe = std::env::current_exe()?;
    let dir = exe.parent().context("missing executable directory")?;
    if installed(dir) {
        let file = Path::new("/etc/szut-link/server.toml");
        return if file.try_exists()? {
            Ok(fs::read_to_string(file)?)
        } else {
            Ok(String::new())
        };
    }
    let file = dir.join("server.toml");
    if !file.try_exists()? {
        create_default(&file, SERVER_DEFAULT)?;
    }
    Ok(fs::read_to_string(file)?)
}

#[test]
fn preserve_existing_config() {
    let file = std::env::temp_dir().join(format!("szut-test-{}-config", std::process::id()));
    fs::File::create_new(&file)
        .unwrap()
        .write_all(b"nodes=[]")
        .unwrap();
    create_default(&file, CLIENT_DEFAULT).unwrap();
    assert_eq!(fs::read_to_string(&file).unwrap(), "nodes=[]");
    fs::remove_file(file).unwrap();
    let server = Server::parse(SERVER_DEFAULT).unwrap();
    assert_eq!(server.udp_idle_secs, server_idle());
    assert_eq!(server.listen, default_listener());
}

#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Options {
    pub theme: String,
    pub tray: bool,
    pub autostart: bool,
    pub remember_connection: bool,
    #[serde(rename = "broadcast")]
    _retired_broadcast: serde::de::IgnoredAny,
    #[serde(rename = "multicast")]
    _retired_multicast: serde::de::IgnoredAny,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            theme: "system".into(),
            tray: true,
            autostart: false,
            remember_connection: true,
            _retired_broadcast: serde::de::IgnoredAny,
            _retired_multicast: serde::de::IgnoredAny,
        }
    }
}
#[derive(Debug, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Update {
    pub enabled: bool,
    pub source: String,
}
impl Default for Update {
    fn default() -> Self {
        Self {
            enabled: true,
            source: "github".into(),
        }
    }
}
