#!/usr/bin/env python3
"""Optional desktop frontend. The CLI owns TUN, authentication and transport."""

import json
import os
import queue
import re
import subprocess
import sys
import tempfile
import threading
import tkinter as tk
import tomllib
from pathlib import Path
from tkinter import messagebox, simpledialog, ttk

CLI = (
    Path(__file__)
    .resolve()
    .with_name("szut-link.exe" if os.name == "nt" else "szut-link")
)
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
    return cmd if os.name == "nt" or os.geteuid() == 0 else ["pkexec", *cmd]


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
    change_node(None, (name, address, via))


def change_node(old, values, snapshot=None):
    before_original = CONFIG.read_text(encoding="utf8") if CONFIG.exists() else ""
    cfg = tomllib.loads(before_original)
    nodes = cfg.get("nodes", [])
    if snapshot is not None and nodes != list(snapshot.values()):
        raise ValueError("节点已变更，请刷新后重试")
    text = before_original
    block = ""
    if values:
        name, address, via = values
        if not name or not address:
            raise ValueError("请填写名称和地址")
        fields = {"name": name, "address": address, "via": via}
        block = "[[nodes]]\n" + "".join(
            f"{k} = {json.dumps(v, ensure_ascii=False)}\n" for k, v in fields.items()
        )
    if old is None:
        if not nodes:
            text = re.sub(
                r"(?m)^[ \t]*nodes\s*=\s*\[\s*\]\s*(?=#|$)", "", text, count=1
            )
        text = text.rstrip() + "\n\n" + block
        nodes.append(fields)
    else:
        idx = next((i for i, n in enumerate(nodes) if n["name"] == old), None)
        headers = list(
            re.finditer(r"(?m)^[ \t]*\[\[\s*nodes\s*\]\][ \t]*(?:#.*)?$", text)
        )
        if idx is None or len(headers) != len(nodes):
            raise ValueError("请刷新配置并使用 [[nodes]] 格式")
        end = headers[idx + 1].start() if idx + 1 < len(headers) else len(text)
        text = text[: headers[idx].start()] + block + text[end:]
        if values:
            nodes[idx] = fields
        else:
            nodes.pop(idx)
    parsed = tomllib.loads(text)
    if parsed.pop("nodes", []) != nodes or parsed != {
        k: v for k, v in cfg.items() if k != "nodes"
    }:
        raise ValueError("无法保留其余配置，请手动修改")
    CONFIG.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(dir=CONFIG.parent, delete=False) as f:
        temp = Path(f.name)
        f.write(text.encode())
    try:
        check = subprocess.run(
            [CLI, "-c", temp, "check"], capture_output=True, text=True, check=False
        )
        if check.returncode and (nodes or "add at least one node" not in check.stderr):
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
        bar = ttk.Frame(frame)
        bar.grid(row=4, column=0, columnspan=2, sticky="ew")
        self.edit = ttk.Button(
            bar, text="编辑", command=lambda: self.dialog(self.name.get())
        )
        self.delete = ttk.Button(bar, text="删除", command=self.remove)
        self.measure = ttk.Button(bar, text="测延迟", command=self.probe)
        for w in (self.edit, self.delete, self.measure):
            w.pack(side="left", padx=(0, 6))
        self.metrics = tk.StringVar(value="↑ —     ↓ —     RTT —")
        ttk.Label(frame, textvariable=self.metrics).grid(
            row=5, column=0, columnspan=2, sticky="w", pady=8
        )
        self.action = ttk.Button(frame, text="连接", command=self.switch)
        self.action.grid(row=6, column=0, columnspan=2, sticky="ew", pady=10)
        self.login = ttk.Button(frame, text="WebVPN 登录", command=self.authenticate)
        self.login.grid(row=7, column=0, sticky="w")
        self.qr = ttk.Button(frame, text="微信扫码", command=self.wechat)
        self.qr.grid(row=7, column=0, sticky="e")
        self.busy = False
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
        self.metrics.set("↑ —     ↓ —     RTT —")
        for w in (self.edit, self.delete, self.measure, self.action):
            w.configure(state="normal" if n else "disabled")

    def remove(self):
        name = self.name.get()
        if messagebox.askyesno("删除节点", f"确认删除 {name}？"):
            try:
                change_node(name, None, self.nodes)
            except (OSError, ValueError) as e:
                messagebox.showerror("删除失败", str(e))
                return
            self.reload()

    def dialog(self, old=None):
        win = tk.Toplevel(self.root)
        win.title("编辑节点" if old else "添加节点")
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

        if old:
            node = self.nodes[old]
            fields[0].insert(0, old)
            fields[1].insert(0, node["address"])
            fields[2].set(node.get("via", "direct"))

        def save():
            values = [box.get().strip() for box in fields]
            try:
                change_node(old, values, self.nodes)
            except (OSError, ValueError) as exc:
                messagebox.showerror("保存失败", str(exc), parent=win)
                return
            win.destroy()
            self.reload(values[0])

        ttk.Button(frame, text="保存", command=save).pack(fill="x", pady=(16, 0))
        fields[0].focus_set()
        win.grab_set()

    def controls(self, active):
        for w in (
            self.add,
            self.login,
            self.qr,
            self.refresh,
            self.action,
            self.edit,
            self.delete,
            self.measure,
        ):
            w.configure(state="normal" if active else "disabled")
        self.pick.configure(state="readonly" if active else "disabled")
        if active:
            self.select()

    def probe(self):
        args = ["probe", "-c", str(CONFIG), "--node", self.name.get()]
        cmd = (
            elevated(*args)
            if self.nodes[self.name.get()].get("via") == "webvpn"
            else [str(CLI), *args]
        )
        self.task(cmd, "检测中")

    def authenticate(self):
        self.task(elevated("login-ui"), "登录中")

    def wechat(self):
        self.task(elevated("login-ticket"), "等待扫码", True)

    def task(self, cmd, title, qr=False):
        self.controls(False)
        self.busy = True
        self.status.set(title)

        def work():
            result = "操作已取消"
            try:
                ticket = None
                if qr:
                    with subprocess.Popen(
                        [sys.executable, str(Path(__file__).resolve()), "--wechat"],
                        stdout=subprocess.PIPE,
                        stderr=subprocess.DEVNULL,
                    ) as browser:
                        try:
                            data, _ = browser.communicate(timeout=240)
                        except subprocess.TimeoutExpired:
                            browser.kill()
                            raise
                        if browser.returncode or not data:
                            raise ValueError(
                                "扫码未完成，请检查 PyQt6-WebEngine 和学校登录选项"
                            )
                        ticket = data.decode("ascii").strip()
                with subprocess.Popen(
                    cmd,
                    stdin=subprocess.PIPE,
                    stdout=subprocess.PIPE,
                    stderr=subprocess.STDOUT,
                    text=True,
                    encoding="utf8",
                    errors="replace",
                ) as proc:
                    if ticket:
                        proc.stdin.write(ticket + "\n")
                        proc.stdin.flush()
                    elif "probe" in cmd:
                        proc.stdin.write("\n")
                        proc.stdin.flush()
                    for line in proc.stdout:
                        if line.startswith("PROMPT "):
                            answer = queue.Queue()
                            self.events.put(("ask", line[7:].strip(), answer))
                            value = answer.get()
                            if value is None:
                                proc.stdin.close()
                                return
                            proc.stdin.write(value + "\n")
                            proc.stdin.flush()
                        else:
                            result = line.strip()[:200]
                    if not proc.wait() and "probe" not in cmd:
                        result = "登录成功"
            except (OSError, ValueError, subprocess.SubprocessError) as e:
                result = str(e)
            finally:
                self.events.put(("done", result))

        threading.Thread(target=work, daemon=True).start()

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
        self.controls(False)
        self.action.configure(state="normal")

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
            if isinstance(item, tuple):
                if item[0] == "ask":
                    label = item[1]
                    labels = {
                        "Email or mobile": "邮箱或手机号",
                        "Existing verification code:": "请输入已有验证码",
                        "Verification code:": "验证码",
                        "CAS requires a password update. Current password:": "学校要求修改密码，请输入原密码",
                        "New password:": "新密码",
                        "Confirm new password:": "确认新密码",
                    }
                    answer = simpledialog.askstring(
                        "WebVPN 登录",
                        labels.get(label, label),
                        parent=self.root,
                        show="" if "Email" in label else "*",
                    )
                    item[2].put(answer)
                else:
                    self.busy = False
                    self.controls(True)
                    self.status.set("未连接")
                    self.metrics.set(item[1])
                continue
            if isinstance(item, int):
                self.process = None
                self.status.set("未连接" if item == 0 else f"退出码 {item}")
                self.controls(True)
                for w in (self.add, self.refresh, self.login):
                    w.configure(state="normal")
                self.action.configure(text="连接", state="normal")
                if self.closing:
                    self.root.destroy()
                    return
                continue
            if item.startswith("STATS "):
                _, up, down, rtt = item.split()
                self.metrics.set(
                    f"↑ {int(up) / 1024:.1f} KiB/s     ↓ {int(down) / 1024:.1f} KiB/s     RTT {rtt} ms"
                )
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


def wechat_window():
    # Off-the-record browser. Only pass the scoped ticket over a private pipe.
    from PyQt6.QtCore import QUrl
    from PyQt6.QtWebEngineCore import QWebEnginePage, QWebEngineProfile
    from PyQt6.QtWebEngineWidgets import QWebEngineView
    from PyQt6.QtWidgets import QApplication, QPushButton, QVBoxLayout, QWidget

    app = QApplication([sys.executable])
    window = QWidget()
    window.setWindowTitle("统一认证 · 请选择微信扫码")
    layout = QVBoxLayout(window)
    browser = QWebEngineView(window)
    profile = QWebEngineProfile(window)
    browser.setPage(QWebEnginePage(profile, browser))
    layout.addWidget(browser)
    done = QPushButton("已完成登录，验证会话")
    done.setEnabled(False)
    layout.addWidget(done)
    ticket = []

    def added(c):
        if (
            c.domain().lstrip(".") == "webvpn.szut.edu.cn"
            and bytes(c.name()) == b"wengine_vpn_ticketwebvpn_szut_edu_cn"
        ):
            ticket[:] = [bytes(c.name()) + b"=" + bytes(c.value())]
            done.setEnabled(True)

    def finish():
        sys.stdout.buffer.write(ticket[0])
        sys.stdout.buffer.flush()
        app.quit()

    done.clicked.connect(finish)
    profile.cookieStore().cookieAdded.connect(added)
    login = QUrl(
        "https://webvpn.szut.edu.cn/https/77726476706e69737468656265737421f3f652d2342a7d44300d8db9d6562d/cas/login?service=https%3A%2F%2Fwebvpn.szut.edu.cn%2Flogin%3Fcas_login%3Dtrue"
    )

    def choose(ok):
        if ok and browser.url() == login:
            browser.page().runJavaScript("document.getElementById('wxFrame')?.click()")

    browser.loadFinished.connect(choose)
    browser.load(login)
    window.resize(960, 720)
    window.show()
    app.exec()


if __name__ == "__main__":
    if "--wechat" in sys.argv and sys.stdout and not sys.stdout.isatty():
        wechat_window()
        sys.exit()
    window = tk.Tk()
    App(window)
    window.mainloop()
