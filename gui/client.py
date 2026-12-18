#!/usr/bin/env python3
"""Optional Debian desktop frontend. The CLI owns TUN, authentication and transport."""

import json
import os
import queue
import re
import subprocess
import tempfile
import threading
import tkinter as tk
import tomllib
from pathlib import Path
from tkinter import messagebox, ttk

CLI = Path(__file__).resolve().with_name("szut-link")
CONFIG = (
    Path(os.getenv("XDG_CONFIG_HOME") or Path.home() / ".config")
    / "szut-link/client.toml"
)
STATE = (
    Path(os.getenv("XDG_STATE_HOME") or Path.home() / ".local/state")
    / "szut-link/last-node"
)


def elevated(*args):
    cmd = [str(CLI), *args]
    return cmd if os.geteuid() == 0 else ["pkexec", *cmd]


def read_nodes():
    if not CONFIG.exists():
        subprocess.run([CLI, "nodes"], capture_output=True, check=True)
    nodes = tomllib.loads(CONFIG.read_text(encoding="utf8")).get("nodes", [])
    if not isinstance(nodes, list) or not all(
        isinstance(n, dict)
        and isinstance(n.get("name"), str)
        and isinstance(n.get("address"), str)
        for n in nodes
    ):
        raise ValueError("节点配置格式错误")
    return {n["name"]: n for n in nodes}


def append_node(name, address, via):
    if not name or not address:
        raise ValueError("请填写名称和地址")
    before = CONFIG.read_text(encoding="utf8") if CONFIG.exists() else ""
    before_original = before
    if not tomllib.loads(before).get("nodes"):
        before = re.sub(r"(?m)^\s*nodes\s*=\s*\[\s*\]\s*(?=#|$)", "", before, count=1)
    fields = {"name": name, "address": address, "via": via}
    text = (
        before.rstrip()
        + "\n\n[[nodes]]\n"
        + "".join(
            f"{key} = {json.dumps(value, ensure_ascii=False)}\n"
            for key, value in fields.items()
        )
    )
    CONFIG.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=CONFIG.parent, delete=False) as f:
        temp = Path(f.name)
        f.write(text.encode())
    try:
        check = subprocess.run(
            [CLI, "-c", temp, "check"], capture_output=True, text=True, check=False
        )
        if check.returncode:
            raise ValueError(check.stderr.strip())
        if CONFIG.exists() and CONFIG.read_text(encoding="utf8") != before_original:
            raise ValueError("配置已变更，请刷新后重试")
        temp.replace(CONFIG)
    finally:
        temp.unlink(missing_ok=True)


class App:
    def __init__(self, root):
        self.root = root
        root.title("szut-link")
        root.minsize(480, 410)
        root.protocol("WM_DELETE_WINDOW", self.close)
        self.process = None
        self.closing = False
        self.events = queue.Queue()
        self.name = tk.StringVar()
        self.low = tk.BooleanVar(value=False)
        self.status = tk.StringVar(value="未连接")
        self.info = tk.StringVar()
        frame = ttk.Frame(root, padding=22)
        frame.pack(fill="both", expand=True)
        frame.columnconfigure(0, weight=1)
        frame.rowconfigure(8, weight=1)
        ttk.Label(frame, text="szut-link", font=("Sans", 19, "bold")).grid(
            row=0, column=0, sticky="w"
        )
        ttk.Label(frame, textvariable=self.status).grid(row=0, column=1, sticky="e")
        ttk.Label(frame, text="节点").grid(row=1, column=0, sticky="w", pady=(18, 4))
        self.pick = ttk.Combobox(frame, textvariable=self.name, state="readonly")
        self.pick.grid(row=2, column=0, sticky="ew", padx=(0, 8))
        self.pick.bind("<<ComboboxSelected>>", self.select)
        self.add = ttk.Button(frame, text="添加节点", command=self.dialog)
        self.add.grid(row=2, column=1)
        ttk.Label(frame, textvariable=self.info).grid(
            row=3, column=0, sticky="w", pady=6
        )
        self.toggle = ttk.Checkbutton(frame, text="低延迟模式", variable=self.low)
        self.toggle.grid(row=4, column=0, sticky="w", pady=(8, 0))
        ttk.Label(frame, text="分开传输 TCP 与 UDP，可能增加 CPU 占用。").grid(
            row=5, column=0, columnspan=2, sticky="w", pady=4
        )
        self.action = ttk.Button(frame, text="连接", command=self.switch)
        self.action.grid(row=6, column=0, columnspan=2, sticky="ew", pady=10)
        self.login = ttk.Button(frame, text="WebVPN 登录", command=self.authenticate)
        self.login.grid(row=7, column=0, sticky="w")
        self.refresh = ttk.Button(frame, text="刷新配置", command=self.reload)
        self.refresh.grid(row=7, column=1)
        self.log = tk.Text(
            frame,
            height=5,
            width=54,
            state="disabled",
            wrap="word",
            relief="flat",
            padx=8,
            pady=6,
        )
        self.log.grid(row=8, column=0, columnspan=2, sticky="nsew", pady=(10, 0))
        self.reload()
        root.after(120, self.poll)

    def reload(self, preferred=None):
        try:
            self.nodes = read_nodes()
        except (
            OSError,
            ValueError,
            KeyError,
            TypeError,
            subprocess.SubprocessError,
        ) as exc:
            self.nodes = {}
            messagebox.showerror("配置读取失败", str(exc))
        try:
            previous = STATE.read_text(encoding="utf8")
        except (OSError, UnicodeError):
            previous = ""
        self.pick["values"] = list(self.nodes)
        choice = preferred or previous
        self.name.set(choice if choice in self.nodes else next(iter(self.nodes), ""))
        self.select()

    def select(self, event=None):
        n = self.nodes.get(self.name.get())
        self.info.set(
            f"{n.get('via', 'direct')}  ·  {n['address']}" if n else "请先添加节点"
        )
        self.action.configure(state="normal" if n else "disabled")

    def dialog(self):
        win = tk.Toplevel(self.root)
        win.title("添加节点")
        win.transient(self.root)
        frame = ttk.Frame(win, padding=18)
        frame.pack()
        fields = []
        for key in ("名称", "IPv4 地址，可附端口", "接入方式"):
            ttk.Label(frame, text=key).pack(anchor="w", pady=(8, 2))
            box = (
                ttk.Entry(frame, width=32)
                if len(fields) < 2
                else ttk.Combobox(frame, values=["direct", "webvpn"], state="readonly")
            )
            box.pack(fill="x")
            fields.append(box)
        fields[-1].current(0)

        def save():
            values = [box.get().strip() for box in fields]
            try:
                append_node(*values)
            except (OSError, ValueError) as exc:
                messagebox.showerror("添加失败", str(exc), parent=win)
                return
            win.destroy()
            self.reload(values[0])

        ttk.Button(frame, text="保存", command=save).pack(fill="x", pady=(16, 0))
        fields[0].focus_set()
        win.grab_set()

    def authenticate(self):
        try:
            subprocess.Popen(["x-terminal-emulator", "-e", *elevated("login")])
        except OSError as exc:
            messagebox.showerror("登录失败", str(exc))

    def switch(self):
        if self.process:
            self.status.set("正在断开")
            self.action.configure(state="disabled")
            try:
                self.process.stdin.close()
            except OSError:
                pass
            return
        cmd = elevated("-c", str(CONFIG), "--node", self.name.get(), "--exit-on-eof")
        if self.low.get():
            cmd.append("--low-latency")
        try:
            proc = subprocess.Popen(
                cmd,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                encoding="utf8",
                errors="replace",
            )
        except OSError as exc:
            messagebox.showerror("启动失败", str(exc))
            return
        self.process = proc
        self.status.set("连接中")
        self.action.configure(text="断开")
        for w in (self.pick, self.add, self.toggle, self.refresh, self.login):
            w.configure(state="disabled")

        def follow():
            try:
                proc.stdin.write("\n")
                proc.stdin.flush()
            except (OSError, ValueError):
                pass
            for line in proc.stdout:
                self.events.put(line)
            self.events.put(proc.wait())

        threading.Thread(target=follow, daemon=True).start()

    def poll(self):
        for _ in range(100):
            try:
                item = self.events.get_nowait()
            except queue.Empty:
                break
            if isinstance(item, int):
                self.process = None
                self.status.set("未连接" if item == 0 else f"退出码 {item}")
                self.pick.configure(state="readonly")
                for w in (self.add, self.toggle, self.refresh, self.login):
                    w.configure(state="normal")
                self.action.configure(text="连接", state="normal")
                if self.closing:
                    self.root.destroy()
                    return
                continue
            if "Tunnel ready" in item:
                self.status.set("已连接")
                try:
                    STATE.parent.mkdir(parents=True, exist_ok=True)
                    STATE.write_text(self.name.get(), encoding="utf8")
                except OSError:
                    pass
            elif "Disconnected:" in item:
                self.status.set("重连中")
            elif " disconnected:" in item:
                self.status.set("部分连接恢复中")
            elif " reconnected" in item:
                self.status.set("已连接")
            self.log.configure(state="normal")
            self.log.insert("end", item)
            self.log.delete("1.0", "end-101lines")
            self.log.see("end")
            self.log.configure(state="disabled")
        self.root.after(120, self.poll)

    def close(self):
        if self.process:
            self.closing = True
            self.switch()
            self.root.after(4500, self.root.destroy)
        else:
            self.root.destroy()


if __name__ == "__main__":
    window = tk.Tk()
    App(window)
    window.mainloop()
