# szut-link 设计与构建

## 分层原则

核心能力全部做成库，应用程序只负责交互和生命周期管理。CLI 和 GUI 共用同一套配置、认证、路由、建流和清理逻辑。

## 数据路径

浏览器访问 192.0.2.10:80 → Linux 路由 → TUN → 用户态 TCP 栈 → OPEN → WebSocket → 服务端 TCP socket → 目标。响应沿原流返回。目标看到服务端源地址。服务端无需修改上游网关、开启 IP 转发或配置 NAT。

- 首版仅 IPv4。客户端用成熟用户态协议栈处理 TCP 序号、窗口、重传和半关闭。验证候选栈能接受任意目标并保留原地址。远端拒绝连接时重置本地流。
- UDP 按协议、源和目的 IP 与端口组成的五元组分配会话，每个数据报独立封帧，保留空报文。服务端每会话一个 connected UDP socket，空闲超时回收。回复用原目标作为源地址。
- 标准模式与节点建立一条长连接。TCP 写满时暂停对应流读取，接收端拥塞无法继续缓存时只重置该流。外层 TCP 丢包会阻塞同连接的流，低延迟模式将 UDP 单独放在第二条连接。
- 不承诺 ICMP、IPv6 或自动切换 DNS。首版以 HTTP、SSH 和 UDP 回显验收。

## 按需建流

用户点击连接时建立外层 WebSocket，就绪后启用路由。CIDR 只决定哪些包进入 TUN，不预建任何目标连接。每条新 TCP 连接分配一个逻辑流，双向结束或重置后释放。UDP 首包创建会话，同五元组复用，空闲超时回收。空闲时仅保留外层连接和必要的控制状态。

## 游戏联机范围

首版支持 IPv4 单播 TCP 和 UDP，优先验证按 IP 直连。目标 DNS 服务器在路由范围内时，普通 DNS 请求可随 TCP/UDP 转发。广播和组播发现不在首版范围内，自动搜房可能不可用。若具体游戏需要，再评估针对该游戏的发现机制。诊断优先显示隧道延迟和目标连接错误，区分两者。

## 运行方式

CLI 两端均为前台进程。可选 Tk 窗口通过 pkexec 启动 CLI，关闭控制管道时 CLI 释放 TUN，无需守护进程。客户端由当前 CLI 或 GUI 持有连接，退出时释放资源。服务端监听多个客户端，收到 SIGTERM 时停止接入并清理连接，日志写到标准输出和标准错误。

Debian 服务器可选用 [systemd 示例](deploy/szut-link-server.service)。无参数启动读取 /etc/szut-link/server.toml，使用非特权端口。将二进制安装到 /usr/local/bin，单元安装到 /etc/systemd/system，确保服务用户可读取配置。执行以下命令启用并检查服务。

```sh
sudo systemctl daemon-reload
sudo systemctl enable --now szut-link-server.service
systemctl status szut-link-server.service
```

## Debian 路由与生命周期

routes 缺省为 10.0.0.0/8，显式空数组关闭接管。建立 TUN 前，客户端从接管范围扣除 exclude、节点实际入口 IP 和主路由表已有 IPv4 前缀。其余 CIDR 路由绑定到 szut0，非持久 TUN 关闭时内核移除关联路由。保留系统 DNS、默认路由和 IPv6。需要 /dev/net/tun、iproute2 和网络管理权限。

## 节点和认证

CLI 与 GUI 共用客户端库中的节点选择逻辑。节点列表保留配置顺序。首次生成配置时预置一个节点 10.18.47.77，省略端口时使用 8898，仅在初始化时添加。用户主动清空列表后保留空列表。配置中没有指定默认节点的选项。

无参数启动时，首次选择列表第一项。退出时将上次使用的节点写入独立的用户状态文件，下次启动时 CLI 和 GUI 优先恢复该节点。状态缺失、读取失败、损坏、节点已删除或其他选择异常统一回退到第一项。按节点身份恢复，避免重新排序后误选。空列表时 CLI 提示“至少需要添加一个节点”并以非零状态退出，GUI 打开节点编辑界面，允许直接添加。一次只连接当前选中的节点。

节点是服务端实例，能同时接收多个客户端。每条 WebSocket 独立维护流表、编号、队列和心跳，断开时只清理本连接的流。

直连模式无需 WebVPN。经 WebVPN 时同一登录会话只有一个续期任务，新握手读取最新 Cookie。网络故障与认证失效分开报告。独立登录会话静默 950 秒后仍可完成握手。同一身份向同一节点已实测 4 路并发回显，关闭一路后其余三路可用。在 600 秒、1200 秒两次续期前后，新握手和旧连接的回显均成功。两次 Cookie 值保持一致。因续期前的握手本身可能延长登录态，仍需独立测定有效期。

客户端 TOML 顶层可设置 ping_interval_secs、pong_timeout_secs、udp_idle_secs 和 refresh_interval_secs。各节点在 [[nodes]] 指定 name、address 和 via。省略端口使用 8898。高级设置 mode = "split" 可固定分离传输，不会持久化低延迟开关。

## Debian CLI 里程碑

历史实测曾发生 WebSocket 空闲断开。最近两路静默 1200 秒后仍可回显，继续保留可配置的逐连接心跳。先按[待测清单](TESTING.md)区分空闲阈值、续期行为与并发能力。每步独立验收，前一步通过后再进入下一步。暂不处理 HTTP 内容。

1. 配置与节点选择。两个 CLI 可校验配置并打印脱敏后的有效参数。测试首次启动、上次节点恢复、回退和空列表、超时和路由解析。
2. 直连传输。回环启动服务端和两个独立客户端，验证握手、Ping/Pong、超时清理和客户端隔离。
3. 流转发。用测试程序驱动库，不加用户端口映射。验证并发 TCP 回显、半关闭、UDP 空报文、五元组隔离和超时回收。
4. Debian TUN。独立网络命名空间内用 curl 和 UDP 回显程序直接访问目标地址，验证排除、入口防回环、退出清理及异常重启。
5. WebVPN 适配。一次登录，验证续期前后新建连接、既有连接和同节点并发行为。覆盖认证失效及断网恢复。
6. 交付。Debian CI 构建两个 CLI，验证 systemd 启动及重启。记录单连接混合负载基线，按需对照双连接的 UDP p95/p99、吞吐和资源消耗。

## 节点与交互约定

服务端零配置监听 0.0.0.0:8898，配置文件可覆盖。客户端节点省略端口时同样使用 8898。CLI 的 --node 临时指定节点。显式指定的节点不存在时显示错误，连接失败保留当前选择，已连接后意外中断自动重连。GUI 恢复选择后等待用户点击连接，关闭窗口即断开并退出。登录支持邮箱和手机验证码。

终端交互使用简短状态提示，只在 TTY 启用颜色，尊重 NO_COLOR。两端文件日志独立于终端，按本地日期滚动，记录带时区和毫秒的时间、级别、模块与事件。建议每文件 16 MiB，保留最近 7 天且总量至多 128 MiB，启动和轮换时只清理本程序的归档。客户端默认写入 XDG_STATE_HOME/szut-link/logs，服务端 systemd 使用 LogsDirectory，普通用户运行时使用其状态目录。写盘失败时向 stderr 报告。日志中排除凭据、载荷及带票据的 URL。

## 协议与连接

独立设计线协议。默认单条 WebSocket 承载多流。低延迟模式单独建立 UDP 连接。每条连接在握手时确认 TCP 读取上限，旧版 16 KiB 握手仍可由新版服务端接收。每条二进制消息携带类型、流 ID 和载荷，复用 WebSocket 消息边界。控制流保留 ID 0，流 ID 限定在当前连接生命周期内。TCP 支持按方向 EOF、异常 RESET 和按流背压，UDP 保留报文边界。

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
  S-->>C: OPEN_OK 或失败原因
  App->>C: 请求并关闭写方向
  C->>S: DATA 后发送 EOF
  S->>T: 写入并关闭写方向
  T-->>S: 响应
  S-->>C: DATA 和反向 EOF
  C-->>App: 交付剩余响应
```

## 协议栈原型

运行 `cargo test -p stack-probe`。内存 IP 设备以非本机地址为目标，检查任意地址接收、UDP 目的地址元数据、空数据报和 TCP 半关闭后读取回复。当前预先创建了一个 TCP 监听端口和一个 UDP 端口。后续必须验证根据首个 SYN 和首个数据报动态分配套接字、同端口并发、多目标返回源地址、分片以及真实 Linux TUN。

## 双连接生命周期

客户端按节点建立传输。single 将 TCP 和 UDP 复用在同一 WebSocket 上。split 并行连接同一节点两次，TCP 使用第一条，UDP 使用第二条，各自跟踪心跳。两条都建立后客户端才就绪。单路失效时只释放该路的流表与任务，保留 TUN 和另一路连接。重试从 1 秒起倍增至 30 秒，每次使用最新登录态。重连期间丢弃失效一路的新报文，不重放过时数据。两路同时失效或对端 IP 变化时交给外层重建路由和会话。服务端按独立连接管理流，无需配置模式。

客户端 CLI 使用一个 Tokio 工作线程，主线程运行 TUN 与连接管理逻辑。服务端保持默认工作线程数。标准模式 TCP 读取上限 64 KiB，低延迟模式 16 KiB，单路 WebSocket 收发队列各 32 条。选择依据见 [CPU 对照实验](NOTES.md)。

## 构建

在 Debian amd64 的项目根目录运行 `cargo build --workspace --release --locked`，执行 `bash deploy/package.sh` 生成三个独立 deb 和一个完整 tar 包。仅构建节点可用 `cargo build -p szut-link --no-default-features --bin szut-link-server --release --locked`。图形端在当前用户配置目录保存节点，网络 CLI 经 pkexec 提权，登录和续期使用提权用户缓存。桌面程序使用 Python 3.11+、Tk、pkexec 及 x-terminal-emulator。CLI 和节点无需图形依赖。deb 安装至 /usr/bin，tar 包为 /usr/local/bin，避免混装。
