# 配置

便携版按可执行文件所在目录查找配置，与启动时的工作目录无关。首次启动时 Windows 窗口和 CLI 共用 `client.toml`，服务端创建 `server.toml`。已有文件不会被覆盖。请解压到可写目录，旧版用户可手动复制原有配置。CLI 使用 `-c 文件路径` 指定已有配置。

Linux 安装到 `/usr/bin` 或 `/usr/local/bin` 时，客户端使用 `$XDG_CONFIG_HOME/szut-link/client.toml`，默认在 `~/.config/szut-link/` 下。服务端读取 `/etc/szut-link/server.toml`，缺失时使用内置默认值。登录态、上次节点和日志继续保存在用户状态目录。

## 客户端

Windows 便携版首次启动默认经 WebVPN 连接主节点。其他平台和不含 WebVPN 的 CLI 默认直连。已有配置不变。下方直连示例使用文档保留地址，使用时将 `address` 替换为自己的节点地址。全局选项写在第一个节点之前。需要排除子网时可设置 `exclude = ["10.1.0.0/16"]`。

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
address = "192.0.2.1"
via = "direct"

```

使用 WebVPN 时将节点的 `via` 改为 `"webvpn"` 并登录。地址省略端口时使用 8898。可追加多个 `[[nodes]]`，节点名称须唯一。

`routes` 指定转发的 IPv4 单播网段。`icmp` 控制 ICMP Echo（Ping）转发，关闭后仍可转发 TCP 和 UDP。

`ping_interval_secs` 和 `pong_timeout_secs` 控制 WebSocket 心跳。隧道内探测按 `probe_interval_secs` 调度，写出后最多等待 `probe_timeout_secs` 秒。连续 `probe_misses` 次超时且没有其他节点响应才重连。单条 TCP 建流最多等待 `flow_open_timeout_secs` 秒。以上参数均须为正整数。

首页按同一间隔独立测速。建立连接和握手共用一次 `probe_timeout_secs` 预算，显示值仅计节点协议往返时间。经 WebVPN 时复用缓存票据，不额外续期。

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

- 第一次启动默认开启转发。开关只控制转发，切换节点保留开关状态。直连无需登录。Windows 图形客户端在手动启动、开机自启或更新后重启时检查当前权限。缺少管理员权限时，会向系统申请一次授权。是否显示 UAC 确认框取决于系统策略。取消或未获得授权时暂停转发，保留登录、测速和续期，不覆盖上次保存的开关状态。点击首页电源按钮或托盘中的“开启转发”会再次申请授权，成功后自动开启转发。
- 只要客户端仍在运行且存在 WebVPN 登录凭证，即使转发关闭、网卡创建失败或正在重连，也会按 `refresh_interval_secs` 定时尝试续期，默认间隔 600 秒。网络暂时异常时保留凭证，服务端确认过期后需要重新登录。
- 登录页会记住上次选择的登录方式，并分别预填手机号和邮箱。账号保存在当前 Windows 用户的状态目录中，文件为 `login.dat`，使用 DPAPI 加密。验证码和密码不保存在这个文件里。清空账号后切换登录方式即可忘记该账号。
- 扫码默认选微信，点击左边的企业微信图标即可切换。二维码过期会自动刷新，也可以悬停手动刷新。命令行使用 `szut-link login --wechat` 或 `szut-link login --wecom`。
- 手机或邮箱已有验证码时，直接填入并点“登录”即可，重启客户端后也可以这样操作。只有点“获取验证码”才会请求新码。验证码是否有效由学校判定。
- 如果学校返回修改密码页，输入一次当前统一身份认证密码并点“确认激活”。客户端会用同一个密码填写原密码、新密码和确认密码。如果学校不允许新旧密码相同，请到学校认证页面完成改密。
- 登录页可切换到直连节点。首次验票遇到网络故障时，保留缓存并从 2 秒起退避重试，最长 30 秒。缓存损坏或确认失效时返回登录页。
- 未接管任何路由时电源图标变为橙色，请检查日志中的路由提示。关闭转发后，窗口隐藏或最小化会暂停独立测速。展开列表时最多并发测 4 个节点。直连候选如果会经由当前隧道，跳过该次测速，关闭转发后可重新检测。
- 主题仅支持 `light`、`dark`、`system`，更新源仅支持 `github`。拼写错误会提示配置无效。旧版的 `discovery`、`ui.broadcast` 和 `ui.multicast` 仍可读取，不会启用发现功能。
- 日志页按时间顺序显示最近 1000 条记录。GUI 日志达到 2 MiB 后轮转，保留上一份 `gui.log.1`。
- 托盘启用时关闭窗口会隐藏，右键托盘选择退出。禁用托盘时关闭即退出。开机自启通过设置页注册，移动程序后需重新开关。
- 图形客户端启动时在后台查询 GitHub 发布页的最新稳定版，使用系统 PowerShell 下载并校验发布签名。下次启动前再次校验，更新同目录两个程序和 Wintun。从 0.6.0 更新到后续版本时，新版需在 25 秒内完成界面初始化并确认版本，失败则尝试恢复旧版。关闭自动更新会暂停安装。检查失败会在日志里记录原因，一小时内重启会跳过检查。
