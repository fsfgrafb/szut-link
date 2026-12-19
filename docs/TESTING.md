# 测试与验收

## 已验证范围

| 环境 | 结果 |
| --- | --- |
| Debian 13.7 amd64，v0.1.0 Release | 三个 deb 安装、文件校验、systemd 启停、模拟崩溃后自动恢复及握手通过。服务仅监听回环地址 |
| 同机 v0.1.1 Release | 三个 deb 从 v0.1.0 升级，逐文件比对、systemd 重启和握手通过。已安装程序通过单连接、两客户端并发、慢读、TCP 半关闭、空 UDP、断线恢复、异常退出清理和图形窗口联调 |
| v0.1.0 和 v0.1.1 独立副本 | 主动结束并归档，分别运行 4 小时 48 分 32 秒和 4 小时 35 分 35 秒，均零失败，未满 24 小时 |

历次 WebVPN、CPU 和延迟数据见 [实测记录](NOTES.md)。上述旧版使用隔离网络，不覆盖真实 WebVPN 跨续期、浏览器脚本兼容性、桌面授权弹窗、整机重启或 Debian 12 升级卸载。

## Windows 客户端

v0.3.1 的 Debian 节点与 CLI 已通过安装升级和隔离网络回归。Windows 已通过微信扫码、会话验证、并发 probe 和 Wintun 经 WebVPN 的 TCP、UDP、Ping、HTTP 内容校验。

- Windows 运行 `dist/windows/szut-link-gui.exe --smoke`，在临时配置中验证新增、修改、重复拒绝、删除与保留其他配置。额外测试模拟二维码的绘制与释放。
- Windows 管理员运行下方完整测试，覆盖登录取消、节点检测、实时流量、重连与退出清理。
- Python 仅用于开发和长测工具。应用安装和运行均不依赖 Python。

### UDP 往返延迟

确认测试节点在 `192.0.2.111:35001` 提供 UDP 原样回显且测试 /32 走隧道后，执行 `python tools/udp_latency.py`。每次发送 128 字节，目标间隔 20 ms，共 3000 次。最多等待 250 ms，超时计入失败。连续前五次无响应则提前退出。分位数仅统计匹配的回复。游戏基线与并发传输分开记录。

## 平台回归

- Debian 隔离环境已验证新增、编辑、删除最后一个节点、实时统计、测延迟、动态加减路由、Ping、定向广播和组播查询的响应来源。
- Windows 在仓库根目录运行 `cargo build --release --locked -p szut-link`、`cargo build --release --locked --manifest-path gui/Cargo.toml --target-dir target` 和 `./deploy/windows.ps1`。普通用户运行 `python tools/windows_smoke.py --probe-only` 验证回环握手。无其他隧道的管理员测试机安装 `websockets==15.0.1` 后可去掉参数，使用本机回声节点验证 Wintun 的 TCP/UDP 流量及临时 /32 路由的创建、回收。
- 真机待验收包括短信和改密交互、实际 Wi-Fi 切换、跨主机游戏发现和实际游戏联机。扫码时分别检查 CLI 和 GUI 直接显示二维码，完成后验证会话并执行 probe。不要在日志中保存二维码、验证码或 Cookie。

## 快速回归

在 Linux 仓库根目录运行。需要 Rust、Python 3、iproute2、util-linux、TUN 和可用的用户命名空间。

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
tools="$PWD/tools"
(cd /usr/bin && bash "$tools/netns.sh")
```

后两项使用已安装的三个包，也可将 /usr/bin 换为完整压缩包解压后的 usr/local/bin 绝对路径。CI 同时检查服务端独立构建、安装包校验和、短时长测和 WebSocket 回声压力。

## 24 小时直连长测

在测试机仓库根目录执行一次，使用全新目录。测试仅访问隔离网络内的回声与 HTTP 服务。

```sh
mkdir "$HOME/soak" &&
cp tools/soak.py /usr/bin/szut-link /usr/bin/szut-link-server "$HOME/soak/" &&
cd "$HOME/soak" || exit 1
nohup python3 soak.py </dev/null >>worker.log 2>&1 &
```

- 每秒检查 TCP，UDP 每秒 5 次，HTTP 每 30 秒校验 64 KiB。查看 status.json 和 history.jsonl，异常查 worker.log。
- 本机运行 `python tools/soak_monitor.py lab soak`。将 lab 换成 SSH 别名，第二个参数是远端家目录下的相对路径。关闭窗口不影响测试。
- 远端在测试目录用 `touch pause` 暂停，`rm -f -- pause` 继续。进程退出后在原目录重跑 nohup 那行。更换二进制必须另建目录。
- seconds 为累计有效秒数。只有 event 为 finished、failures 为 0 且 longest 至少 86400 才算连续 24 小时通过。暂停或重启会切断连续段，续跑只保留累计进度。
