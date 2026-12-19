#![cfg_attr(windows, windows_subsystem = "windows")]
mod config;
mod smoke;
mod ui;
use anyhow::{Context, Result, ensure};
use config::{Config, Node};
use std::{
    env,
    io::{BufRead, BufReader, Write},
    path::PathBuf,
    process::{ChildStdin, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use ui::*;

const TICKET: &str = "wengine_vpn_ticketwebvpn_szut_edu_cn";
#[cfg(target_os = "linux")]
const LOGIN_URL: &str = "https://webvpn.szut.edu.cn/https/77726476706e69737468656265737421f3f652d2342a7d44300d8db9d6562d/cas/login?service=https%3A%2F%2Fwebvpn.szut.edu.cn%2Flogin%3Fcas_login%3Dtrue";
fn sibling(name: &str) -> Result<PathBuf> {
    Ok(env::current_exe()?.with_file_name(format!("{name}{}", env::consts::EXE_SUFFIX)))
}
fn command(path: PathBuf) -> Command {
    #[allow(unused_mut)]
    let mut cmd = Command::new(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd
}
fn cli(_elevate: bool) -> Result<Command> {
    let exe = sibling("szut-link")?;
    #[cfg(target_os = "linux")]
    if _elevate && unsafe { libc::geteuid() } != 0 {
        let mut cmd = Command::new("pkexec");
        cmd.arg(exe);
        return Ok(cmd);
    }
    Ok(command(exe))
}
fn paths() -> Result<Config> {
    let home = PathBuf::from(
        env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).context("没有用户目录")?,
    );
    let path = |var: &str, default: &str| {
        env::var_os(var)
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(default))
            .join("szut-link")
    };
    let file = path("XDG_CONFIG_HOME", ".config").join("client.toml");
    let state = path("XDG_STATE_HOME", ".local/state").join("last-node");
    if !file.exists() {
        ensure!(
            cli(false)?.arg("nodes").output()?.status.success(),
            "无法创建初始配置"
        );
    }
    Ok(Config::new(file, state))
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Tunnel,
    Probe,
    Login,
    Scan,
    Ticket,
}
enum Msg {
    Line(String),
    Done(bool),
}
struct Task {
    mode: Mode,
    input: Option<ChildStdin>,
    rx: mpsc::Receiver<Msg>,
    cancel: mpsc::Sender<()>,
}
impl Task {
    fn start(mut cmd: Command, mode: Mode) -> Result<Self> {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let input = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (tx, rx) = mpsc::channel();
        let (cancel, stop) = mpsc::channel();
        thread::spawn(move || {
            let ok = thread::scope(|scope| {
                scope.spawn(|| {
                    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                        let _ = tx.send(Msg::Line(line));
                    }
                });
                scope.spawn(|| {
                    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                        if mode != Mode::Scan {
                            let _ = tx.send(Msg::Line(line));
                        }
                    }
                });
                loop {
                    match child.try_wait() {
                        Ok(Some(s)) => break s.success(),
                        Err(_) => break false,
                        _ => {}
                    }
                    if stop.recv_timeout(Duration::from_millis(120))
                        != Err(mpsc::RecvTimeoutError::Timeout)
                    {
                        let _ = child.kill();
                        let _ = child.wait();
                        break false;
                    }
                }
            });
            let _ = tx.send(Msg::Done(ok));
        });
        Ok(Self {
            mode,
            input,
            rx,
            cancel,
        })
    }
    fn send(&mut self, text: &str) -> Result<()> {
        let pipe = self.input.as_mut().context("输入通道已关闭")?;
        writeln!(pipe, "{text}")?;
        pipe.flush()?;
        Ok(())
    }
}
struct App {
    ui: Ui,
    cfg: Config,
    index: Option<usize>,
    vpn: bool,
    deleting: bool,
    task: Option<Task>,
    ticket: Option<String>,
    closing: bool,
    stop_at: Option<Instant>,
}
impl App {
    fn new(ui: Ui, cfg: Config) -> Self {
        Self {
            ui,
            cfg,
            index: None,
            vpn: false,
            deleting: false,
            task: None,
            ticket: None,
            closing: false,
            stop_at: None,
        }
    }
    fn render(&self) {
        let free = self.task.is_none();
        let picked = self.index.is_some();
        for i in [
            PICK, RELOAD, NAME, ADDRESS, VIA, NEW, SAVE, DELETE, PROBE, LOGIN, QR,
        ] {
            self.ui
                .enable(i, free && (!matches!(i, DELETE | PROBE) || picked));
        }
        self.ui.enable(INPUT, false);
        self.ui.enable(SUBMIT, false);
        self.ui.set(INPUT, "");
        self.ui.set(PROMPT, "WebVPN");
        self.ui.set(
            CONNECT,
            match self.task.as_ref().map(|t| t.mode) {
                None => "连接",
                Some(Mode::Tunnel) => "断开",
                Some(_) => "取消",
            },
        );
        self.ui
            .enable(CONNECT, (!free || picked) && self.stop_at.is_none());
        self.ui.set(VIA, if self.vpn { "WebVPN" } else { "直连" });
        self.ui.set(DELETE, "删除");
    }
    fn select(&mut self, i: usize) {
        let node = self.cfg.nodes.get(i);
        self.index = node.map(|_| i);
        self.vpn = node.is_some_and(|n| n.via == "webvpn");
        self.ui.set(NAME, node.map_or("", |n| &n.name));
        self.ui.set(ADDRESS, node.map_or("", |n| &n.address));
        self.ui.set(
            NOTICE,
            if node.is_some() {
                "修改名称或 IPv4 地址后点击保存。"
            } else {
                "输入节点名称和 IPv4 地址，可附端口。"
            },
        );
        self.ui.set(METRICS, "↑ —       ↓ —       RTT —");
        self.render()
    }
    fn refresh(&mut self, i: usize) {
        self.ui
            .list(self.cfg.nodes.iter().map(|n| n.name.clone()), i);
        self.select(i)
    }
    fn start(&mut self, mode: Mode) -> Result<()> {
        let mut cmd = match mode {
            Mode::Tunnel | Mode::Probe => {
                let node = &self.cfg.nodes[self.index.context("请选择节点")?];
                let mut c = cli(mode == Mode::Tunnel || node.via == "webvpn")?;
                c.arg("-c")
                    .arg(&self.cfg.path)
                    .arg("--node")
                    .arg(&node.name)
                    .arg(if mode == Mode::Probe {
                        "probe"
                    } else {
                        "--exit-on-eof"
                    });
                c
            }
            Mode::Scan => {
                #[cfg(windows)]
                {
                    command(sibling("szut-link-qr")?)
                }
                #[cfg(target_os = "linux")]
                {
                    let mut c = command(env::current_exe()?);
                    c.arg("--wechat");
                    c
                }
            }
            _ => cli(true)?,
        };
        if mode == Mode::Login {
            cmd.arg("login-ui");
        }
        if mode == Mode::Ticket {
            cmd.arg("login-ticket");
        }
        let mut task = Task::start(cmd, mode)?;
        match mode {
            Mode::Probe | Mode::Tunnel => task.send("")?,
            Mode::Ticket => task.send(&self.ticket.take().context("未取得会话")?)?,
            _ => {}
        }
        self.task = Some(task);
        self.ui.set(
            STATUS,
            match mode {
                Mode::Scan => "等待扫码",
                Mode::Tunnel => "正在连接",
                Mode::Probe => "检测中",
                _ => "登录中",
            },
        );
        self.ui.set(NOTICE, "");
        self.render();
        Ok(())
    }
    fn action(&mut self, id: usize) -> Result<()> {
        if id != DELETE {
            self.deleting = false;
            self.ui.set(DELETE, "删除");
        }
        if id == EXIT {
            self.closing = true;
        }
        if let Some(task) = &mut self.task {
            if id == SUBMIT {
                let answer = self.ui.get(INPUT);
                self.ui.set(INPUT, "");
                self.ui.enable(INPUT, false);
                self.ui.enable(SUBMIT, false);
                task.send(&answer)?;
            } else if matches!(id, EXIT | CONNECT) && self.stop_at.is_none() {
                task.input.take();
                self.stop_at = Some(Instant::now());
                self.ui.enable(CONNECT, false);
                self.ui.set(STATUS, "正在停止");
                if task.mode == Mode::Scan {
                    let _ = task.cancel.send(());
                }
            }
            return Ok(());
        }
        match id {
            RELOAD => {
                let i = self.cfg.load()?;
                self.refresh(i);
            }
            PICK => self.select(self.ui.selected()),
            NEW => self.refresh(usize::MAX),
            VIA => {
                self.vpn = !self.vpn;
                self.render();
            }
            SAVE => {
                let n = Node {
                    name: self.ui.get(NAME).trim().into(),
                    address: self.ui.get(ADDRESS).trim().into(),
                    via: if self.vpn { "webvpn" } else { "direct" }.into(),
                };
                let i = self.cfg.change(self.index, Some(n))?;
                self.refresh(i);
                self.ui.set(NOTICE, "已保存");
            }
            DELETE if !self.deleting => {
                self.deleting = true;
                self.ui.set(DELETE, "确认删除");
                self.ui.set(NOTICE, "再次点击确认删除该节点。");
            }
            DELETE => {
                self.cfg.change(self.index, None)?;
                self.deleting = false;
                self.refresh(0);
            }
            PROBE => self.start(Mode::Probe)?,
            CONNECT => self.start(Mode::Tunnel)?,
            LOGIN => self.start(Mode::Login)?,
            QR => self.start(Mode::Scan)?,
            _ => {}
        }
        Ok(())
    }
    fn line(&mut self, mode: Mode, line: &str) -> Result<()> {
        if mode == Mode::Scan {
            if line.starts_with(&format!("{TICKET}=")) {
                self.ticket = Some(line.to_owned());
            }
        } else if let Some(prompt) = line.strip_prefix("PROMPT ") {
            let label = match prompt {
                "Email or mobile" => "邮箱或手机号",
                "Existing verification code:" => "已有验证码",
                "Verification code:" => "验证码",
                "New password:" => "新密码",
                "Confirm new password:" => "确认新密码",
                _ => "学校要求修改密码，请输入原密码",
            };
            self.ui.set(PROMPT, label);
            self.ui.mask(prompt != "Email or mobile");
            self.ui.enable(INPUT, true);
            self.ui.enable(SUBMIT, true);
        } else if let Some(stats) = line.strip_prefix("STATS ") {
            let mut fields = stats.split_whitespace();
            let mut speed = || {
                fields
                    .next()
                    .and_then(|v| v.parse::<f64>().ok())
                    .unwrap_or(0.)
                    / 1024.
            };
            let up = speed();
            let down = speed();
            self.ui.set(
                METRICS,
                &format!(
                    "↑ {up:.1} KiB/s      ↓ {down:.1} KiB/s      RTT {} ms",
                    fields.next().unwrap_or("-")
                ),
            );
        } else {
            if mode == Mode::Tunnel && line.ends_with("Tunnel ready") {
                self.ui.set(STATUS, "已连接");
                self.cfg.remember(self.index.unwrap())?;
            } else if line.contains("Disconnected:") {
                self.ui.set(STATUS, "正在重连");
            }
            self.ui.set(NOTICE, line);
        }
        Ok(())
    }
    fn poll(&mut self) -> Result<()> {
        while let Some(task) = &self.task {
            let mode = task.mode;
            if self
                .stop_at
                .is_some_and(|t| t.elapsed() > Duration::from_secs(4))
            {
                let _ = task.cancel.send(());
            }
            match task.rx.try_recv() {
                Ok(Msg::Line(line)) => self.line(mode, &line)?,
                Ok(Msg::Done(ok)) => {
                    self.task = None;
                    let cancelled = self.stop_at.take().is_some();
                    self.render();
                    self.ui.set(STATUS, "未连接");
                    if mode == Mode::Tunnel {
                        self.ui.set(METRICS, "↑ —       ↓ —       RTT —");
                    }
                    if cancelled {
                        self.ticket = None;
                        self.ui.set(NOTICE, "已停止");
                    } else if mode == Mode::Scan {
                        if ok && self.ticket.is_some() {
                            self.start(Mode::Ticket)?;
                        } else {
                            self.ui
                                .set(NOTICE, "扫码未完成，请检查系统 WebView2 或 WebKitGTK 4.1。");
                        }
                    } else if ok && matches!(mode, Mode::Login | Mode::Ticket) {
                        self.ui.set(NOTICE, "WebVPN 登录成功");
                    } else if !ok {
                        self.ui.set(STATUS, "操作失败");
                    }
                    break;
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(_) => {
                    self.task = None;
                    self.render();
                    anyhow::bail!("子进程已退出");
                }
            }
        }
        Ok(())
    }
    fn run(&mut self) -> Result<()> {
        self.render();
        if let Err(e) = self.action(RELOAD) {
            self.ui.set(NOTICE, &e.to_string());
        }
        while !self.closing || self.task.is_some() {
            if let Some(event) = self.ui.event(self.task.is_none())
                && let Err(e) = self.action(event)
            {
                self.ui.set(NOTICE, &e.to_string());
            }
            if let Err(e) = self.poll() {
                self.ui.set(NOTICE, &e.to_string());
            }
            if self.task.is_some() {
                thread::sleep(Duration::from_millis(35));
            }
        }
        Ok(())
    }
}
fn main() -> Result<()> {
    #[cfg(target_os = "linux")]
    if env::args().nth(1).as_deref() == Some("--wechat") {
        use std::io::IsTerminal;
        ensure!(!std::io::stdout().is_terminal(), "请从主窗口打开扫码登录");
        return ui::wechat();
    }
    #[cfg(target_os = "linux")]
    if env::args().nth(1).as_deref() == Some("--smoke-webkit") {
        return ui::wechat();
    }
    let ui = Ui::new()?;
    if env::args().nth(1).as_deref() == Some("--smoke") {
        return smoke::run(ui, env::args().nth(2).as_deref() == Some("--tun"));
    }
    App::new(ui, paths()?).run()
}
