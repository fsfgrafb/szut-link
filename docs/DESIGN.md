# SZUT Link 设计与构建

## 分层

- `src/network` 处理公共帧协议和流控，`src/client` 负责 TUN 和路由，`src/server` 负责节点转发，`src/webvpn` 提供认证和会话能力。两个 CLI 负责参数、交互、信号和重连生命周期。
- `src/config` 提供客户端和服务端的配置解析。GUI、CLI 共用节点、路由和超时校验。默认端口 8898。
- 可选的 `src/gui` 模块通过 Slint 软件渲染界面，平台模块对接托盘与启动项。窗口通过 CLI 调用网络功能，关闭管道通知 CLI 退出。无需常驻守护进程。
- `tools/test/stack_probe.rs`、`src/routes` 保留原型和验证用例。运行时的路由逻辑位于客户端库。

## 数据路径

节点代为连接目标，目标看到节点的源地址。无须开启内核转发或配置 NAT。客户端采用三层 TUN，仅转发 IPv4 单播 TCP、UDP 和 ICMP Echo。

```mermaid
flowchart LR
  App[浏览器或游戏] --> Kernel{内核路由}
  Kernel -->|命中| TUN --> Stack[用户态协议栈]
  Kernel -->|其他| LAN[原网络]
  Stack --> Flows[会话表] --> WS[WebSocket]
  WS --> Node[节点] --> Target[目标套接字]
```

```mermaid
sequenceDiagram
  participant App as 应用
  participant C as 客户端
  participant S as 节点
  participant T as TCP 目标
  App->>C: 向原目标发起连接
  C->>S: OPEN 目标 IP 和端口
  S->>T: connect
  S-->>C: READY 或 CLOSE
  App->>C: 请求并关闭写方向
  C->>S: DATA 后发送 EOF
  S->>T: 写入并关闭写方向
  T-->>S: 响应
  S-->>C: DATA 和反向 EOF
  C-->>App: 交付剩余响应
```

## 连接与流

每个客户端只连当前节点的一条 WebSocket，TCP 读取上限 64 KiB，客户端使用一个 Tokio 工作线程。每个节点可同时服务多个客户端。消息以类型、连接内流 ID 和载荷组成。新流 ID 在连接内递增。WebSocket 心跳与节点探测独立。

- TCP 首次访问才建流。同一活跃四元组的重复 SYN 不再触发第二次远端拨号。取消建流会中断节点拨号。读写方向独立推进，任一端半关闭后另一方向仍可发送。单流最多 16 个数据帧在途。节点启用 TCP keepalive 回收失联对端。
- UDP 按源和目标地址、端口维护映射。队列积压时仅丢弃装不下的数据报。默认客户端 120 秒、节点 150 秒无活动后回收。MTU 为 1400，IPv4 UDP 按需重组和分片，最多暂存 32 组，每组最多 128 片，15 秒过期。达到容量时淘汰最早的不完整组。
- 所有流共用有序写队列。调度循环在等待写入容量时继续处理收包、定时器与退出。探测从写出后计时。节点对接入错误退避重试，Ping 有自己的并发计数。
- 连接中断时释放旧流和 TUN，重试从约 1 秒开始倍增，最高 300 秒。稳定 30 秒后重置退避。应用需重新建立原 TCP 连接。客户端默认每 60 秒发送 Ping，等待 Pong 上限 60 秒。
- 游戏单独运行时，双连接没有带来稳定的延迟改善。单连接配合较大的 TCP 读取块能减少批量传输时的 CPU 开销。

## 诊断

- 首页延迟来自独立短连接上的节点协议握手。按节点配置直连或经 WebVPN，默认每 5 秒测一次，隐藏或最小化时暂停。计时从 WebSocket 建立后开始，不含认证和建连耗时。共享带宽拥塞仍会影响结果。
- 转发隧道内的 UDP 建流响应只用于健康检查和日志，不发送 UDP 载荷。只回 Pong 不能证明节点可用。连续 3 次业务探测超时且没有其他节点响应时重连。

### 连接日志

客户端记录应用流量的时间、协议、状态和目标 IP 与端口。收到节点的 READY 才记为建立，确认前关闭或超时记为连接失败。UDP 建立表示节点已创建套接字，无法证明目标服务可达。空闲回收记为断开。新版节点在 UDP 套接字出错时附带 CLOSE 错误标记，旧节点的空 CLOSE 只能显示为断开。心跳和内部测速不产生连接日志。

转发线程只在会话变化时尝试入队。后台最多攒 40 ms 或约 16 KiB 后批量输出，图形端使用独立管道写入 `gui.log`，界面保留最近 1000 条。队列达到 8192 条后省略超出的事件，写入恢复时报告数量。
- ICMP 仅处理未分片的 IPv4 Echo。节点通过 Linux 数据报 Ping 套接字发出请求，收到匹配的回显后，客户端还原标识、序号和负载。TTL 是重建值，不支持 traceroute。

## 路由与状态

默认接管 10.0.0.0/8。建立 TUN 前从 routes 扣除 exclude、传输入口 IPv4 和主路由表已有的 IPv4 前缀。其余路由绑定非持久 szut0，设备关闭时内核回收路由。保持默认路由、系统 DNS 和 IPv6。Linux 使用 ip monitor 合并网络事件后重算路由，Windows 每 3 秒核对系统路由表。仅更改虚拟接口上的路由。应用强制绑定物理网卡时流量可能不经过 TUN。Linux 客户端需要 iproute2、/dev/net/tun 和网络管理权限。

首次启动预置一个主节点，节点名须唯一。上次节点名保存在状态目录的 last-node 中。缺失或已删除时选第一项。显式指定不存在的节点会报错。节点由 client.toml 管理。空配置在窗口显示提示。

## 认证与运行

图形端启动的转发进程只用 stdin 检测父进程退出。登录过期、统计和生命周期事件共用 stderr，避免双管道乱序。退出登录时等写票据的进程结束再清除缓存。独立命令行仍支持交互登录。

直连节点无需登录。WebVPN 支持扫码和手机、邮箱验证码登录。CLI 负责认证、验票和续期，GUI 负责交互。只有验证当前会话有效后才保存票据。登录会话默认每 600 秒续期，重连读取更新后的票据。使用说明见[客户端配置](CONFIG.md)。

服务端无参数时读取 /etc/szut-link/server.toml，缺省使用内置配置。systemd 以 DynamicUser 运行，Restart=on-failure，安装后需显式启用。日志独立于终端，时间精确到毫秒。单文件达到 16 MiB 或跨日时轮换，归档保存 7 天，总量上限约 128 MiB。终端支持 NO_COLOR。

## 构建

在 Debian amd64 的项目根目录运行 `cargo build --workspace --release --locked`，执行 `bash tools/build/package.sh` 生成两个独立 deb 和一个完整 tar 包。仅构建节点可用 `cargo build -p szut-link --no-default-features --features server --bin szut-link-server --release --locked`。CLI 和节点无需图形依赖。deb 安装至 /usr/bin，tar 包为 /usr/local/bin，避免混装。


Windows 使用 `cargo build --release --locked --features gui`，执行 `./tools/build/windows.ps1` 打包。网络核心和桌面窗口均不需要 Python。

### 单独编译

在仓库根目录按需运行。GUI 管理同目录的 CLI 进程，使用时需要同时放置客户端和 Wintun。

```sh
cargo build --locked --no-default-features --features server --bin szut-link-server
cargo build --locked --no-default-features --features client --bin szut-link
cargo build --locked --no-default-features --features webvpn --bin szut-link
cargo build --locked --no-default-features --features gui --bin szut-link-gui
```

`client` 只支持直连，`webvpn` 包含直连。最后一条在 Windows 执行。
