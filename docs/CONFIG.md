# 配置

Windows 发布的三个程序均可独立运行。首次运行在程序目录生成配置，保留已有文件。图形客户端与 CLI 放在同一目录时共用 `client.toml`，服务端使用 `server.toml`。CLI 可用 `-c 文件路径` 指定已有配置。

Linux 安装到 `/usr/bin` 或 `/usr/local/bin` 时，客户端配置默认在运行用户的 `~/.config/szut-link/client.toml`，日志在 `~/.local/state/szut-link/logs/`。可通过 `XDG_CONFIG_HOME` 和 `XDG_STATE_HOME` 更改对应的根目录。服务端读取 `/etc/szut-link/server.toml`，缺失时使用内置默认值。

## 客户端

首次运行生成主节点和备用节点。Windows 发布版默认经 WebVPN 连接，其他平台和不含 WebVPN 的 CLI 默认直连。全局参数写在第一个配置节之前。

```toml
routes = ["10.0.0.0/8"]
exclude = []
icmp = true
refresh_interval_secs = 600
ping_interval_secs = 60
pong_timeout_secs = 60
probe_interval_secs = 5
probe_timeout_secs = 5
probe_misses = 3
flow_open_timeout_secs = 15
udp_idle_secs = 120

[[nodes]]
name = "主节点"
address = "10.18.47.77"
via = "webvpn"

[[nodes]]
name = "备用节点"
address = "10.18.47.67"
via = "webvpn"
```

已有配置不会被覆盖。只需补充备用节点时，复制第二段 `[[nodes]]` 到文件末尾。直连时将 `via` 改为 `"direct"`。

每个节点占一个 `[[nodes]]`，名称须唯一。地址填写 IPv4，可附端口，默认端口为 8898。直连无需登录，使用 WebVPN 时设为 `via = "webvpn"` 并登录。启动时优先恢复上次节点，找不到时选列表第一项。

`routes` 指定转发的 IPv4 单播网段，`exclude` 指定排除的网段。客户端还会排除传输端点和系统已有的非默认路由。`icmp` 仅控制 Ping 转发。

时间参数和次数均为正整数。客户端按 `refresh_interval_secs` 续期 WebVPN 会话，按 `udp_idle_secs` 回收空闲 UDP 映射，TCP 建流最多等待 `flow_open_timeout_secs` 秒。

`ping_interval_secs` 和 `pong_timeout_secs` 控制 WebSocket 心跳。隧道内探测按 `probe_interval_secs` 调度，写出后最多等待 `probe_timeout_secs` 秒。连续 `probe_misses` 次超时且没有其他节点响应才重连。

仅在首页可见时，客户端按同一间隔独立测量当前节点延迟。回到首页时若结果已过期则立即重测。建连和握手共用 `probe_timeout_secs`，显示值仅计节点协议往返时间。

## 服务端

```toml
listen = "0.0.0.0:8898"
udp_idle_secs = 150
```

## 图形客户端

以下各节放在顶层，节点仍由 `[[nodes]]` 管理。修改配置文件后重启程序。

```toml
[ui]
theme = "system" # light、dark 或 system
tray = true
autostart = false
remember_connection = true

[update]
enabled = true
source = "github"
```

- 首次运行默认开启转发。切换节点保留开关状态。取消管理员授权后，可从首页或托盘重新开启转发。关闭转发期间仍会自动续期，登录过期后按提示重新登录。
- WebVPN 支持扫码、手机和邮箱登录。扫码首次默认微信，可切换企业微信。客户端记住登录方式和扫码偏好，按用户加密保存账号，不保存密码或验证码。清空账号后切换登录方式即可忘记该账号。
- 未接管任何路由时电源图标变为橙色，请检查日志中的路由提示。展开列表时最多并发测 4 个节点。直连候选如果会经由当前隧道，跳过该次测速，关闭转发后可重新检测。
- 日志页按时间顺序显示最近 1000 条记录。GUI 日志达到 2 MiB 后轮转，保留上一份 `gui.log.1`。
- 托盘启用时关闭窗口会隐藏，右键托盘选择退出。禁用托盘时关闭即退出。开机自启通过设置页注册，移动程序后需重新开关。
- v0.6.0 及更早版本需先[手动升级](../README.md)一次。新版默认在启动时检查 GitHub 稳定版，下载图形客户端和 `release.sig`，验证版本号与文件摘要的签名后在下次启动时安装。启动失败时尝试回退。关闭自动更新会暂停安装。独立 CLI 和服务端需另行更新。
