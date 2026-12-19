mod config;
mod platform;
mod process;
mod stats;
mod updater;
use anyhow::{Context, Result, ensure};
use config::{Config, Prefs};
use process::{Mode, Msg, Task, cli};
use slint::ComponentHandle;
use stats::{Stats, model};
use std::{
    cell::RefCell,
    env, fs,
    io::{BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{ChildStdin, Command, Stdio},
    rc::Rc,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
slint::slint! { #[edition = "1.19"] export { Desktop, QuickMenu, Peer } from "app.slint"; }

enum Event {
    Probe(usize, usize, i32),
    Update(String),
}
struct App {
    cfg: Config,
    prefs: Prefs,
    index: usize,
    want: bool,
    flags: [bool; 6],
    state: PathBuf,
    task: Option<Task>,
    stopping: bool,
    background: Option<Task>,
    session: bool,
    tried_refresh: bool,
    refresh: Instant,
    stats: Stats,
    last: Instant,
    logs: Vec<String>,
    generation: usize,
    peers: Vec<Peer>,
    tx: mpsc::Sender<Event>,
    rx: mpsc::Receiver<Event>,
    tray: Option<platform::Tray>,
    menu: Option<QuickMenu>,
    visible: bool,
    exit: bool,
}
impl App {
    fn init(w: &Desktop, smoke: bool) -> Result<Self> {
        let state = env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                PathBuf::from(
                    env::var_os("HOME")
                        .or_else(|| env::var_os("USERPROFILE"))
                        .unwrap_or_default(),
                )
                .join(".local/state")
            })
            .join("szut-link");
        fs::create_dir_all(&state)?;
        let path = if smoke {
            env::current_dir()?.join("config.toml")
        } else {
            szut_link::config::client_path()?
        };
        let mut cfg = Config::new(path, state.join("last-node"));
        let index = cfg.load()?;
        let prefs: Prefs = toml::from_str(&cfg.source)?;
        let opt = &prefs.ui;
        let flags = [
            opt.autostart,
            opt.tray,
            prefs.update.enabled,
            opt.remember_connection,
            opt.broadcast
                .unwrap_or_else(|| prefs.discovery.iter().any(|ip| !ip.is_multicast())),
            opt.multicast
                .unwrap_or_else(|| prefs.discovery.iter().any(|ip| ip.is_multicast())),
        ];
        let want = !flags[3]
            || fs::read_to_string(state.join("last-enabled"))
                .ok()
                .as_deref()
                != Some("0");
        w.set_theme(match opt.theme.as_str() {
            "light" => 0,
            "dark" => 1,
            _ => 2,
        });
        w.set_dark(w.get_theme() == 1 || w.get_theme() == 2 && platform::dark());
        w.set_flags(model(flags.to_vec()));
        let peers = cfg
            .nodes
            .iter()
            .map(|n| Peer {
                label: n.name.clone().into(),
                latency: -3,
            })
            .collect::<Vec<_>>();
        let (tx, rx) = mpsc::channel();
        let mut app = Self {
            cfg,
            prefs,
            index,
            want,
            flags,
            state,
            task: None,
            stopping: false,
            background: None,
            session: false,
            tried_refresh: false,
            refresh: Instant::now(),
            stats: Stats::default(),
            last: Instant::now(),
            logs: vec![],
            generation: 0,
            peers,
            tx,
            rx,
            tray: None,
            menu: None,
            visible: true,
            exit: false,
        };
        if let Some(peer) = app.peers.get(index) {
            w.set_current(peer.clone());
        } else {
            w.set_notice("请在 client.toml 中添加至少一个节点".into());
        }
        app.stats.draw(w);
        app.log(w, "客户端已启动");
        Ok(app)
    }
    fn log(&mut self, w: &Desktop, s: &str) {
        if self.logs.len() >= 400 {
            self.logs.remove(0);
        }
        self.logs.push(format!(
            "{}  {}",
            chrono::Local::now().format("%H:%M:%S"),
            s
        ));
        w.set_logs(
            self.logs
                .iter()
                .enumerate()
                .rev()
                .map(|(i, l)| format!("{:03}  {l}\n", i + 1))
                .collect::<String>()
                .into(),
        )
    }
    fn vpn(&self) -> bool {
        self.cfg
            .nodes
            .get(self.index)
            .is_some_and(|n| n.via == "webvpn")
    }
    fn start(&mut self, w: &Desktop) -> Result<()> {
        if self.exit || self.task.is_some() || self.cfg.nodes.is_empty() {
            return Ok(());
        }
        if self.vpn() {
            self.background = None;
        }
        w.set_enabled_now(self.want);
        w.set_current(self.peers[self.index].clone());
        if self.vpn() && !self.session {
            if self.state.join("webvpn.cookie").is_file() {
                w.set_status("验证登录态".into());
                self.launch(Mode::Refresh)?;
            } else {
                self.login(w)?;
            }
            return Ok(());
        }
        w.set_login(false);
        if self.want {
            w.set_status("连接中".into());
            let mut cmd = cli()?;
            cmd.arg("-c")
                .arg(&self.cfg.path)
                .arg("--node")
                .arg(&self.cfg.nodes[self.index].name)
                .arg("--exit-on-eof");
            let mut task = Task::start(cmd, Mode::Tunnel)?;
            if self.vpn() {
                task.send("")?;
            }
            self.task = Some(task);
        } else {
            w.set_status("转发已关闭".into());
        }
        Ok(())
    }
    fn login(&mut self, w: &Desktop) -> Result<()> {
        self.session = false;
        w.set_expanded(false);
        w.set_login(true);
        w.set_status("等待登录".into());
        w.set_page(0);
        w.set_tab(0);
        w.set_qr(Default::default());
        self.launch(Mode::Scan)
    }
    fn launch(&mut self, mode: Mode) -> Result<()> {
        let mut cmd = cli()?;
        cmd.arg(match mode {
            Mode::Login => "login-ui",
            Mode::Scan => "wechat-ui",
            Mode::Refresh => "session-ui",
            _ => unreachable!(),
        });
        self.task = Some(Task::start(cmd, mode)?);
        Ok(())
    }
    fn stop(&mut self, w: &Desktop) -> Result<()> {
        if let Some(t) = self.task.as_mut() {
            if t.mode == Mode::Tunnel {
                self.stopping = true;
                t.input.take();
                w.set_status("断开中".into());
                return Ok(());
            }
            let _ = t.cancel.send(());
            self.task = None;
        }
        self.start(w)
    }
    fn probe(&mut self, w: &Desktop) {
        self.generation += 1;
        let round = self.generation;
        for (i, n) in self.cfg.nodes.iter().enumerate() {
            self.peers[i].latency = -1;
            let tx = self.tx.clone();
            let path = self.cfg.path.clone();
            let name = n.name.clone();
            thread::spawn(move || {
                let r = (|| -> Option<i32> {
                    let out = cli()
                        .ok()?
                        .arg("-c")
                        .arg(path)
                        .args(["--node", &name, "probe"])
                        .stdin(Stdio::null())
                        .output()
                        .ok()?;
                    String::from_utf8_lossy(&out.stdout)
                        .rsplit_once("RTT ")?
                        .1
                        .split_whitespace()
                        .next()?
                        .parse::<f64>()
                        .ok()
                        .map(|n| n.round() as i32)
                })();
                let _ = tx.send(Event::Probe(round, i, r.unwrap_or(-2)));
            });
        }
        w.set_peers(model(self.peers.clone()));
    }
    fn flag(&mut self, w: &Desktop, i: usize) -> Result<()> {
        let val = !self.flags[i];
        if val && i >= 4 {
            ensure!(
                self.prefs
                    .discovery
                    .iter()
                    .any(|ip| ip.is_multicast() == (i == 5)),
                "请先在 discovery 配置对应的目标地址"
            )
        }
        if i == 0 {
            platform::autostart(val)?
        }
        self.cfg.set(
            if i == 2 { "update" } else { "ui" },
            [
                "autostart",
                "tray",
                "enabled",
                "remember_connection",
                "broadcast",
                "multicast",
            ][i],
            toml_edit::value(val),
        )?;
        self.flags[i] = val;
        w.set_flags(model(self.flags.to_vec()));
        if i == 1 && !val {
            self.show(w);
        }
        if i == 3 && val {
            self.remember()?
        }
        if i >= 4 && self.task.as_ref().is_some_and(|t| t.mode == Mode::Tunnel) {
            self.stop(w)?
        }
        Ok(())
    }
    fn remember(&self) -> Result<()> {
        if self.flags[3] {
            fs::write(
                self.state.join("last-enabled"),
                if self.want { "1" } else { "0" },
            )?;
        }
        Ok(())
    }
    fn action(&mut self, w: &Desktop, a: &str, i: usize) -> Result<()> {
        w.set_notice("".into());
        match a {
            "min" => w.window().set_minimized(true),
            "drag" => platform::drag(),
            "close" => self.hide(w),
            "power" if !w.get_login() && !self.cfg.nodes.is_empty() => {
                self.tried_refresh = false;
                self.want = !self.want;
                self.remember()?;
                w.set_enabled_now(self.want);
                self.stop(w)?;
            }
            "expand" if !w.get_login() => {
                w.set_expanded(!w.get_expanded());
                if w.get_expanded() {
                    self.probe(w)
                }
            }
            "node" => {
                w.set_expanded(false);
                if self.index != i {
                    self.tried_refresh = false;
                    self.index = i;
                    self.cfg.remember(i)?;
                    w.set_current(self.peers[i].clone());
                    self.stop(w)?;
                }
            }
            "theme" => {
                self.cfg.set(
                    "ui",
                    "theme",
                    toml_edit::value(["light", "dark", "system"][i]),
                )?;
                w.set_theme(i as i32);
                w.set_dark(i == 1 || i == 2 && platform::dark())
            }
            "flag" => self.flag(w, i)?,
            "about" => w.set_notice(format!("szut-link  v{}", env!("CARGO_PKG_VERSION")).into()),
            "copy" => {
                let mut child = Command::new("clip.exe")
                    .creation_flags(0x08000000)
                    .stdin(Stdio::piped())
                    .spawn()?;
                let bytes = w
                    .get_logs()
                    .encode_utf16()
                    .flat_map(u16::to_le_bytes)
                    .collect::<Vec<_>>();
                child.stdin.take().unwrap().write_all(&bytes)?;
                ensure!(child.wait()?.success(), "复制失败");
                w.set_notice("已复制".into());
            }
            "logout" => {
                self.background = None;
                self.session = false;
                self.refresh = Instant::now();
                let _ = fs::remove_file(self.state.join("webvpn.cookie"));
                w.set_page(0);
                if self.vpn() {
                    self.stop(w)?;
                } else {
                    w.set_notice("已清除登录态，直连节点无需登录".into());
                }
            }
            "tab" | "code" => {
                if let Some(t) = self.task.take() {
                    let _ = t.cancel.send(());
                }
                w.set_secret(false);
                w.set_prompt("验证码".into());
                w.set_answer("".into());
                w.set_qr(Default::default());
                if a == "tab" {
                    w.set_tab(i as i32);
                    w.set_account("".into());
                    if i == 0 {
                        self.launch(Mode::Scan)?;
                    }
                } else {
                    let account = w.get_account();
                    ensure!(
                        !account.trim().is_empty() && !account.contains(['\r', '\n']),
                        "请填写账号"
                    );
                    self.launch(Mode::Login)?;
                    self.task.as_mut().unwrap().send(account.trim())?;
                    w.set_notice("正在请求验证码".into());
                }
            }
            "submit" => {
                let answer = w.get_answer();
                w.set_answer("".into());
                ensure!(
                    !answer.is_empty() && !answer.contains(['\r', '\n']),
                    "请输入内容"
                );
                self.task
                    .as_mut()
                    .context("请先获取验证码")?
                    .send(&answer)?;
            }
            _ => {}
        }
        Ok(())
    }
    fn show(&mut self, w: &Desktop) {
        self.visible = true;
        platform::show(w);
        self.stats.draw(w)
    }
    fn hide(&mut self, w: &Desktop) {
        if self.flags[1] && self.tray.as_mut().is_some_and(|t| t.update(true, w)) {
            self.visible = false;
            platform::hide();
        } else {
            self.quit(w)
        }
    }
    fn quit(&mut self, w: &Desktop) {
        self.exit = true;
        self.background = None;
        let _ = self.stop(w);
        if self.task.is_none() {
            let _ = slint::quit_event_loop();
        }
    }
}

impl App {
    fn line(&mut self, w: &Desktop, s: &str) -> Result<()> {
        if let Some(rest) = s.strip_prefix("STATS ") {
            let v = rest.split_whitespace().collect::<Vec<_>>();
            self.tried_refresh = false;
            self.stats.add(&v);
            self.stats.rates(w);
            if let Some(Ok(ms)) = v.get(2).map(|s| s.parse::<f64>()) {
                let mut p = w.get_current();
                p.latency = ms.round() as i32;
                w.set_current(p)
            }
            if !w.get_connected() {
                w.set_connected(true);
                w.set_status("已连接".into());
                self.log(w, "转发已连接")
            }
        } else if let Some(q) = s.strip_prefix("QR ") {
            w.set_qr(stats::qr(q)?);
            w.set_notice("请用微信扫码并确认".into())
        } else if let Some(p) = s.strip_prefix("PROMPT ") {
            if p == "Email or mobile" {
                return Ok(());
            }
            w.set_secret(p.contains("password"));
            w.set_prompt(
                if p.contains("Current") {
                    "当前密码"
                } else if p.contains("Confirm") {
                    "确认新密码"
                } else if p.contains("New") {
                    "新密码"
                } else {
                    "验证码"
                }
                .into(),
            );
            w.set_notice(
                if w.get_secret() {
                    "认证服务要求更新密码"
                } else {
                    "请输入收到的验证码"
                }
                .into(),
            );
        } else if s.contains("Disconnected:") {
            w.set_connected(false);
            self.stats.disconnected();
            w.set_status("重新连接中".into());
            self.log(w, "连接中断，正在重试");
        } else if s.starts_with("Error:") {
            self.log(w, "操作失败，请检查网络、权限或配置");
        }
        Ok(())
    }
    fn done(&mut self, w: &Desktop, ok: bool) -> Result<()> {
        let t = self.task.take().unwrap();
        if self.exit {
            slint::quit_event_loop()?;
            return Ok(());
        }
        match t.mode {
            Mode::Tunnel => {
                self.stats.disconnected();
                self.stats.rates(w);
                w.set_connected(false);
                w.set_status("已断开".into());
                self.log(w, "转发已断开");
                if self.visible {
                    self.stats.draw(w)
                }
                if self.stopping {
                    self.stopping = false;
                    if !self.cfg.nodes.is_empty() {
                        self.cfg.remember(self.index)?;
                    }
                    self.start(w)?
                } else if !ok && self.vpn() && !self.tried_refresh {
                    self.tried_refresh = true;
                    self.session = false;
                    self.launch(Mode::Refresh)?
                } else if !ok {
                    w.set_status("连接失败".into());
                    w.set_notice("请检查权限、Wintun 和节点配置".into())
                }
            }
            Mode::Refresh => {
                if ok && self.session {
                    self.refresh = Instant::now();
                    self.log(w, "登录态已续期");
                    if self.task.is_none() && self.vpn() {
                        self.start(w)?
                    }
                } else if !ok {
                    self.refresh = Instant::now();
                    self.log(w, "暂时无法续期，将重试");
                    if self.vpn() && !self.session {
                        w.set_status("等待网络".into());
                    }
                    w.set_notice("网络异常，稍后重试".into());
                }
            }
            Mode::Login | Mode::Scan => {
                w.set_answer("".into());
                w.set_qr(Default::default());
                if ok {
                    self.session = true;
                    self.refresh = Instant::now();
                    w.set_account("".into());
                    w.set_login(false);
                    w.set_notice("".into());
                    self.log(w, "登录成功");
                    self.start(w)?;
                } else {
                    w.set_notice("登录未完成，请重试".into());
                }
            }
        }
        Ok(())
    }
    fn poll(&mut self, w: &Desktop) -> Result<()> {
        if let Some(menu) = &self.menu
            && menu.window().is_visible()
            && platform::menu_dismissed()
        {
            menu.hide()?;
        }
        match platform::ACTION.swap(0, std::sync::atomic::Ordering::AcqRel) {
            1 => self.show(w),
            2 => self.action(w, "power", 0)?,
            3 => {
                self.show(w);
                w.set_page(0);
                w.set_expanded(false);
                self.action(w, "expand", 0)?
            }
            i @ 4..=5 => {
                self.show(w);
                w.set_page(i as i32 - 3)
            }
            6 => self.quit(w),
            8 => {
                if self.menu.is_none() {
                    let menu = QuickMenu::new()?;
                    let weak = menu.as_weak();
                    menu.on_select(move |id| {
                        if let Some(menu) = weak.upgrade() {
                            let _ = menu.hide();
                        }
                        platform::ACTION.store(id as u32, std::sync::atomic::Ordering::Release);
                    });
                    self.menu = Some(menu);
                }
                let menu = self.menu.as_ref().unwrap();
                menu.set_enabled_now(self.want);
                menu.set_dark(w.get_dark());
                menu.set_state(w.get_status());
                if menu.window().is_visible() {
                    menu.hide()?
                } else {
                    platform::popup(menu)?;
                }
            }
            7 => {
                if self.visible {
                    self.hide(w)
                } else {
                    self.show(w)
                }
            }
            _ => {}
        }
        while let Ok(e) = self.rx.try_recv() {
            match e {
                Event::Probe(g, i, ms) if g == self.generation && w.get_expanded() => {
                    self.peers[i].latency = ms;
                    w.set_peers(model(self.peers.clone()));
                    if i == self.index && !w.get_connected() {
                        w.set_current(self.peers[i].clone())
                    }
                }
                Event::Update(s) => self.log(w, &s),
                _ => {}
            }
        }
        while let Some(Ok(msg)) = self.task.as_ref().map(|t| t.rx.try_recv()) {
            match msg {
                Msg::Line(s) if s == "VALID" => {
                    self.session = true;
                }
                Msg::Line(s) if s == "EXPIRED" => {
                    self.task = None;
                    self.session = false;
                    let _ = fs::remove_file(self.state.join("webvpn.cookie"));
                    if self.vpn() {
                        self.login(w)?
                    }
                    break;
                }
                Msg::Line(s) => self.line(w, &s)?,
                Msg::Done(ok) => {
                    self.done(w, ok)?;
                    break;
                }
            }
        }
        while let Some(Ok(msg)) = self.background.as_ref().map(|t| t.rx.try_recv()) {
            match msg {
                Msg::Line(line) if line == "EXPIRED" => {
                    self.session = false;
                    let _ = fs::remove_file(self.state.join("webvpn.cookie"));
                    self.log(w, "WebVPN 登录已过期");
                }
                Msg::Done(ok) => {
                    self.background = None;
                    self.refresh = Instant::now();
                    if !ok {
                        self.log(w, "暂时无法续期，将重试");
                    }
                }
                _ => {}
            }
        }
        if self.last.elapsed().as_secs() >= 1 {
            self.last = Instant::now();
            if self.visible
                && !w.window().is_minimized()
                && w.get_page() == 0
                && self.stats.moving()
            {
                self.stats.draw(w)
            }
            if w.get_theme() == 2 {
                w.set_dark(platform::dark())
            }
            if let Some(t) = self.tray.as_mut() {
                t.update(self.flags[1], w);
            }
            if !self.exit
                && self.background.is_none()
                && (self.task.is_none() || !self.vpn())
                && self.refresh.elapsed().as_secs()
                    >= self.prefs.refresh_interval_secs.unwrap_or(600).max(1)
                && self.state.join("webvpn.cookie").is_file()
            {
                if self.vpn() {
                    self.launch(Mode::Refresh)?;
                } else {
                    let mut cmd = cli()?;
                    cmd.arg("session-ui");
                    self.background = Some(Task::start(cmd, Mode::Refresh)?);
                }
            }
        }
        Ok(())
    }
}
pub fn run() -> Result<()> {
    let smoke = env::args().any(|a| a == "--smoke");
    let tun = env::args().any(|a| a == "--tun");
    if !smoke && !platform::first() {
        return Ok(());
    }
    let w = Desktop::new()?;
    if smoke && !tun {
        w.set_qr(stats::qr(&format!("21 {}", "1".repeat(441)))?);
        w.show()?;
        let mut stats = Stats::default();
        stats.add(&["25", "43", "5", "2", "30", "45"]);
        stats.draw(&w);
        w.set_flags(model(vec![false, true, true, true, false, false]));
        for page in [0, 1, 2] {
            w.set_page(page);
            w.set_dark(page == 2);
            let _ = w.window().take_snapshot()?;
        }
        w.set_page(0);
        w.set_login(true);
        for tab in [0, 1, 2] {
            w.set_tab(tab);
            let _ = w.window().take_snapshot()?;
        }
        w.hide()?;
        return Ok(());
    }
    let mut app = App::init(&w, smoke)?;
    if !smoke && updater::start(&app) {
        return Ok(());
    }
    w.show()?;

    if let Err(e) = app.start(&w) {
        w.set_notice(e.to_string().into());
    }

    let app = Rc::new(RefCell::new(app));
    let a = app.clone();
    let handle = w.as_weak();
    w.on_action(move |key, i| {
        if let Some(w) = handle.upgrade()
            && let Err(e) = a.borrow_mut().action(&w, &key, i as usize)
        {
            w.set_notice(e.to_string().into());
        }
    });
    let a = app.clone();
    let handle = w.as_weak();
    w.window().on_close_requested(move || {
        if let Some(w) = handle.upgrade() {
            a.borrow_mut().hide(&w);
        }
        slint::CloseRequestResponse::KeepWindowShown
    });
    let timer = slint::Timer::default();
    let a = app.clone();
    let handle = w.as_weak();
    let started = Instant::now();
    timer.start(
        slint::TimerMode::Repeated,
        Duration::from_millis(180),
        move || {
            if let Some(w) = handle.upgrade() {
                let Ok(mut a) = a.try_borrow_mut() else {
                    return;
                };
                if !smoke && a.tray.is_none() && started.elapsed().as_secs() < 3 {
                    if let Ok(mut t) = platform::Tray::new(&w) {
                        t.update(a.flags[1], &w);
                        a.tray = Some(t);
                        if env::args().any(|a| a == "--autostart") && a.flags[1] {
                            a.hide(&w);
                        }
                    } else if started.elapsed().as_millis() > 2600 {
                        w.set_notice("托盘不可用，关闭窗口将退出".into())
                    }
                }
                if let Err(e) = a.poll(&w) {
                    w.set_notice(e.to_string().into());
                }
                if smoke && !a.exit && (w.get_connected() || started.elapsed().as_secs() > 20) {
                    a.quit(&w);
                }
            }
        },
    );
    slint::run_event_loop()?;
    if smoke {
        ensure!(app.borrow().stats.since.is_some(), "GUI tunnel failed")
    }
    Ok(())
}
