# 测试与验收

## 已验证范围

0.6.0 候选版已通过以下回归。早期版本的历史结果单独列在表中。

- 隔离网络下，真实客户端和节点经过 TUN 完成 TCP 双向半关闭、慢读隔离、UDP 短突发及分片回显（含 1372、1373、1472 和 32768 字节）、Ping、动态路由与多客户端测试。
- 分别重启和暂停节点，验证断连重试、应用层无响应检测及恢复。确认候选直连节点不会经已启用的隧道测速。关闭 GUI 控制管道后确认网卡回收，旧进程不会覆盖新选中的节点。
- Windows 已通过回环握手、100% / 125% / 150% 缩放的离线界面测试和模拟升级回退。尚未在本轮复测真实校园认证、跨续期、Wintun 切网、任务栏重启和线上版本升级。

| 环境 | 结果 |
| --- | --- |
| Debian 13.7 amd64，v0.1.0 Release | 三个 deb 安装、文件校验、systemd 启停、模拟崩溃后自动恢复及握手通过。服务仅监听回环地址 |
| 同机 v0.1.1 Release | 三个 deb 从 v0.1.0 升级，逐文件比对、systemd 重启和握手通过。已安装程序通过单连接、两客户端并发、慢读、TCP 半关闭、空 UDP、断线恢复、异常退出清理和图形窗口联调 |
| v0.1.0 和 v0.1.1 独立副本 | 主动结束并归档，分别运行 4 小时 48 分 32 秒和 4 小时 35 分 35 秒，均零失败，未满 24 小时 |

历次 WebVPN、CPU 和延迟数据见 [实测记录](NOTES.md)。上述旧版使用隔离网络，不覆盖真实 WebVPN 跨续期、浏览器脚本兼容性、桌面授权弹窗、整机重启或 Debian 12 升级卸载。

## Windows 客户端

v0.3.1 的 Debian 节点与 CLI 已通过安装升级和隔离网络回归。Windows 已通过微信扫码、会话验证、并发 probe 和 Wintun 经 WebVPN 的 TCP、UDP、Ping、HTTP 内容校验。

- Windows 运行 `dist/windows/szut-link-gui.exe --smoke`，验证 Slint 窗口和二维码图像初始化。
- Windows 管理员运行下方完整测试，在同一 GUI 会话内检查非空路由、流量报告、真实 TCP/UDP 回显、UDP 分片与退出清理。
- Python 仅用于开发和长测工具。应用安装和运行均不依赖 Python。

### UDP 往返延迟

确认测试节点在 `192.0.2.111:35001` 提供 UDP 原样回显且测试 /32 走隧道后，执行 `python tools/test/udp_latency.py`。每次发送 128 字节，目标间隔 20 ms，共 3000 次。最多等待 250 ms，超时计入失败。连续前五次无响应则提前退出。分位数仅统计匹配的回复。游戏基线与并发传输分开记录。

## 平台回归

- 节点通过 `client.toml` 管理。检查配置中有多个节点、删掉上次使用的节点、节点列表为空时的启动和选择行为。
- Windows 在仓库根目录运行 `cargo build --release --locked --features gui` 和 `./tools/build/windows.ps1`。普通用户运行 `python tools/test/windows_smoke.py --probe-only` 验证回环握手。无其他隧道的管理员测试机安装 `websockets==15.0.1` 后可去掉参数，使用本机回声节点验证 Wintun 的 TCP/UDP 流量及临时 /32 路由的创建、回收。
- 运行 `cargo test --features gui --lib webvpn::login_tests`，用本机模拟认证服务验证发码、使用已有验证码、密码激活、表单来源和密码策略拒绝。测试不访问学校账号。
- Windows 运行 `szut-link-gui.exe --smoke`，检查登录表单、二维码和退出登录按钮边界、日志配色和设置交互。冒烟测试不会主动请求提权，使用 `--smoke --tun` 时从已授权的终端启动。
- 在启用 UAC 提示的环境中，普通权限双击应只请求一次授权。取消时检查登录和续期，再点击电源按钮或托盘中的“开启转发”。同意后应只保留一个窗口并开启转发。分别验证 `--autostart` 和 `--updated` 在授权后仍然生效。
- 运行 `python tools/test/portable.py target/release`，验证首次配置、保持管道打开时票据缺失及无效的处理、独立测速总时限。
- 运行 `powershell.exe -NoProfile -File tools/test/update.ps1`，用临时签名包验证正常安装、标记被锁定、文件替换失败和新版进程提前退出后的回退。真机另测资源管理器重启后的托盘恢复、自启动开关和路由全部冲突时的提示。
- 真机待验收包括短信和邮箱验证码跨会话复用、激活交互、实际 Wi-Fi 切换和实际游戏联机。扫码时分别检查 CLI 和 GUI 直接显示二维码，完成后验证会话并执行 probe。不要在日志中保存二维码、验证码或 Cookie。

## 快速回归

在 Linux 仓库根目录运行。需要 Rust、Python 3、iproute2、util-linux、TUN 和可用的用户命名空间。

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo build --release --locked --bins
tools="$PWD/tools/test"
(cd target/release && bash "$tools/netns.sh")
```

也可用已安装的客户端和服务端，将 `target/release` 替换为二者所在的目录。CI 同时检查服务端独立构建、安装包校验和、短时长测和 WebSocket 回声压力。

## 24 小时直连长测

在测试机仓库根目录执行一次，使用全新目录。测试仅访问隔离网络内的回声与 HTTP 服务。

```sh
mkdir "$HOME/soak" &&
cp tools/test/soak.py /usr/bin/szut-link /usr/bin/szut-link-server "$HOME/soak/" &&
cd "$HOME/soak" || exit 1
nohup python3 soak.py </dev/null >>worker.log 2>&1 &
```

- 每秒检查 TCP，UDP 每秒 5 次，HTTP 每 30 秒校验 64 KiB。查看 status.json 和 history.jsonl，异常查 worker.log。
- 本机运行 `python tools/test/soak_monitor.py lab soak`。将 lab 换成 SSH 别名，第二个参数是远端家目录下的相对路径。关闭窗口不影响测试。
- 远端在测试目录用 `touch pause` 暂停，`rm -f -- pause` 继续。进程退出后在原目录重跑 nohup 那行。更换二进制必须另建目录。
- seconds 为累计有效秒数。只有 event 为 finished、failures 为 0 且 longest 至少 86400 才算连续 24 小时通过。暂停或重启会切断连续段，续跑只保留累计进度。
