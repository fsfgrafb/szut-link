use anyhow::{Context, Result, bail, ensure};
use std::{fs, io::Write, path::PathBuf};
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, value};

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
    source: String,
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
            szut_config::endpoint(&address).map_err(anyhow::Error::msg)?;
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
    pub fn change(&mut self, idx: Option<usize>, node: Option<Node>) -> Result<usize> {
        let mut doc = self.source.parse::<DocumentMut>()?;
        if self.nodes.is_empty() {
            doc["nodes"] = Item::ArrayOfTables(ArrayOfTables::new());
        }
        let list = doc["nodes"]
            .as_array_of_tables_mut()
            .context("无法编辑节点")?;
        let selected = if let Some(n) = node {
            let i = idx.unwrap_or(list.len());
            if idx.is_none() {
                list.push(Table::new());
            }
            let table = list.get_mut(i).context("节点已变更")?;
            table["name"] = value(n.name);
            table["address"] = value(n.address);
            table["via"] = value(n.via);
            i
        } else if let Some(i) = idx {
            ensure!(i < list.len(), "节点已变更");
            list.remove(i);
            0
        } else {
            bail!("请选择节点")
        };
        let next = doc.to_string();
        let nodes = read(&next)?;
        let tmp = self
            .path
            .with_extension(format!("{}.tmp", std::process::id()));
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        let result = (|| -> Result<()> {
            file.write_all(next.as_bytes())?;
            file.sync_all()?;
            drop(file);
            if !nodes.is_empty() {
                let check = super::cli(false)?
                    .arg("-c")
                    .arg(&tmp)
                    .arg("check")
                    .output()?;
                ensure!(
                    check.status.success(),
                    "{}",
                    String::from_utf8_lossy(&check.stderr)
                );
            }
            ensure!(
                fs::read_to_string(&self.path)? == self.source,
                "配置已变更，请刷新"
            );
            fs::rename(&tmp, &self.path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(tmp);
        }
        result?;
        self.nodes = nodes;
        self.source = next;
        Ok(selected)
    }
}

#[test]
fn parse_nodes() {
    assert!(read("nodes=[]").unwrap().is_empty());
    let one = "[[nodes]]\nname='A'\naddress='192.0.2.1'\n";
    assert_eq!(read(one).unwrap()[0].via, "direct");
    assert!(read(&one.repeat(2)).is_err());
    assert!(read(&one.replace("192.0.2.1", "bad")).is_err());
}
