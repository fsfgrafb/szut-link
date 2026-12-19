"""Local viewer. Give the SSH alias and the remote directory containing soak.py."""

import json
import re
import subprocess
import sys
import tkinter as tk
from concurrent.futures import ThreadPoolExecutor
from tkinter import ttk

host, folder = sys.argv[1:]
if not re.fullmatch(r"[\w][\w.-]*", host) or not re.fullmatch(
    r"[\w][\w.-]*(?:/[\w][\w.-]*)*", folder
):
    raise ValueError("Use a simple SSH alias and relative directory")
root = tk.Tk()
root.title(f"szut-link  ·  {host}/{folder}  ·  24 h")
frame = ttk.Frame(root, padding=20)
frame.pack(expand=True, fill="both")
head = ttk.Label(frame, text="正在读取远端进度", font=("Microsoft YaHei UI", 14))
head.pack(anchor="w")
progress = ttk.Progressbar(frame, length=610)
progress.pack(fill="x", pady=14)
body = ttk.Label(frame, justify="left", font=("Microsoft YaHei UI", 11))
body.pack(anchor="w")
buttons = ttk.Frame(frame)
buttons.pack(fill="x", pady=12)
foot = ttk.Label(
    frame, text="关闭窗口不影响后台测试。暂停会结束当前连续段，已测时间保留。"
)
foot.pack(anchor="w")
pool = ThreadPoolExecutor(1)


def duration(t):
    return f"{t // 3600:02}:{t // 60 % 60:02}:{t % 60:02}"


def remote(action):
    cmd = (
        f"cd {folder} || exit 1\n"
        + action
        + """
cat status.json
echo
if flock -n lock true; then echo idle; else echo active; fi
"""
    )
    result = subprocess.run(
        ["ssh", "-oBatchMode=yes", "-oConnectTimeout=5", host, "bash -s"],
        input=cmd.encode(),
        capture_output=True,
        timeout=10,
        check=True,
        creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
    )
    lines = result.stdout.splitlines()
    state = json.loads(lines[0])
    if lines[-1] == b"idle" and state["event"] != "finished":
        state["event"] = "进程已退出，可续跑"
    return state


def show(state):
    seconds = state["seconds"]
    goal = state["goal"]
    progress.configure(maximum=goal, value=seconds)
    head.configure(
        text=f"{host}    {state['event']}    {duration(seconds)} / {duration(goal)}    {seconds / goal:.2%}"
    )
    lines = [
        f"最近写入  {state['time']}      PID  {state['pid']}",
        f"当前连续  {duration(state.get('continuous', 0))}     最长连续  {duration(state['longest'])}     分段  {state.get('sessions', 0)}",
        f"TCP 回显  {state['tcp']:,}      UDP 回显  {state['udp']:,}      HTTP 校验  {state['http']:,}",
        f"最近 UDP P99  {state.get('udp_p99_ms', '–')} ms      历史最大  {state.get('max_udp_ms', '–')} ms",
    ]
    for name, title in (("client", "客户端"), ("server", "服务端")):
        lines.append(
            f"{title}    CPU  {state.get(name + '_cpu', 0):.2f}%     RSS  {state.get(name + '_rss_kib', 0) / 1024:.1f} MiB     峰值  {state.get(name + '_peak_kib', 0) / 1024:.1f} MiB"
        )
    lines.append(f"失败  {state['failures']}    {state.get('last_error', '')}")
    body.configure(text="\n\n".join(lines))
    foot.configure(text="关闭窗口不影响后台测试。暂停会结束当前连续段，已测时间保留。")


def poll(future=None):
    if future is None:
        future = pool.submit(remote, "")
    if not future.done():
        root.after(200, poll, future)
        return
    try:
        show(future.result())
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, IndexError):
        foot.configure(text="连接失败，正在重试。")
    root.after(10000, poll)


def control(action):
    pool.submit(remote, action)
    foot.configure(text="已请求操作，下一次刷新显示结果。")


for title, action in [
    ("暂停", "touch pause\n"),
    ("继续", "rm -f -- pause\n"),
    (
        "进程退出后续跑",
        "if flock -n lock true; then nohup python3 soak.py </dev/null >>worker.log 2>&1 & fi\n",
    ),
]:
    ttk.Button(buttons, text=title, command=lambda a=action: control(a)).pack(
        side="left", padx=3
    )
poll()
root.mainloop()
