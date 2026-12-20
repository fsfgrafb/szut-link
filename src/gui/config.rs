use anyhow::{Context, Result, ensure};
use std::{fs, path::PathBuf};
use toml_edit::{DocumentMut, Item, Table};

use szut_link::config::Update;
pub use szut_link::config::client::Access;
use szut_link::config::client::Config as Settings;

pub struct Config {
    pub path: PathBuf,
    pub settings: Settings,
    state: PathBuf,
    source: String,
}

impl Config {
    pub fn load(path: PathBuf, state: PathBuf) -> Result<(Self, usize)> {
        let source = fs::read_to_string(&path)?;
        let settings = Settings::parse_settings(&source)?;
        let last = fs::read_to_string(&state).unwrap_or_default();
        let index = settings
            .nodes
            .iter()
            .position(|n| n.name == last)
            .unwrap_or(0);
        Ok((
            Self {
                path,
                settings,
                state,
                source,
            },
            index,
        ))
    }
    pub fn remember(&self, i: usize) -> Result<()> {
        fs::create_dir_all(self.state.parent().context("状态目录无效")?)?;
        fs::write(&self.state, &self.settings.nodes[i].name)?;
        Ok(())
    }
    pub fn check_current(&self) -> Result<()> {
        ensure!(
            fs::read_to_string(&self.path)? == self.source,
            "配置已更改，请重启"
        );
        Ok(())
    }
    pub fn update_source_index(&self) -> i32 {
        Update::SOURCES
            .iter()
            .position(|&source| source == self.settings.update.source)
            .unwrap_or_default() as i32
    }
    pub fn set_update_source(&mut self, index: usize) -> Result<()> {
        let &source = Update::SOURCES.get(index).context("更新渠道无效")?;
        if self.settings.update.source != source {
            self.set("update", "source", toml_edit::value(source))?;
            self.settings.update.source = source.into();
        }
        Ok(())
    }
    pub fn set(&mut self, table: &str, key: &str, v: Item) -> Result<()> {
        let mut doc = self.source.parse::<DocumentMut>()?;
        if !doc.contains_key(table) {
            doc[table] = Item::Table(Table::new());
        }
        ensure!(doc[table].is_table(), "配置格式无效");
        doc[table][key] = v;
        let tmp = self
            .path
            .with_extension(format!("{}.tmp", std::process::id()));
        self.check_current()?;
        let next = doc.to_string();
        fs::write(&tmp, &next)?;
        fs::rename(tmp, &self.path)?;
        self.source = next;
        Ok(())
    }
}

#[test]
fn legacy_discovery_settings_preserve_other_preferences() {
    let prefs = Settings::parse_settings(
        r#"discovery = ["10.0.1.255", "239.1.1.1"]
[ui]
broadcast = false
multicast = true
tray = false
remember_connection = false
"#,
    )
    .unwrap();
    assert!(!prefs.ui.tray);
    assert!(!prefs.ui.remember_connection);
}

#[test]
fn automatic_updates_are_opt_out() {
    for config in ["", "[update]", "[update]\nsource='gitee'"] {
        let prefs = Settings::parse_settings(config).unwrap();
        assert!(prefs.update.enabled);
        assert_eq!(prefs.update.source, "gitee");
    }
    let prefs = Settings::parse_settings("[update]\nenabled=false\nsource='github'").unwrap();
    assert!(!prefs.update.enabled);
    assert_eq!(prefs.update.source, "github");
}

#[test]
fn update_source_persists_independently_of_enabled() -> Result<()> {
    let dir = std::env::temp_dir().join(format!(
        "szut-source-{}-{}",
        std::process::id(),
        chrono::Local::now().timestamp_micros()
    ));
    fs::create_dir(&dir)?;
    let path = dir.join("client.toml");
    let load = || Config::load(path.clone(), dir.join("last-node")).map(|(cfg, _)| cfg);
    fs::write(&path, "[update]\nenabled=false")?;
    let mut cfg = load()?;
    assert_eq!(cfg.update_source_index(), 0);
    cfg.set_update_source(1)?;
    let mut cfg = load()?;
    assert_eq!(cfg.update_source_index(), 1);
    assert!(!cfg.settings.update.enabled);
    cfg.set_update_source(0)?;
    assert_eq!(load()?.settings.update.source, "gitee");
    fs::write(&path, "[update]\nenabled=true")?;
    assert!(cfg.set_update_source(1).is_err());
    assert_eq!(cfg.update_source_index(), 0);
    assert!(load()?.settings.update.enabled);
    fs::remove_file(&path)?;
    fs::remove_dir(dir)?;
    Ok(())
}
