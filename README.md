# szut-link

Debian 12+ 和 Windows x64 的 IPv4 透明代理。默认接管 `10.0.0.0/8`，保留系统 DNS 和已有本地路由。

### 节点

```sh
sudo apt install ./szut-link-server_0.2.0_amd64.deb
sudo systemctl daemon-reload
sudo systemctl enable --now szut-link-server
```

也可直接运行 `szut-link-server`。默认监听 `0.0.0.0:8898`，可在 [server.toml](examples/server.toml) 中配置，默认路径为 `/etc/szut-link/server.toml`。直连使用明文 WebSocket，节点允许转发到可达地址，只在可信网络开放。

### 客户端

```sh
sudo apt install ./szut-link_0.2.0_amd64.deb
sudo szut-link
```

Ctrl+C 退出。自 v0.1.1 起统一使用一条 WebSocket，删除启动参数 `--low-latency` 即可升级。旧 TOML 的 `mode` 可删除。首次部署先升级节点。

首次运行生成 [client.toml](examples/client.toml)，预置直连 `10.18.47.77`。配置位于运行用户的 `~/.config/szut-link/`。默认恢复上次节点，异常时选择第一项。可用 `--node 名称` 指定节点。

[WebVPN 节点](examples/webvpn.toml) 设置 `via = "webvpn"`，先执行 `sudo szut-link login`，可用 `sudo szut-link probe` 验证连接。`logout` 清除缓存。日志位于运行用户的 `~/.local/state/szut-link/logs/`。

### 可选桌面程序

```sh
sudo apt install ./szut-link_0.2.0_amd64.deb ./szut-link-gui_0.2.0_all.deb
szut-link-gui
```

窗口可编辑、删除节点，检测选中节点 RTT，显示实时上下行。通过系统授权启动 CLI。邮箱和短信登录在窗口中完成。微信扫码需安装可选组件 `sudo apt install python3-pyqt6.qtwebengine`，扫码后点击验证会话。

### Windows x64 客户端

解压 Release 的 Windows zip，在管理员 PowerShell 中运行 `.\szut-link.exe`。图形版需 Python 3.11+ 和 Tk，运行 `python .\szut-link-gui.pyw`。扫码另装 `python -m pip install PyQt6-WebEngine`。请保留同目录的 [Wintun](https://www.wintun.net/) DLL。

### 游戏与诊断

升级节点后支持 IPv4 Ping。节点需允许当前服务用户使用 Linux ping socket。局域网发现默认关闭，可在首个 `[[nodes]]` 前填写 `discovery = ["10.23.46.255", "239.23.45.67"]`，按实际子网广播地址和游戏组播地址替换。支持主动查询和单播回复，不能代替完整二层局域网。

[架构与构建](DESIGN.md) · [测试](TESTING.md) · [实测](NOTES.md)

## 发布

[GitHub Releases](https://github.com/fsfgrafb/szut-link/releases) 提供 Debian 安装包、完整压缩包和 SHA256SUMS。更新 `crates/link/Cargo.toml` 版本并同步 Cargo.lock，合入 main 后通过 CI 即发布新版本。
