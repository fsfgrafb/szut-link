# szut-link

Debian 12+ amd64 的 IPv4 TCP/UDP 透明代理。默认接管 `10.0.0.0/8`，保留系统 DNS 和已有本地路由。

### 节点

```sh
sudo apt install ./szut-link-server_0.1.1_amd64.deb
sudo systemctl daemon-reload
sudo systemctl enable --now szut-link-server
```

也可直接运行 `szut-link-server`。默认监听 `0.0.0.0:8898`，可在 [server.toml](examples/server.toml) 中配置，默认路径为 `/etc/szut-link/server.toml`。直连使用明文 WebSocket，节点允许转发到可达地址，只在可信网络开放。

### 客户端

```sh
sudo apt install ./szut-link_0.1.1_amd64.deb
sudo szut-link
```

Ctrl+C 退出。自 v0.1.1 起统一使用一条 WebSocket，删除启动参数 `--low-latency` 即可升级。旧 TOML 的 `mode` 可删除。首次部署先升级节点。

首次运行生成 [client.toml](examples/client.toml)，预置直连 `10.18.47.77`。配置位于运行用户的 `~/.config/szut-link/`。默认恢复上次节点，异常时选择第一项。可用 `--node 名称` 指定节点。

[WebVPN 节点](examples/webvpn.toml) 设置 `via = "webvpn"`，先执行 `sudo szut-link login`，可用 `sudo szut-link probe` 验证连接。`logout` 清除缓存。日志位于运行用户的 `~/.local/state/szut-link/logs/`。

### 可选桌面程序

```sh
sudo apt install ./szut-link_0.1.1_amd64.deb ./szut-link-gui_0.1.1_all.deb
szut-link-gui
```

桌面窗口使用当前用户配置，通过系统授权启动 CLI。WebVPN 登录按钮会打开终端。需要可用的图形授权代理、终端和 TUN。

[架构与构建](DESIGN.md) · [测试](TESTING.md) · [实测](NOTES.md)

## 发布

[GitHub Releases](https://github.com/fsfgrafb/szut-link/releases) 提供 Debian 安装包、完整压缩包和 SHA256SUMS。更新 `crates/link/Cargo.toml` 版本并同步 Cargo.lock，合入 main 后通过 CI 即发布新版本。
