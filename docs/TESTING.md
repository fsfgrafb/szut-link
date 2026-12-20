# 测试与验收

## 回归范围

- 在隔离网络中验证 TCP 双向半关闭、慢读隔离、UDP 突发与分片、Ping、动态路由和多客户端并发。
- 重启或暂停节点，检查故障检测、重连和恢复。退出后检查 TUN 和临时路由已回收。
- 分开记录模拟、直连和 WebVPN 实测结果。分享日志前移除账号、凭据、二维码和实际网络地址。

### UDP 往返延迟

确认测试节点在 `192.0.2.111:35001` 提供 UDP 原样回显且测试 /32 走隧道后，执行 `python tools/test/udp_latency.py`。每次发送 128 字节，目标间隔 20 ms，共 3000 次。最多等待 250 ms，超时计入失败。连续前五次无响应则提前退出。分位数仅统计匹配的回复。游戏基线与并发传输分开记录。

## 客户端回归

- 节点通过 `client.toml` 管理。检查配置中有多个节点、删掉上次使用的节点、节点列表为空时的启动和选择行为。
- Windows 在仓库根目录运行 `cargo build --release --locked --features gui` 和 `./tools/build/windows.ps1`。普通用户运行 `python tools/test/windows_smoke.py --probe-only` 验证回环握手。无其他隧道的管理员测试机安装 `websockets==15.0.1` 后可去掉参数，使用本机回声节点验证 Wintun 的 TCP/UDP 流量及临时 /32 路由的创建、回收。
- 运行 `cargo test --features gui --lib webvpn::`，使用离线样本和本机模拟服务验证认证、扫码状态和续期。
- Windows 运行 `dist/windows/szut-link-gui.exe --smoke`，在 100%、125%、150% 缩放下检查登录、二维码、日志和设置交互。需要实际网卡时，从管理员终端运行 `--smoke --tun`。
- 在启用 UAC 提示的环境中，普通权限双击应只请求一次授权。取消时检查登录和续期，再点击电源按钮或托盘中的“开启转发”。同意后应只保留一个窗口并开启转发。分别验证 `--autostart` 和 `--updated` 在授权后仍然生效。
- 运行 `python tools/test/portable.py target/release`，验证首次配置、保持管道打开时票据缺失及无效的处理、独立测速总时限。
- 运行 `powershell.exe -NoProfile -File tools/test/update.ps1`，用临时签名包验证正常安装、标记被锁定、文件替换失败和新版进程提前退出后的回退。真机另测资源管理器重启后的托盘恢复、自启动开关和路由全部冲突时的提示。
- 真机检查登录后能否通过 `probe`、跨续期保持连接、切换 Wi-Fi 后更新路由，以及游戏联机与网页访问。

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
