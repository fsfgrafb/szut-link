# 配置

便携版按可执行文件所在目录查找配置，与启动时的工作目录无关。首次启动时 Windows 窗口和 CLI 共用 `client.toml`，服务端创建 `server.toml`。已有文件不会被覆盖。请解压到可写目录，旧版用户可手动复制原有配置。CLI 使用 `-c 文件路径` 指定已有配置。

Linux 安装到 `/usr/bin` 或 `/usr/local/bin` 时，客户端使用 `$XDG_CONFIG_HOME/szut-link/client.toml`，默认在 `~/.config/szut-link/` 下。服务端读取 `/etc/szut-link/server.toml`，缺失时使用内置默认值。登录态、上次节点和日志继续保存在用户状态目录。

## 客户端

首次生成的文件只包含第一个节点的名称和地址。以下示例展开常用默认值。全局选项写在第一个节点之前。需要排除子网时可设置 `exclude = ["10.1.0.0/16"]`。

```toml
routes = ["10.0.0.0/8"]
exclude = []
icmp = true
discovery = [] # e.g. ["10.23.46.255", "239.23.45.67"]
refresh_interval_secs = 600
ping_interval_secs = 60
pong_timeout_secs = 60
udp_idle_secs = 120

[[nodes]]
name = "core"
address = "10.18.47.77"
via = "direct"

```

使用 WebVPN 时将节点的 `via` 改为 `"webvpn"` 并登录。地址省略端口时使用 8898。可追加多个 `[[nodes]]`，节点名称须唯一。

## 服务端

```toml
listen = "0.0.0.0:8898"
udp_idle_secs = 150

```
