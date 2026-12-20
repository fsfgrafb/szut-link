//! Client configuration shared by the CLI and the standalone GUI.
use anyhow::{Context, Result, ensure};
use ipnet::Ipv4Net;
use serde::Deserialize;

/// Maximum simultaneous short connections from the desktop node picker.
pub const PROBE_LIMIT: usize = 4;

#[derive(Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub name: String,
    pub address: String,
    #[serde(default)]
    pub via: Access,
}

#[derive(Deserialize, Debug)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    // Accept v0.1.0 configuration without restoring the retired second connection.
    #[serde(rename = "mode")]
    legacy_mode: Option<String>,
    pub nodes: Vec<Node>,
    pub routes: Vec<Ipv4Net>,
    pub exclude: Vec<Ipv4Net>,
    // Old files may contain this key. Discard its value without installing routes.
    #[serde(rename = "discovery")]
    _retired_targets: serde::de::IgnoredAny,
    pub ui: crate::config::Options,
    pub update: crate::config::Update,
    pub icmp: bool,
    pub ping_interval_secs: u64,
    pub pong_timeout_secs: u64,
    pub probe_interval_secs: u64,
    pub probe_timeout_secs: u64,
    pub probe_misses: u32,
    pub flow_open_timeout_secs: u64,
    pub udp_idle_secs: u64,
    pub refresh_interval_secs: u64,
}
#[derive(Deserialize, Debug, Default, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    #[default]
    Direct,
    Webvpn,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            nodes: vec![],
            legacy_mode: None,
            routes: vec![Ipv4Net::new([10, 0, 0, 0].into(), 8).unwrap()],
            exclude: vec![],
            _retired_targets: serde::de::IgnoredAny,
            ui: Default::default(),
            update: Default::default(),
            icmp: true,
            ping_interval_secs: 60,
            pong_timeout_secs: 60,
            probe_interval_secs: 5,
            probe_timeout_secs: 5,
            probe_misses: 3,
            flow_open_timeout_secs: 15,
            udp_idle_secs: 120,
            refresh_interval_secs: 600,
        }
    }
}
impl Config {
    pub fn used_split(&self) -> bool {
        self.legacy_mode.as_deref() == Some("split")
    }
    pub fn parse(input: &str) -> Result<Self> {
        let config = Self::parse_settings(input)?;
        ensure!(!config.nodes.is_empty(), "add at least one node");
        #[cfg(not(feature = "webvpn"))]
        ensure!(
            !config.nodes.iter().any(|n| n.via == Access::Webvpn),
            "WebVPN support is disabled"
        );
        Ok(config)
    }

    // A GUI-only build can still launch a WebVPN-capable sibling CLI.
    // Keep an empty list representable so settings and logs remain accessible.
    pub fn parse_settings(input: &str) -> Result<Self> {
        let config: Self = toml::from_str(input)?;
        ensure!(
            matches!(config.ui.theme.as_str(), "system" | "light" | "dark"),
            "ui.theme must be system, light or dark"
        );
        ensure!(
            super::Update::SOURCES.contains(&config.update.source.as_str()),
            "update.source must be gitee or github"
        );
        ensure!(
            matches!(
                config.legacy_mode.as_deref(),
                None | Some("single" | "split")
            ),
            "invalid legacy mode"
        );
        let mut names = std::collections::HashSet::new();
        for node in &config.nodes {
            ensure!(
                !node.name.trim().is_empty()
                    && !node.name.contains(['\0', '\n', '\r'])
                    && names.insert(&node.name),
                "invalid or duplicate node name"
            );
            crate::config::endpoint(&node.address).map_err(anyhow::Error::msg)?;
        }
        for (name, seconds) in [
            ("ping_interval_secs", config.ping_interval_secs),
            ("pong_timeout_secs", config.pong_timeout_secs),
            ("probe_interval_secs", config.probe_interval_secs),
            ("probe_timeout_secs", config.probe_timeout_secs),
            ("flow_open_timeout_secs", config.flow_open_timeout_secs),
            ("udp_idle_secs", config.udp_idle_secs),
            ("refresh_interval_secs", config.refresh_interval_secs),
        ] {
            ensure!(seconds > 0, "{name} must be positive");
            // Keep deadlines representable on both Unix and Windows.
            ensure!(u32::try_from(seconds).is_ok(), "{name} is too large");
        }
        ensure!(config.probe_misses > 0, "probe_misses must be positive");
        Ok(config)
    }
    pub fn select(&self, explicit: Option<&str>, previous: Option<&str>) -> Result<&Node> {
        let find = |name: &str| self.nodes.iter().find(|n| n.name == name);
        if let Some(name) = explicit {
            return find(name).context("unknown node");
        }
        previous
            .and_then(find)
            .or_else(|| self.nodes.first())
            .context("add at least one node")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_preferences_do_not_silently_enable_features() {
        for setting in [
            "[ui]\nremember_conection=false",
            "[ui]\ntheme='blue'",
            "[update]\nenable=false",
            "[update]\nsource='githbu'",
            "refresh_interval_secs=9223372036854775807",
        ] {
            assert!(Config::parse_settings(setting).is_err(), "{setting}");
        }
        let cfg = Config::parse_settings(
            "[ui]\nbroadcast=true\nmulticast=false\n[update]\nenabled=false",
        )
        .unwrap();
        assert!(!cfg.update.enabled);
    }

    #[test]
    fn client_and_gui_check_the_same_fields() {
        let node = "[[nodes]]\nname='A'\naddress='192.0.2.1'";
        for invalid in [
            "ping_interval_secs=0",
            "probe_interval_secs=0",
            "probe_timeout_secs=0",
            "probe_misses=0",
            "flow_open_timeout_secs=0",
            "routes=['10.0.0.0/33']",
            "extra_field=true",
            "refresh_interval_secs=0",
        ] {
            let text = format!("{invalid}\n{node}");
            assert!(Config::parse_settings(&text).is_err());
            assert!(Config::parse(&text).is_err());
        }
        assert!(Config::parse_settings("nodes=[]").is_ok());
        assert!(Config::parse("nodes=[]").is_err());
        assert!(Config::parse_settings(&format!("{node}\nvia='webvpn'")).is_ok());
    }

    #[test]
    fn migrate_old_connection_modes() {
        let node = "[[nodes]]\nname='test'\naddress='192.0.2.1'";
        for mode in ["single", "split"] {
            let cfg = Config::parse(&format!("mode='{mode}'\n{node}")).unwrap();
            assert_eq!(cfg.used_split(), mode == "split");
        }
        assert!(Config::parse(&format!("mode='invalid'\n{node}")).is_err());
    }

    #[test]
    fn restore_node_or_fall_back() {
        let cfg = Config::parse(
            "[[nodes]]\nname='a'\naddress='192.0.2.1'\n[[nodes]]\nname='b'\naddress='192.0.2.2'",
        )
        .unwrap();
        assert_eq!(cfg.select(None, None).unwrap().name, "a");
        assert_eq!(cfg.select(None, Some("b")).unwrap().name, "b");
        assert_eq!(cfg.select(None, Some("deleted")).unwrap().name, "a");
        assert_eq!(cfg.select(Some("a"), Some("b")).unwrap().name, "a");
        assert!(cfg.select(Some("deleted"), None).is_err());
        assert!(Config::parse("nodes=[]").is_err());
        assert!(Config::parse("default_node='b'").is_err());
    }
}
