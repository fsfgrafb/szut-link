# SZUT Link 设计与构建

## 分层

- `src/network` 处理帧协议和流控，`src/client` 管理 TUN 和路由，`src/server` 负责节点转发。
- `src/config` 解析[配置](CONFIG.md)，GUI 和 CLI 共用节点、路由和超时校验。
- `src/gui` 使用 Slint 软件渲染。Windows 发布版以 `--worker` 参数启动自身的子进程，复用 `src/cli` 的登录、续期、测速和隧道逻辑。图形端通过管道收发状态和控制消息，退出时关闭管道通知转发进程。
- `src/client/routes.rs` 根据客户端配置、传输入口和系统路由生成 IPv4 前缀。Linux 和 Windows 共用计算逻辑，各自负责系统路由的读取和写入。

## 数据路径

节点代为连接目标，目标看到节点的源地址。无须开启内核转发或配置 NAT。客户端采用三层 TUN，仅转发 IPv4 单播 TCP、UDP 和 ICMP Echo。

```mermaid
flowchart LR
  App[应用] --> Kernel{内核路由}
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

每个客户端通过一条 WebSocket 转发流量。每个节点可同时服务多个客户端。消息由类型、连接内递增的流 ID 和载荷组成。WebSocket 心跳与节点探测独立。

- TCP 首次访问才建流。同一活跃四元组的重复 SYN 不再触发第二次远端拨号。取消建流会中断节点拨号。读写方向独立推进，任一端半关闭后另一方向仍可发送。单流最多 16 个数据帧在途。节点启用 TCP keepalive 回收失联对端。
- UDP 按源和目标地址、端口维护映射。队列积压时仅丢弃装不下的数据报。默认客户端 120 秒、节点 150 秒无活动后回收。MTU 为 1400，IPv4 UDP 按需重组和分片，最多暂存 32 组，每组最多 128 片，15 秒过期。达到容量时淘汰最早的不完整组。
- ICMP 仅处理未分片的 IPv4 Echo。节点通过 Linux 数据报 Ping 套接字发出请求，收到匹配的回显后，客户端还原标识、序号和负载。TTL 是重建值，不支持 traceroute。
- 所有流共用有序写队列。等待写入容量时仍可处理收包、定时器和退出事件。探测从写出后计时。
- 连接中断时释放旧流和 TUN，重试从约 1 秒开始倍增，最高 300 秒。稳定 30 秒后重置退避。应用需重新建立原 TCP 连接。客户端默认每 60 秒发送 Ping，等待 Pong 上限 60 秒。

## 诊断

- 首页可见时复用一个测速进程，默认每 5 秒测当前节点。每次按节点配置新建独立 WebSocket，只计节点协议握手的往返时间。下载数据不会在同一连接上排到探测前面，共享带宽拥塞仍会影响结果。离开首页后结束测速进程。
- 连接时长从隧道就绪开始，按单调时钟计算。首页每秒更新显示，恢复窗口或切回首页时立即同步，独立于流量采样。
- 转发隧道内的 UDP 建流响应只用于健康检查和日志，不发送 UDP 载荷。只回 Pong 不能证明节点可用。连续 3 次业务探测超时且没有其他节点响应时重连。

### 连接日志

客户端记录应用流量的时间、协议、状态和目标 IP 与端口。收到节点的 READY 才记为建立，确认前关闭或超时记为连接失败。UDP 建立表示节点已创建套接字，无法证明目标服务可达。空闲回收记为断开。新版节点在 UDP 套接字出错时附带 CLOSE 错误标记，旧节点的空 CLOSE 只能显示为断开。心跳和内部测速不产生连接日志。

转发线程将会话变化和异常摘要放入队列，后台最多攒 40 ms 或约 16 KiB 后批量输出。图形端通过独立管道写入 `gui.log`，界面保留最近 1000 条。队列达到 8192 条后省略超出的事件，写入恢复时报告数量。

诊断复用每秒一次的定时器。仅在本地丢包、同一方向的队列连续两次采样满载或定时器迟到至少 100 ms 时记录警告。持续异常每 10 秒最多汇总一次，断开时补记余量。丢包数只包含客户端可确认的丢弃，无法据此推算端到端丢包率。

## 路由与运行

客户端从 `routes` 扣除 `exclude`、传输端点和系统已有的非默认 IPv4 路由，将剩余前缀绑定到临时接口 `szut0`。关闭接口时内核回收路由。系统 DNS、默认路由和 IPv6 保持不变。强制绑定物理网卡的应用可能绕过 TUN。

Linux 客户端需要 iproute2、`/dev/net/tun` 和网络管理权限，使用 `ip monitor` 监听网络变化并重算路由。Windows 每 3 秒核对系统路由表。

节点的 systemd 服务使用 `DynamicUser` 和 `Restart=on-failure`，安装后需显式启用。CLI 和节点日志在单文件达到 16 MiB 或跨日时轮换，归档保留 7 天，总量上限约 128 MiB。

## 构建

在 Debian amd64 的项目根目录运行 `cargo build --release --locked` 和 `bash tools/build/package.sh`，生成客户端和服务端两个 deb。构建时另生成供 CI 验收的 tar 包和校验文件。

在 Windows x64 的项目根目录用 PowerShell 构建发布版。

```powershell
./tools/build/windows.ps1
```

脚本下载并校验 Wintun，在 `dist/windows/` 生成可独立运行的 `szut-link-gui.exe`、`szut-link.exe` 和 `szut-link-server.exe`。加 `-PrepareOnly` 可只准备 Wintun。

两个客户端均以 `portable` 特性内置 Wintun。首次转发时将 DLL 写入 `%ProgramFiles%\SZUT Link\wintun.dll`，后续加载前与内置副本逐字节校验。服务端以 `server` 特性单独构建。

`gui-smoke` 仅用于 Windows 验收，包含截图和模拟输入。`bench-netns` 供本地基准脚本使用，会改变队列、路由监控和健康检查行为。发布构建不要启用这两个功能或使用 `--all-features`。

### 开发构建

在仓库根目录按需运行。以下命令均未启用 `portable`。此时 Windows GUI 调用同目录的 `szut-link.exe`，CLI 开启转发时需要同目录的 `wintun.dll`。

```sh
cargo build --locked --no-default-features --features server --bin szut-link-server
cargo build --locked --no-default-features --features client --bin szut-link
cargo build --locked --no-default-features --features webvpn --bin szut-link
cargo build --locked --no-default-features --features gui --bin szut-link-gui
```

`client` 只支持直连，`webvpn` 包含直连。最后一条在 Windows 执行。
