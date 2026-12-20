# SZUT Link

轻量级 IPv4 透明代理，支持单播 TCP、UDP 和 ICMP Echo（Ping）。默认转发 `10.0.0.0/8`，保留系统 DNS 和已有本地路由。

[全部下载与校验值](https://github.com/fsfgrafb/szut-link/releases/latest) | [配置](docs/CONFIG.md) | [架构与构建](docs/DESIGN.md) | [测试与验收](docs/TESTING.md)

## Windows 客户端（x64）

只需将图形客户端 [`szut-link-gui.exe`](https://github.com/fsfgrafb/szut-link/releases/latest/download/szut-link-gui.exe) 下载到可写目录，双击运行。按提示登录，默认经 WebVPN 连接主节点。点击首页节点名称可切换到备用节点。

转发需要管理员权限。取消授权后仍可登录和测速，点击首页电源按钮可重新申请。关闭窗口后默认驻留托盘，右键托盘图标可退出。

命令行用户可单独下载 [`szut-link.exe`](https://github.com/fsfgrafb/szut-link/releases/latest/download/szut-link.exe)。在管理员 PowerShell 中运行 `.\szut-link.exe login` 登录，再运行 `.\szut-link.exe` 开启转发。

两个客户端都内置 [Wintun](https://www.wintun.net/)，首次转发时将驱动库缓存到 `%ProgramFiles%\SZUT Link\wintun.dll`，供两者共用。

**v0.6.0 及更早版本需手动升级一次。** 从托盘退出旧版，用新版 `szut-link-gui.exe` 替换原文件。已有 `client.toml` 会保留，可按[配置说明](docs/CONFIG.md)补充备用节点。从 v0.7.0 起，图形客户端默认自动更新，`release.sig` 由程序下载并验证。

## Debian 客户端

以下安装命令以 amd64 为例，版本号请按下载的文件名替换。

```sh
sudo apt install ./szut-link_0.7.0_amd64.deb
sudo szut-link
```

首次运行生成 `client.toml`，默认直连主节点。可用 `--node 名称` 指定节点，按 Ctrl+C 退出。

使用 WebVPN 时，在[客户端配置](docs/CONFIG.md)中设置 `via = "webvpn"`，再运行 `sudo szut-link login`。用 `sudo szut-link probe` 检查节点连接，用 `sudo szut-link logout` 退出登录。

## 自建节点

**仅向可信客户端开放节点。** 直连使用明文 WebSocket，客户端可通过节点访问其可达地址。默认监听 `0.0.0.0:8898`，可在[服务端配置](docs/CONFIG.md)中修改。

Windows x64 下载 [`szut-link-server.exe`](https://github.com/fsfgrafb/szut-link/releases/latest/download/szut-link-server.exe)，在可写目录单独运行，配置文件为同目录的 `server.toml`。支持 TCP 和 UDP，Ping 需要 Linux 节点。

Debian 使用服务端安装包，配置文件为 `/etc/szut-link/server.toml`。

```sh
sudo apt install ./szut-link-server_0.7.0_amd64.deb
sudo systemctl daemon-reload
sudo systemctl enable --now szut-link-server
```

也可直接运行 `szut-link-server`。转发 Ping 需要 Linux 允许服务用户创建 Ping 套接字。
