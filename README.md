# SZUT Link

轻量级 IPv4 透明代理。默认接管 `10.0.0.0/8`，保留系统 DNS 和已有本地路由。

### 节点安装（.deb）

```sh
sudo apt install ./szut-link-server_0.6.0_amd64.deb
sudo systemctl daemon-reload
sudo systemctl enable --now szut-link-server
```

也可直接运行 `szut-link-server`。默认监听 `0.0.0.0:8898`，可在 [server.toml](docs/CONFIG.md) 中配置，默认路径为 `/etc/szut-link/server.toml`。直连使用明文 WebSocket，节点允许转发到可达地址，只在可信网络开放。

### 图形客户端

解压后双击 `szut-link-gui.exe`，程序会在启动时向 Windows 申请管理员权限，以便创建虚拟网卡和配置路由。取消授权仍可登录、测速和自动续期。再次点击首页电源按钮或托盘中的“开启转发”即可重新申请，授权后自动开启转发。保留同目录的 [Wintun](https://www.wintun.net/) DLL。也可以单独使用 `szut-link.exe`，微信扫码在窗口或终端完成。

便携版首次运行在程序旁生成 `client.toml`，默认经 WebVPN 连接主节点 `10.18.47.77`。已有配置保留。窗口支持切换、测速和实时流量。默认关闭窗口后驻留托盘，右键退出。无需 Python 或浏览器组件。

### 命令行客户端（.deb）

已有旧版桌面包时，在下面的安装命令末尾追加 `szut-link-gui-` 同时卸载旧版窗口。

```sh
sudo apt install ./szut-link_0.6.0_amd64.deb
sudo szut-link
```

Ctrl+C 退出。自 v0.1.1 起统一使用一条 WebSocket，删除启动参数 `--low-latency` 即可升级。旧 TOML 的 `mode` 可删除。首次部署先升级节点。

首次运行生成 [client.toml](docs/CONFIG.md)，预置主节点，直连 `10.18.47.77`。.deb 安装版使用运行用户的 `~/.config/szut-link/`。默认恢复上次节点，异常时选择第一项。可用 `--node 名称` 指定节点。

[WebVPN 节点](docs/CONFIG.md) 设置 `via = "webvpn"`，先执行 `sudo szut-link login`，可用 `sudo szut-link probe` 验证连接。`logout` 清除缓存。日志位于运行用户的 `~/.local/state/szut-link/logs/`。

### 转发与诊断

客户端仅转发 IPv4 单播 TCP、UDP 和 ICMP Echo（Ping）。节点需允许当前服务用户使用 Linux ping socket。

[架构与构建](docs/DESIGN.md) | [测试](docs/TESTING.md) | [实测](docs/NOTES.md)

## 发布

[GitHub Releases](https://github.com/fsfgrafb/szut-link/releases) 提供 .deb 安装包、完整压缩包和 SHA256SUMS。更新 Cargo.toml 和 Cargo.lock，合入 main 后通过 CI 即发布新版本。
