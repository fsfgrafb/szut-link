use anyhow::{Context, Result, ensure};
use std::{fs, path::PathBuf};
use toml_edit::{DocumentMut, Item, Table};

#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub name: String,
    pub address: String,
    pub via: String,
}
pub struct Config {
    pub path: PathBuf,
    pub state: PathBuf,
    pub nodes: Vec<Node>,
    pub source: String,
}

fn read(text: &str) -> Result<Vec<Node>> {
    let doc = text.parse::<DocumentMut>()?;
    let mut nodes = Vec::new();
    if let Some(item) = doc.get("nodes") {
        if item.as_array().is_some_and(|a| a.is_empty()) {
            return Ok(nodes);
        }
        for n in item.as_array_of_tables().context("请使用 [[nodes]] 格式")? {
            let get = |k: &str| n.get(k).and_then(Item::as_str);
            let name = get("name").context("节点缺少名称")?.to_owned();
            ensure!(
                !name.trim().is_empty()
                    && !name.contains(['\0', '\n', '\r'])
                    && !nodes.iter().any(|x: &Node| x.name == name),
                "名称无效或重复"
            );
            let address = get("address").context("节点缺少地址")?.to_owned();
            szut_link::config::endpoint(&address).map_err(anyhow::Error::msg)?;
            let via = get("via").unwrap_or("direct").to_owned();
            ensure!(matches!(via.as_str(), "webvpn" | "direct"), "接入方式错误");
            nodes.push(Node { name, address, via });
        }
    }
    Ok(nodes)
}

impl Config {
    pub fn new(path: PathBuf, state: PathBuf) -> Self {
        Self {
            path,
            state,
            source: String::new(),
            nodes: vec![],
        }
    }
    pub fn load(&mut self) -> Result<usize> {
        let source = fs::read_to_string(&self.path)?;
        let nodes = read(&source)?;
        self.source = source;
        self.nodes = nodes;
        let last = fs::read_to_string(&self.state).unwrap_or_default();
        Ok(self.nodes.iter().position(|n| n.name == last).unwrap_or(0))
    }
    pub fn remember(&self, i: usize) -> Result<()> {
        fs::create_dir_all(self.state.parent().context("状态目录无效")?)?;
        fs::write(&self.state, &self.nodes[i].name)?;
        Ok(())
    }
}

#[derive(serde::Deserialize, Default)]
pub struct Prefs {
    #[serde(default)]
    pub ui: szut_link::config::Options,
    #[serde(default)]
    pub update: szut_link::config::Update,
    #[serde(default)]
    pub discovery: Vec<std::net::Ipv4Addr>,
    pub refresh_interval_secs: Option<u64>,
}
impl Config {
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
        ensure!(
            fs::read_to_string(&self.path)? == self.source,
            "配置已更改，请重启"
        );
        let next = doc.to_string();
        fs::write(&tmp, &next)?;
        fs::rename(tmp, &self.path)?;
        self.source = next;
        Ok(())
    }
}
