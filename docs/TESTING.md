# 测试与验收

## 回归范围

- 在隔离网络中验证 TCP 双向半关闭、慢读隔离、UDP 突发与分片、Ping、动态路由和多客户端并发。
- 重启或暂停节点，检查故障检测、重连和恢复。退出后检查 TUN 和临时路由已回收。
- 分开记录模拟、直连和 WebVPN 实测结果。分享日志或截图前移除账号、凭据、二维码和实际网络地址。

### UDP 往返延迟

在隔离网络中为脚本指定的测试地址 `192.0.2.111:35001` 配置 UDP 回显，确认该 /32 走隧道后运行 `python tools/test/udp_latency.py`。脚本按 20 ms 的目标间隔发送 3000 个 128 字节数据报。超时 250 ms 计为失败，前五次均无响应则提前退出。分位数仅统计匹配的回复。分别记录空闲和并发传输时的结果。

## 客户端回归

在 Windows x64 仓库根目录运行以下 PowerShell 命令。先将三个发布版程序放入 `dist/windows/`，再单独构建启用 `gui-smoke` 的验收程序。

```powershell
./tools/build/windows.ps1
python tools/test/portable.py dist/windows
cargo build --release --locked --no-default-features --features portable,gui-smoke --bin szut-link-gui
Copy-Item target/release/szut-link-gui.exe dist/windows/szut-link-smoke.exe
```

- `portable.py` 检查主备节点默认配置、已有配置保留、登录状态异常和测速超时。手动测试时，将三个正式版 EXE 分别放入空目录运行，确认 GUI 可独立登录和测速，两个客户端均可使用内置 Wintun 转发。
- 普通用户运行 `python tools/test/windows_smoke.py --probe-only`，检查回环握手、测速进程复用、并发、取消和超时恢复。无其他隧道的管理员测试机安装 `websockets==15.0.1` 后可去掉参数，验证 Wintun 的 TCP/UDP 流量和临时路由回收。
- 运行 `cargo test --locked --features gui --lib webvpn::`，用离线样本和本机模拟服务检查登录与续期。
- 运行 `dist/windows/szut-link-smoke.exe --smoke`，在 100%、125%、150% 缩放下检查登录、节点选择、日志和设置。验证多节点、上次节点已删除和空列表三种配置。使用实际网卡时，从管理员终端运行 `--smoke --tun`。
- 运行 `powershell.exe -NoProfile -File tools/test/update.ps1`，用本地模拟更新检查签名校验、拒绝降级、重命名后的安装和启动失败回退。
- 真机检查取消授权后能否登录、再次授权后能否单实例开启转发。覆盖手动启动、开机自启、更新重启和托盘恢复。
- 在授权的测试网络中，验证 `probe`、跨续期连接、网络切换后的路由更新和路由全部冲突时的提示。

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

使用已安装的客户端和服务端时，将 `target/release` 替换为二者所在的目录。

## 24 小时直连长测

在测试机仓库根目录执行一次，使用全新目录。测试仅访问隔离网络内的回声与 HTTP 服务。

```sh
mkdir "$HOME/soak" &&
cp tools/test/soak.py /usr/bin/szut-link /usr/bin/szut-link-server "$HOME/soak/" &&
cd "$HOME/soak" || exit 1
nohup python3 soak.py </dev/null >>worker.log 2>&1 &
```

- 查看 `status.json` 和 `history.jsonl`，异常时检查 `worker.log`。远程查看可用 `python tools/test/soak_monitor.py <SSH别名> soak`，第二个参数是相对用户主目录的路径。
- 在测试目录创建 `pause` 文件可暂停，删除后继续。进程退出后可在原目录重新运行上述 `nohup` 命令。更换二进制需另建目录。
- 仅当 `event` 为 `finished`、`failures` 为 0 且 `longest` 至少 86400 秒时通过。暂停或重启会中断连续计时，`seconds` 仅表示累计有效秒数。
