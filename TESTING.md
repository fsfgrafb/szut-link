# 测试与验收

## 已验证范围

| 环境 | 结果 |
| --- | --- |
| Debian 13.7 amd64，v0.1.0 Release | 三个 deb 安装、文件校验、systemd 启停、模拟崩溃后自动恢复及握手通过。服务仅监听回环地址 |
| 同机 v0.1.1 Release | 三个 deb 从 v0.1.0 升级，逐文件比对、systemd 重启和握手通过。已安装程序通过单连接、两客户端并发、慢读、TCP 半关闭、空 UDP、断线恢复、异常退出清理和图形窗口联调 |
| v0.1.0 和 v0.1.1 独立副本 | 分别启动 24 小时直连长测，结论以各自最终状态文件为准 |

历次 WebVPN、CPU 和延迟数据见 [实测记录](NOTES.md)。本轮使用隔离网络，不覆盖真实 WebVPN 跨续期、浏览器脚本兼容性、桌面授权弹窗、整机重启或 Debian 12 升级卸载。

## 快速回归

在 Linux 仓库根目录运行。需要 Rust、Python 3、Tk、Xvfb、xauth、iproute2、util-linux、TUN 和可用的用户命名空间。

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
xvfb-run -a python3 gui/test_client.py
tools="$PWD/tools"
(cd /usr/bin && bash "$tools/netns.sh")
unshare -Urn xvfb-run -a python3 tools/desktop_smoke.py /usr/bin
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
