# SZUT Link

轻量级 IPv4 透明代理，支持单播 TCP、UDP 和 ICMP Echo（Ping）。默认转发 `10.0.0.0/8`，保留系统 DNS 和已有本地路由。

[下载 Windows 便携版](https://github.com/fsfgrafb/szut-link/releases/latest/download/szut-link-windows-amd64.zip) | [全部安装包与校验值](https://github.com/fsfgrafb/szut-link/releases/latest) | [配置](docs/CONFIG.md) | [架构与构建](docs/DESIGN.md) | [测试与验收](docs/TESTING.md)

## Windows 客户端

1. 解压完整便携包到可写目录，保留同目录的 `szut-link.exe` 和 [`wintun.dll`](https://www.wintun.net/)。
2. 双击 `szut-link-gui.exe`。创建虚拟网卡和配置路由需要管理员权限。取消授权后仍可登录和测速，点击首页电源按钮可重新申请。
3. 首次运行按提示登录，默认经 WebVPN 连接主节点。点击首页节点名称可切换到备用节点。升级保留已有 `client.toml`，可按[配置说明](docs/CONFIG.md)补充节点。

默认关闭窗口后驻留托盘。要退出程序，右键托盘图标并选择“退出”。

## Debian 客户端

以下安装命令以 amd64 为例，版本号请按下载的文件名替换。

```sh
sudo apt install ./szut-link_0.7.0_amd64.deb
sudo szut-link
```

首次运行生成 `client.toml`，默认直连主节点。可用 `--node 名称` 指定节点，按 Ctrl+C 退出。

使用 WebVPN 时，在[客户端配置](docs/CONFIG.md)中设置 `via = "webvpn"`，再运行 `sudo szut-link login`。用 `sudo szut-link probe` 检查节点连接，用 `sudo szut-link logout` 退出登录。

## 自建节点

**仅向可信客户端开放节点。** 直连使用明文 WebSocket，客户端可通过节点访问其可达地址。默认监听 `0.0.0.0:8898`，启动前可在 `/etc/szut-link/server.toml` 中[修改监听地址](docs/CONFIG.md)。

Windows 下载[独立服务端](https://github.com/fsfgrafb/szut-link/releases/latest/download/szut-link-server-windows-amd64.exe)，在可写目录运行，配置文件为同目录的 `server.toml`。支持 TCP 和 UDP，Ping 需要 Linux 节点。

Debian 使用服务端安装包。

```sh
sudo apt install ./szut-link-server_0.7.0_amd64.deb
sudo systemctl daemon-reload
sudo systemctl enable --now szut-link-server
```

也可直接运行 `szut-link-server`。转发 Ping 需要 Linux 允许服务用户创建 Ping 套接字。
