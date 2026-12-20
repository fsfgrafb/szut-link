mod config;
mod elevation;
mod login;
mod logs;
mod platform;
mod probes;
mod process;
mod smoke;
mod stats;
mod tray_menu;
mod updater;
use anyhow::{Context, Result, ensure};
use config::Config;
use login::{LoginPrefs, Method};
use logs::{RecentLogs, SessionLog};
use process::{Mode, Msg, Task, cli};
use slint::{ComponentHandle, Model};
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
slint::slint! { #[edition = "1.19"] export { ChartTick, CodeState, Desktop, LinkState, LogEntry, LogTone, Peer, ScanState } from "app.slint"; }

// NodeRow only animates while an initial measurement is outstanding.
const NO_DIRECT_PROBE: i32 = -5;
const PROBE_FAILED: i32 = -4;
const UNMEASURED: i32 = -3;
const TIMED_OUT: i32 = -2;
const MEASURING: i32 = -1;

enum Event {
    Update(String),
}
#[derive(Clone, Copy)]
enum SignOut {
    Manual,
    Expired,
    Invalid,
}
#[derive(Default, Clone)]
struct ProbeState {
    started: Option<Instant>,
    next: Option<Instant>,
}

impl ProbeState {
    fn begin(&mut self, selected: bool, opening: bool, now: Instant) -> bool {
        if self.started.is_some()
            || (!selected && !opening)
            || (selected && self.next.is_some_and(|due| now < due))
        {
            return false;
        }
        self.started = Some(now);
        self.next = None;
        true
    }

    fn measured(&mut self, now: Instant, interval_secs: u64) {
        self.next = now.checked_add(Duration::from_secs(interval_secs));
    }

    fn finish(&mut self, started: Instant, now: Instant, interval_secs: u64) -> bool {
        // Discard a reply from a previous login or a superseded tunnel.
        if self.started != Some(started) {
            return false;
        }
        self.started = None;
        // Ignore a superseded result within the current refresh period.
        if self.next.is_some_and(|due| now < due) {
            return false;
        }
        self.measured(now, interval_secs);
        true
    }
}

fn probe_result(out: std::io::Result<std::process::Output>) -> i32 {
    let Ok(out) = out else { return PROBE_FAILED };
    if out.status.success() {
        return String::from_utf8_lossy(&out.stdout)
            .rsplit_once("RTT ")
            .and_then(|(_, rtt)| rtt.split_whitespace().next())
            .and_then(|rtt| rtt.parse::<f64>().ok())
            .filter(|rtt| rtt.is_finite() && *rtt >= 0.0)
            .map_or(PROBE_FAILED, |rtt| rtt.round() as i32);
    }
    let error = String::from_utf8_lossy(&out.stderr).to_ascii_lowercase();
    if error.contains("direct probe would use active tunnel") {
        NO_DIRECT_PROBE
    } else if error.split_whitespace().any(|word| word == "timeout")
        || ["timed out", "deadline has elapsed", "os error 10060"]
            .iter()
            .any(|msg| error.contains(msg))
    {
        TIMED_OUT
    } else {
        PROBE_FAILED
    }
}

const NEED_ADMIN: &str = "未获得管理员权限，转发已暂停";

struct App {
    cfg: Config,
    login_prefs: LoginPrefs,
    login_account: String,
    login_error: Option<&'static str>,
    index: usize,
    want: bool,
    can_forward: bool,
    flags: [bool; 4],
    state: PathBuf,
    task: Option<Task>,
    stopping: bool,
    disconnected: bool,
    active_routes: usize,
    tunnel_delay: Option<i32>,
    background: Option<Task>,
    retiring: Vec<mpsc::Receiver<Msg>>,
    signing_out: Option<SignOut>,
    ignore_ticket: bool,
    session: bool,
    tried_refresh: bool,
    refresh: Instant,
    verify_retry_secs: u64,
    stats: Stats,
    last: Instant,
    logs: RecentLogs,
    session_log: SessionLog,
    probes: Vec<ProbeState>,
    probe_pool: probes::Pool,
    probe_config_stale: bool,
    peers: Vec<Peer>,
    tx: mpsc::Sender<Event>,
    rx: mpsc::Receiver<Event>,
    tray: Option<platform::Tray>,
    visible: bool,
    monitor_active: bool,
    chart_visible: bool,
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
        let mut app = Self::with_config(w, state, path)?;
        if !smoke {
            match platform::autostart_enabled() {
                Ok(enabled) if enabled != app.flags[0] => {
                    app.flags[0] = enabled;
                    w.set_flags(model(app.flags.to_vec()));
                    app.log(w, "开机自启配置与系统不一致，已显示当前程序的实际状态");
                }
                Err(err) => app.log(w, &err.to_string()),
                _ => {}
            }
        }
        Ok(app)
    }
    fn with_config(w: &Desktop, state: PathBuf, path: PathBuf) -> Result<Self> {
        let (cfg, index) = Config::load(path, state.join("last-node"))?;
        let opt = &cfg.settings.ui;
        let flags = [
            opt.autostart,
            opt.tray,
            cfg.settings.update.enabled,
            opt.remember_connection,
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
        w.invoke_apply_theme(w.get_theme() == 1 || w.get_theme() == 2 && platform::dark());
        w.set_flags(model(flags.to_vec()));
        w.set_direct_available(
            cfg.settings
                .nodes
                .iter()
                .any(|n| n.via == config::Access::Direct),
        );
        let peers = cfg
            .settings
            .nodes
            .iter()
            .map(|n| Peer {
                label: n.name.clone().into(),
                latency: UNMEASURED,
            })
            .collect::<Vec<_>>();
        let (tx, rx) = mpsc::channel();
        let mut app = Self {
            cfg,
            index,
            want,
            can_forward: platform::can_manage_adapter(),
            flags,
            login_prefs: LoginPrefs::load(&state).unwrap_or_default(),
            login_account: String::new(),
            login_error: None,
            session_log: SessionLog(state.join("gui.log")),
            state,
            task: None,
            stopping: false,
            disconnected: false,
            active_routes: 0,
            tunnel_delay: None,
            background: None,
            retiring: Vec::new(),
            signing_out: None,
            ignore_ticket: false,
            session: false,
            tried_refresh: false,
            refresh: Instant::now(),
            verify_retry_secs: 0,
            stats: Stats::default(),
            last: Instant::now(),
            logs: RecentLogs::bind(w),
            probes: vec![ProbeState::default(); peers.len()],
            probe_pool: probes::Pool::default(),
            probe_config_stale: false,
            peers,
            tx,
            rx,
            tray: None,
            visible: true,
            monitor_active: false,
            chart_visible: false,
            exit: false,
        };
        app.log(w, "客户端已启动");
        w.set_peers(model(app.peers.clone()));
        if let Some(peer) = app.peers.get(index) {
            w.set_current(peer.clone());
        } else {
            app.log(w, "请在 client.toml 中添加至少一个节点");
            w.set_page(1);
        }
        app.stats.draw(w);
        Ok(app)
    }
    fn log(&mut self, w: &Desktop, s: &str) {
        let single_line = s.replace(['\r', '\n', '\t'], " ");
        let s = single_line.trim();
        let now = chrono::Local::now();
        let stamp = now.format("%H:%M:%S").to_string();
        if let Err(e) = self.session_log.append(&now, s) {
            self.logs.push(&stamp, &format!("写入日志失败：{e}"));
        }
        self.logs.push(&stamp, s);
        // Once the buffer is full an append no longer changes its length.
        w.set_log_revision(w.get_log_revision().wrapping_add(1));
    }
    fn vpn(&self) -> bool {
        self.cfg
            .settings
            .nodes
            .get(self.index)
            .is_some_and(|n| n.via == config::Access::Webvpn)
    }
    fn connecting(&mut self, w: &Desktop) {
        self.disconnected = false;
        self.active_routes = 0;
        w.set_link_state(LinkState::Connecting);
        self.tunnel_delay = None;
        self.log(w, &format!("正在连接{}", self.peers[self.index].label));
    }
    fn connected(&mut self, w: &Desktop) {
        if !w.get_connected() {
            w.set_link_state(LinkState::Connected);
            w.set_status("已连接".into());
            self.log(w, &format!("已连接{}", self.peers[self.index].label));
        }
    }
    fn tunnel_sample(&mut self, w: &Desktop, value: &str) {
        let ms = match value {
            "timeout" => TIMED_OUT,
            s => match s.parse::<f64>() {
                Ok(v) if v.is_finite() && v >= 0. => v.round() as i32,
                _ => return,
            },
        };
        // Hysteresis keeps normal jitter near the warning threshold quiet.
        let old = self.tunnel_delay;
        let state = if ms == TIMED_OUT {
            TIMED_OUT
        } else if ms >= 200 || (old == Some(1) && ms >= 150) {
            1
        } else {
            0
        };
        if old == Some(state) {
            return;
        }
        self.tunnel_delay = Some(state);
        let msg = match state {
            TIMED_OUT => "隧道探测超时".to_owned(),
            1 => format!("隧道延迟偏高（{ms} ms）"),
            _ if old.is_some() => "隧道延迟已恢复".to_owned(),
            _ => return,
        };
        self.log(w, &msg);
    }
    fn failed(&mut self, w: &Desktop) {
        // A failure is not a user preference. Leave last-enabled untouched.
        self.want = false;
        w.set_enabled_now(false);
        w.set_link_state(LinkState::Idle);
        w.set_status("连接失败".into());
    }
    fn start(&mut self, w: &Desktop) -> Result<()> {
        let result = self.try_start(w);
        if result.is_err() && self.task.is_none() {
            self.failed(w);
        }
        result
    }
    fn try_start(&mut self, w: &Desktop) -> Result<()> {
        if self.exit
            || self.signing_out.is_some()
            || self.task.is_some()
            || self.cfg.settings.nodes.is_empty()
        {
            return Ok(());
        }
        // Let a renewal started on a direct node finish writing its ticket.
        if self.vpn() && self.background.is_some() {
            return Ok(());
        }
        w.set_link_state(LinkState::Idle);
        w.set_enabled_now(self.want && self.can_forward);
        w.set_current(self.peers[self.index].clone());
        if self.vpn() && !self.session {
            if !self.ignore_ticket && self.state.join("webvpn.cookie").is_file() {
                w.set_status("验证登录态".into());
                self.launch_refresh()?;
                if w.get_enabled_now() {
                    w.set_link_state(LinkState::Connecting);
                }
            } else {
                self.login(w)?;
            }
            return Ok(());
        }
        w.set_login(false);
        if self.want && !self.can_forward {
            // Keep last-enabled for the next elevated start. No tunnel owns the
            // ticket here, so the GUI's ordinary session timer remains active.
            self.want = false;
            self.log(w, NEED_ADMIN);
        }
        if self.want {
            self.cfg.check_current()?;
            w.set_status("连接中".into());
            let mut cmd = cli()?;
            cmd.arg("-c")
                .arg(&self.cfg.path)
                .arg("--node")
                .arg(&self.cfg.settings.nodes[self.index].name)
                .arg("--exit-on-eof");
            self.task = Some(Task::tunnel(cmd, self.session_log.0.clone())?);
            self.set_monitor_visibility();
            w.set_link_state(LinkState::Connecting);
            self.probe(w, false);
        } else {
            w.set_status("转发已关闭".into());
            if self.probes[self.index].started.is_some()
                && self.peers[self.index].latency == UNMEASURED
            {
                // A probe from the node list may still be in progress.
                self.latency(w, self.index, MEASURING);
            }
            self.probe(w, false);
        }
        Ok(())
    }
    fn login(&mut self, w: &Desktop) -> Result<()> {
        self.session = false;
        self.verify_retry_secs = 0;
        w.set_link_state(LinkState::Idle);
        w.invoke_close_nodes();
        self.probe_pool.cancel(|_| true);
        self.probes.fill(ProbeState::default());
        for i in 0..self.peers.len() {
            self.latency(w, i, UNMEASURED);
        }
        w.set_current(self.peers[self.index].clone());
        w.set_login(true);
        w.set_status("等待登录".into());
        w.set_page(0);
        self.show_method(w)
    }
    fn show_method(&mut self, w: &Desktop) -> Result<()> {
        self.login_account.clear();
        self.login_error = None;
        self.login_prefs.prefill(w);
        // Changing tabs/providers can retire a CLI still writing its result.
        // Render the new selection now, but don't start another writer yet.
        w.set_auth_switching(!self.retiring.is_empty());
        if self.login_prefs.method == Method::Scan {
            w.set_scan_state(ScanState::Loading);
            if !w.get_auth_switching() {
                self.launch_scan(w)?;
            }
        }
        Ok(())
    }
    fn remember_login(&mut self, w: &Desktop, method: Method) {
        if w.get_login()
            && self.login_prefs.select(method, &w.get_account())
            && self.login_prefs.save(&self.state).is_err()
        {
            self.log(w, "无法保存登录偏好");
        }
    }
    fn launch_scan(&mut self, w: &Desktop) -> Result<()> {
        let action = login::scan_command(w.get_scan_provider() as usize).context("未知扫码方式")?;
        self.launch(Mode::Scan, action)
            .inspect_err(|_| w.set_scan_state(ScanState::Ended))
    }
    fn launch_refresh(&mut self) -> Result<()> {
        self.launch(Mode::Refresh, "session-ui")
    }
    fn launch(&mut self, mode: Mode, action: &str) -> Result<()> {
        let mut cmd = cli()?;
        cmd.arg(action);
        self.task = Some(Task::start(cmd, mode)?);
        Ok(())
    }
    fn begin_code(&mut self, account: &str, request: bool) -> Result<()> {
        if let Some(task) = self.task.take() {
            self.retire(task);
        }
        self.login_error = None;
        let mut cmd = cli()?;
        cmd.arg(if request { "login-ui" } else { "login-code-ui" });
        let mut task = Task::start(cmd, Mode::Login)?;
        task.send(account)?;
        self.login_account = account.to_owned();
        self.task = Some(task);
        Ok(())
    }

    fn submit_login(&mut self, w: &Desktop, request: bool) -> Result<()> {
        if (request && !w.get_can_request()) || (!request && !w.get_can_submit()) {
            return Ok(());
        }
        let value = w.get_account();
        let account = value.trim();
        ensure!(
            !account.is_empty() && !account.contains(['\r', '\n']),
            "请填写账号"
        );
        let same = self.login_account == account
            && self.task.as_ref().is_some_and(|t| t.mode == Mode::Login);
        if w.get_secret() {
            ensure!(same, "登录状态已变更，请重新登录");
            let password = w.get_activation_password();
            ensure!(
                !password.is_empty() && !password.contains(['\r', '\n']),
                "请输入统一身份认证密码"
            );
            w.set_activation_password("".into());
            self.task.as_mut().context("登录已结束")?.send(&password)?;
        } else {
            let code = w.get_answer();
            if !request {
                ensure!(
                    !code.trim().is_empty() && !code.contains(['\r', '\n']),
                    "请输入验证码"
                );
            }
            self.remember_login(w, self.login_prefs.method);
            if request || !same {
                self.begin_code(account, request)?;
            }
            if request {
                w.set_answer("".into());
                w.set_code_state(CodeState::Sending);
                w.set_auth_busy(true);
                return Ok(());
            }
            // Keep the read-only code until the result or activation prompt.
            self.task
                .as_mut()
                .context("登录已结束")?
                .send(code.trim())?;
        }
        // Prevent a second click from queuing another code as the password.
        w.set_auth_busy(true);
        Ok(())
    }
    fn stop(&mut self, w: &Desktop) -> Result<()> {
        if let Some(t) = self.task.as_mut() {
            if t.mode == Mode::Tunnel {
                self.stopping = true;
                t.input.take();
                w.set_link_state(if self.want && !self.exit {
                    LinkState::Connecting
                } else {
                    LinkState::Idle
                });
                if self.peers[self.index].latency == MEASURING
                    && self.probes[self.index].started.is_none()
                {
                    self.latency(w, self.index, UNMEASURED);
                }
                w.set_status("断开中".into());
                return Ok(());
            }
            let task = self.task.take().unwrap();
            self.retire(task);
        }
        self.start(w)
    }
    fn probe(&mut self, w: &Desktop, opening: bool) {
        if self.exit
            || self.signing_out.is_some()
            || self.probe_config_stale
            || (!opening && (w.get_login() || !self.visible || w.window().is_minimized()))
        {
            return;
        }
        let mut checked = false;
        let range = if opening {
            0..self.peers.len()
        } else {
            self.index..(self.index + 1).min(self.peers.len())
        };
        for i in range {
            if self.cfg.settings.nodes[i].via == config::Access::Webvpn && !self.session {
                continue;
            }
            let selected = i == self.index;
            let started = Instant::now();
            if !self.probes[i].begin(selected, opening, started) {
                continue;
            }
            if !checked {
                if let Err(err) = self.cfg.check_current() {
                    self.probe_config_stale = true;
                    self.probe_pool.cancel(|_| true);
                    self.probes.fill(ProbeState::default());
                    for j in 0..self.peers.len() {
                        if self.peers[j].latency == MEASURING || j == i {
                            self.latency(w, j, PROBE_FAILED);
                        }
                    }
                    self.log(w, &err.to_string());
                    return;
                }
                checked = true;
            }
            if !selected || self.peers[i].latency < 0 {
                self.latency(w, i, MEASURING);
            }
            self.probe_pool.queue(i, started, selected);
        }
    }
    fn poll_probes(&mut self, w: &Desktop) {
        if self.probe_pool.idle() {
            return;
        }
        let hidden = !self.visible || w.window().is_minimized();
        if hidden || !w.get_expanded() {
            for (i, started) in self.probe_pool.cancel(|i| hidden || i != self.index) {
                if self.probes[i].started == Some(started) {
                    self.probes[i].started = None;
                    if self.peers[i].latency == MEASURING {
                        self.latency(w, i, UNMEASURED);
                    }
                }
            }
        }
        for (i, started, ms) in self.probe_pool.poll(&self.cfg) {
            if self.probes[i].finish(
                started,
                Instant::now(),
                self.cfg.settings.probe_interval_secs,
            ) && (!w.get_login() || self.cfg.settings.nodes[i].via == config::Access::Direct)
            {
                self.latency(w, i, ms);
            }
        }
    }
    fn latency(&mut self, w: &Desktop, i: usize, ms: i32) {
        if self.peers[i].latency == ms {
            return;
        }
        self.peers[i].latency = ms;
        w.get_peers().set_row_data(i, self.peers[i].clone());
        if i == self.index {
            w.set_current(self.peers[i].clone());
        }
    }

    fn set_autostart(
        &mut self,
        enabled: bool,
        apply: impl FnOnce(bool) -> Result<()>,
    ) -> Result<()> {
        // Check for concurrent edits before touching the user's Run key.
        self.cfg.set("ui", "autostart", toml_edit::value(enabled))?;
        if let Err(error) = apply(enabled) {
            self.cfg
                .set(
                    "ui",
                    "autostart",
                    toml_edit::value(self.cfg.settings.ui.autostart),
                )
                .context("开机自启设置失败，配置无法回滚，请检查 client.toml")?;
            return Err(error);
        }
        self.cfg.settings.ui.autostart = enabled;
        Ok(())
    }
    fn flag(&mut self, w: &Desktop, i: usize) -> Result<()> {
        let val = !self.flags[i];
        if i == 0 {
            self.set_autostart(val, platform::autostart)?;
        } else {
            self.cfg.set(
                if i == 2 { "update" } else { "ui" },
                ["autostart", "tray", "enabled", "remember_connection"][i],
                toml_edit::value(val),
            )?;
        }
        self.flags[i] = val;
        w.set_flags(model(self.flags.to_vec()));
        if i == 1 && !val {
            self.show(w);
        }
        if i == 3 && val {
            self.remember(w);
        }
        Ok(())
    }
    fn remember(&mut self, w: &Desktop) {
        if self.flags[3]
            && fs::write(
                self.state.join("last-enabled"),
                if self.want { "1" } else { "0" },
            )
            .is_err()
        {
            self.log(w, "无法保存上次连接状态");
        }
    }
    fn power(&mut self, w: &Desktop, request: impl FnOnce(bool) -> bool) -> Result<()> {
        if !self.can_forward {
            if request(!self.visible) {
                self.quit(w);
            } else {
                self.log(w, NEED_ADMIN);
            }
            return Ok(());
        }
        self.tried_refresh = false;
        self.want = !self.want;
        self.remember(w);
        w.set_enabled_now(self.want);
        self.stop(w)
    }
    fn action(&mut self, w: &Desktop, a: &str, i: usize) -> Result<()> {
        if self.exit || (self.signing_out.is_some() && !matches!(a, "min" | "close")) {
            return Ok(());
        }
        match a {
            "page" => self.sync_chart(w),
            "min" => w.window().set_minimized(true),
            "close" => self.hide(w),
            "power" if !self.exit && !w.get_login() && !self.cfg.settings.nodes.is_empty() => {
                self.power(w, elevation::request_forwarding)?;
            }
            "expand" => self.probe(w, true),
            "node" if !self.exit && i < self.peers.len() => {
                if self.index != i {
                    self.log(
                        w,
                        &format!(
                            "切换节点 {} → {}",
                            self.peers[self.index].label, self.peers[i].label
                        ),
                    );
                    self.tried_refresh = false;
                    self.index = i;
                    if self.cfg.remember(i).is_err() {
                        self.log(w, "无法保存上次使用的节点");
                    }
                    let fresh = self.probes[i].next.is_some_and(|due| Instant::now() < due);
                    if !fresh && self.probes[i].started.is_none() {
                        self.latency(w, i, UNMEASURED);
                    }
                    w.set_current(self.peers[i].clone());
                    if w.get_login() {
                        // A WebVPN login is shared by all WebVPN nodes. Only
                        // leaving that path cancels the pending login.
                        if self.vpn() {
                            return Ok(());
                        }
                        self.remember_login(w, self.login_prefs.method);
                        self.login_account.clear();
                        self.login_prefs.prefill(w);
                        w.set_login(false);
                    }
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
                w.invoke_apply_theme(i == 1 || i == 2 && platform::dark());
                if self.chart_visible {
                    self.stats.draw(w);
                }
            }
            "flag" => self.flag(w, i)?,
            "open-log" => {
                Command::new("notepad.exe")
                    .arg(&self.session_log.0)
                    .spawn()?;
            }
            "copy" => {
                w.set_copied(false);
                let mut child = Command::new("clip.exe")
                    .creation_flags(0x08000000)
                    .stdin(Stdio::piped())
                    .spawn()?;
                let bytes = self
                    .logs
                    .text()
                    .encode_utf16()
                    .flat_map(u16::to_le_bytes)
                    .collect::<Vec<_>>();
                child.stdin.take().unwrap().write_all(&bytes)?;
                ensure!(child.wait()?.success(), "复制失败");
                w.set_copied(true);
            }
            "logout" => {
                self.remember_login(w, self.login_prefs.method);
                w.set_page(0);
                self.sign_out(w, SignOut::Manual)?;
            }
            "tab" | "provider" | "refresh-qr"
                if w.get_login() && w.get_scan_state() != ScanState::Verifying =>
            {
                let next = match a {
                    "tab" if w.get_tab() != i as i32 => Method::from_tab(i)?,
                    "provider"
                        if w.get_tab() == 0
                            && w.get_scan_provider() != i as i32
                            && login::scan_command(i).is_some() =>
                    {
                        w.set_scan_provider(i as i32);
                        Method::Scan
                    }
                    "refresh-qr" if w.get_tab() == 0 => Method::Scan,
                    _ => return Ok(()),
                };
                if let Some(t) = self.task.take() {
                    self.retire(t);
                }
                self.remember_login(w, next);
                self.show_method(w)?;
            }
            "code" | "submit" => self.submit_login(w, a == "code")?,
            _ => {}
        }
        Ok(())
    }
    fn show(&mut self, w: &Desktop) {
        self.visible = true;
        platform::show(w);
        self.sync_chart(w);
    }
    fn set_monitor_visibility(&mut self) {
        if let Some(task) = &mut self.task
            && task.mode == Mode::Tunnel
            && !self.stopping
            && task.input.is_some()
        {
            // A closed pipe will also deliver the worker's exit event.
            let _ = task.send(if self.monitor_active { "1" } else { "0" });
        }
    }
    fn sync_chart(&mut self, w: &Desktop) {
        // Preserve one-second history across tabs without drawing off-screen.
        let active = self.visible && !w.window().is_minimized() && !w.get_login();
        if self.monitor_active != active {
            self.monitor_active = active;
            self.set_monitor_visibility();
        }
        let visible = active && w.get_page() == 0;
        if self.chart_visible != visible {
            self.chart_visible = visible;
            if visible {
                self.stats.draw(w);
            } else {
                self.stats.pause();
            }
        }
    }
    fn hide(&mut self, w: &Desktop) {
        w.invoke_close_nodes();
        self.remember_login(w, self.login_prefs.method);
        if self.flags[1] && self.tray.as_mut().is_some_and(|t| t.update(true, w)) {
            self.visible = false;
            self.sync_chart(w);
            platform::hide();
        } else {
            self.quit(w)
        }
    }
    fn quit(&mut self, w: &Desktop) {
        self.remember_login(w, self.login_prefs.method);
        if !self.cfg.settings.nodes.is_empty() && self.cfg.remember(self.index).is_err() {
            self.log(w, "无法保存上次使用的节点");
        }
        self.exit = true;
        self.probe_pool.cancel(|_| true);
        if let Some(t) = self.background.take() {
            self.retire(t);
        }
        let _ = self.stop(w);
    }
}

// stderr omits the level that is present in the corresponding file log.
fn tunnel_message(line: &str) -> Option<&str> {
    let (stamp, message) = line.split_once(' ')?;
    chrono::DateTime::parse_from_rfc3339(stamp).ok()?;
    Some(message.strip_prefix("INFO ").unwrap_or(message))
}

impl App {
    fn line(&mut self, w: &Desktop, s: &str) -> Result<()> {
        if let Some(rest) = s.strip_prefix("STATS ") {
            if self.stopping
                || self.disconnected
                || !self.task.as_ref().is_some_and(|t| t.mode == Mode::Tunnel)
            {
                return Ok(());
            }
            let v = rest.split_whitespace().collect::<Vec<_>>();
            self.tried_refresh = false;
            self.stats.add(&v);
            if self.chart_visible {
                self.stats.refresh(w);
            } else {
                self.stats.rates(w);
            }
            // The busy stream measures forwarding health, never the node badge.
            if let Some(ms) = v.get(2) {
                self.tunnel_sample(w, ms);
            }
            // A failed RTT measurement alone does not imply a stalled node.
            if w.get_link_state() != LinkState::NoRoutes {
                if v.get(2) == Some(&"timeout") && v.get(5) != Some(&"responding") {
                    w.set_link_state(LinkState::Connecting);
                    w.set_status("正在确认节点响应".into());
                } else {
                    self.connected(w);
                }
            }
        } else if w.get_login() && self.task.as_ref().is_some_and(|t| t.mode == Mode::Scan) {
            let active = w.get_scan_state();
            if let Some(q) = s.strip_prefix("QR ") {
                if active == ScanState::Loading {
                    w.set_qr(stats::qr(q)?);
                    w.set_scan_state(ScanState::Ready);
                }
            } else if let Some(state) = match (active, s) {
                (ScanState::Ready, "SCANNED") => Some(ScanState::Scanned),
                // A fast confirmation can skip the intermediate scanned state.
                // Stale events after expiry must not approve a new challenge.
                (ScanState::Ready | ScanState::Scanned, "SCAN_VERIFYING") => {
                    self.task.as_mut().context("扫码已结束")?.send("VERIFY")?;
                    Some(ScanState::Verifying)
                }
                (ScanState::Ready | ScanState::Scanned, "SCAN_WAITING") => Some(ScanState::Loading),
                _ => None,
            } {
                w.set_qr(Default::default());
                w.set_scan_state(state);
            } else if s.starts_with("Error:") {
                self.login_error = Some(if s.contains("企业微信登录已取消") {
                    "企业微信登录已取消"
                } else if s.contains("微信登录已取消") {
                    "微信登录已取消"
                } else {
                    "扫码登录未完成，请刷新重试"
                });
            }
        } else if matches!(s, "PROMPT CODE" | "PROMPT EXISTING")
            && w.get_code_state() == CodeState::Sending
            && w.get_login()
        {
            // login-code-ui also prompts, but the code is already queued there.
            let existing = s == "PROMPT EXISTING";
            w.set_code_state(if existing {
                CodeState::Resend
            } else {
                CodeState::Sent
            });
            w.set_auth_busy(false);
            self.log(
                w,
                if existing {
                    "上次的验证码仍有效，请直接输入"
                } else {
                    "请输入收到的验证码"
                },
            );
        } else if s == "PROMPT PASSWORD"
            && w.get_login()
            && self.task.as_ref().is_some_and(|t| t.mode == Mode::Login)
        {
            w.set_answer("".into());
            w.set_activation_password("".into());
            w.set_secret(true);
            w.set_auth_busy(false);
        } else if self.task.as_ref().is_some_and(|t| t.mode == Mode::Tunnel)
            && let Some(message) = tunnel_message(s)
        {
            if self.stopping {
                return Ok(());
            }
            if message == "Tunnel ready" {
                self.disconnected = false;
                self.connected(w);
                return Ok(());
            }
            if message.starts_with("No active routes") {
                self.active_routes = 0;
                w.set_link_state(LinkState::NoRoutes);
                w.set_status("无可用转发路由".into());
                self.log(w, "警告：无可用转发路由");
                return Ok(());
            }
            if let Some(n) = message.strip_prefix("Active routes ")
                && let Ok(count) = n.parse::<usize>()
            {
                self.active_routes = count;
                if w.get_link_state() == LinkState::NoRoutes {
                    self.connected(w);
                }
                return Ok(());
            }
            if message.starts_with("Connecting to ") {
                self.connecting(w);
                return Ok(());
            }
            if message == "WebVPN session refreshed" {
                self.refresh = Instant::now();
                self.log(w, "登录态已续期");
                return Ok(());
            }
            if message.starts_with("WebVPN refresh deferred:") {
                self.refresh = Instant::now();
                self.log(w, "暂时无法续期，将重试");
                return Ok(());
            }
            if let Some(retry) = message.strip_prefix("Retry #")
                && let Some((attempt, seconds)) = retry.split_once(" in ")
                && let Ok(attempt) = attempt.parse::<u32>()
                && let Some(seconds) = seconds.strip_suffix('s')
                && let Ok(delay) = seconds.parse::<f64>()
            {
                self.log(w, &format!("{delay:.1} 秒后第 {attempt} 次重试"));
                return Ok(());
            }
            let Some(s) = message.strip_prefix("Disconnected: ") else {
                return Ok(());
            };
            self.disconnected = true;
            self.active_routes = 0;
            w.set_link_state(LinkState::Idle);
            self.stats.disconnected();
            if self.chart_visible {
                self.stats.refresh(w);
            } else {
                self.stats.rates(w);
            }
            w.set_status("重新连接中".into());
            let reason = if s.contains("create Wintun adapter") {
                "无法创建 Wintun 网卡，请检查管理员权限及驱动"
            } else if s.contains("wintun.dll") {
                "无法加载 wintun.dll，请检查程序目录"
            } else if s.contains("WebVPN handshake") {
                "WebVPN 握手失败，请检查登录状态"
            } else if s.contains("node unresponsive") {
                "节点响应超时"
            } else if s.contains("Pong timeout") {
                "WebSocket 心跳超时"
            } else if s.contains("10061") || s.contains("refused") {
                "连接被拒绝"
            } else if s.contains("10054") || s.contains("reset by peer") {
                "连接中断（远端重置）"
            } else if s.contains("timeout") || s.contains("timed out") {
                "连接超时"
            } else {
                "连接中断"
            };
            self.log(w, reason);
        } else if s.starts_with("Error:") {
            if self.task.as_ref().is_some_and(|t| t.mode == Mode::Login) {
                self.login_error = Some(if s.contains("password policy rejected") {
                    "学校的密码策略拒绝了本次激活"
                } else if s.contains("email not bound to a CAS account") {
                    "统一身份认证提示该邮箱未绑定账号，无法发送验证码"
                } else if s.contains("verification request rejected") {
                    "验证码请求失败，请稍后再试"
                } else if s.contains("unexpected password form") {
                    "认证页面异常，已停止提交"
                } else if s.contains("password update") {
                    "凭证激活失败，请检查密码或登录学校认证页面"
                } else if s.contains("WebVPN login failed") {
                    "登录失败（请检查账号和验证码）"
                } else if s.contains("expected email or mobile") {
                    "手机号或邮箱格式错误"
                } else {
                    "登录失败，请检查网络或认证信息"
                });
            } else {
                self.log(w, "操作失败，请检查网络、权限或配置");
            }
        }
        Ok(())
    }
    fn done(&mut self, w: &Desktop, ok: bool) -> Result<()> {
        let t = self.task.take().unwrap();
        t.flows.drain(&self.logs, w);
        if self.exit {
            self.stopping = false;
            return Ok(());
        }
        match t.mode {
            Mode::Tunnel => {
                self.active_routes = 0;
                self.disconnected = true;
                self.stats.disconnected();
                self.stats.rates(w);
                w.set_link_state(LinkState::Idle);
                w.set_status("已断开".into());
                if self.stopping || ok {
                    self.log(w, "转发已断开");
                } else {
                    self.log(w, "转发进程异常退出");
                }
                if self.chart_visible {
                    self.stats.refresh(w)
                }
                if self.stopping {
                    self.stopping = false;
                    self.start(w)?
                } else if !ok && self.vpn() && !self.tried_refresh {
                    self.tried_refresh = true;
                    self.session = false;
                    if let Err(err) = self.launch_refresh() {
                        self.failed(w);
                        return Err(err);
                    }
                } else {
                    self.failed(w);
                    self.log(w, "请检查权限、Wintun 和节点配置")
                }
            }
            Mode::Refresh => {
                if ok && self.session {
                    self.verify_retry_secs = 0;
                    self.refresh = Instant::now();
                    self.log(w, "登录态已续期");
                    if self.task.is_none() && self.vpn() {
                        self.start(w)?
                    }
                } else {
                    self.refresh = Instant::now();
                    if self.vpn() && !self.session {
                        // Only the initial ticket check gates forwarding. A
                        // normal renewal keeps its configured interval.
                        self.verify_retry_secs = (self.verify_retry_secs * 2).clamp(2, 30);
                        self.log(
                            w,
                            &format!("暂时无法验证登录态，{} 秒后重试", self.refresh_interval()),
                        );
                        w.set_link_state(LinkState::Idle);
                        w.set_status("等待网络".into());
                    } else {
                        self.log(w, "暂时无法续期，将重试");
                    }
                }
            }
            Mode::Login | Mode::Scan => {
                self.login_account.clear();
                login::reset_challenge(w);
                if ok {
                    self.session = true;
                    self.ignore_ticket = false;
                    self.tried_refresh = false;
                    self.verify_retry_secs = 0;
                    self.refresh = Instant::now();
                    self.remember_login(w, self.login_prefs.method);
                    w.set_account("".into());
                    w.set_login(false);
                    self.log(w, "登录成功");
                    self.start(w)?;
                } else {
                    let reason = self.login_error.take().unwrap_or("登录未完成，请重试");
                    self.log(w, reason);
                }
            }
        }
        Ok(())
    }
    fn retire(&mut self, task: Task) {
        let _ = task.cancel.send(());
        self.retiring.push(task.rx);
    }
    fn sign_out(&mut self, w: &Desktop, reason: SignOut) -> Result<()> {
        if self.signing_out.is_some() {
            return Ok(());
        }
        self.signing_out = Some(reason);
        self.session = false;
        self.ignore_ticket = true;
        self.verify_retry_secs = 0;
        self.refresh = Instant::now();
        if let Some(t) = self.background.take() {
            self.retire(t);
        }
        self.probe_pool.cancel(|_| true);
        for i in 0..self.peers.len() {
            if self.cfg.settings.nodes[i].via == config::Access::Webvpn
                || self.probes[i].started.is_some()
            {
                self.probes[i] = ProbeState::default();
                self.latency(w, i, UNMEASURED);
            }
        }
        // A direct tunnel never writes the WebVPN ticket. Keep it running.
        if self.vpn() || self.stopping {
            self.stop(w)?;
        }
        Ok(())
    }
    fn finish_retiring(&mut self, w: &Desktop) -> Result<()> {
        self.retiring.retain(|rx| {
            loop {
                match rx.try_recv() {
                    Ok(Msg::Done(_)) | Err(mpsc::TryRecvError::Disconnected) => return false,
                    Ok(Msg::Line(_)) => {}
                    Err(mpsc::TryRecvError::Empty) => return true,
                }
            }
        });
        if !self.retiring.is_empty() || self.stopping {
            return Ok(());
        }
        if w.get_auth_switching() {
            w.set_auth_switching(false);
            if !self.exit
                && self.signing_out.is_none()
                && self.task.is_none()
                && w.get_login()
                && self.login_prefs.method == Method::Scan
            {
                self.launch_scan(w)?;
            }
        }
        if let Some(reason) = self.signing_out.take() {
            // A CLI may have rotated the ticket just before acknowledging
            // shutdown. Only remove it once every writer has stopped.
            let result = fs::remove_file(self.state.join("webvpn.cookie"));
            if let Err(e) = result
                && e.kind() != std::io::ErrorKind::NotFound
            {
                self.log(w, "无法删除登录缓存，本次已停用，请检查状态目录权限");
            } else {
                self.ignore_ticket = false;
                self.log(
                    w,
                    match reason {
                        SignOut::Manual => "已清除登录态",
                        SignOut::Expired => "WebVPN 登录已过期",
                        SignOut::Invalid => "WebVPN 登录缓存无效，请重新登录",
                    },
                );
            }
            if !self.exit && self.vpn() {
                self.login(w)?;
            } else if !self.exit {
                self.start(w)?;
            }
        }
        if self.exit && self.task.is_none() && self.probe_pool.idle() {
            slint::quit_event_loop()?;
        }
        Ok(())
    }

    fn poll(&mut self, w: &Desktop) -> Result<()> {
        self.sync_chart(w);
        match platform::ACTION.swap(0, std::sync::atomic::Ordering::AcqRel) {
            1 => {
                w.set_page(0);
                w.invoke_close_nodes();
                self.show(w);
            }
            2 => self.action(w, "power", 0)?,
            id if id >= platform::NODE_BASE => {
                let index = (id - platform::NODE_BASE) as usize;
                if index < self.peers.len() {
                    w.invoke_close_nodes();
                    self.action(w, "node", index)?;
                }
            }
            i @ 4..=5 => {
                w.set_page(i as i32 - 3);
                self.show(w);
            }
            6 => self.quit(w),
            8 => {
                if let Some(tray) = &self.tray {
                    tray.popup(w, self.want, &self.peers, self.index);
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
        self.poll_probes(w);
        while let Ok(Event::Update(s)) = self.rx.try_recv() {
            self.log(w, &s);
        }
        while let Some(Ok(msg)) = self.task.as_ref().map(|t| t.rx.try_recv()) {
            match msg {
                Msg::Line(s) if s == "VALID" => {
                    self.session = true;
                }
                Msg::Line(s) if matches!(s.as_str(), "EXPIRED" | "INVALID") => {
                    self.sign_out(
                        w,
                        if s == "INVALID" {
                            SignOut::Invalid
                        } else {
                            SignOut::Expired
                        },
                    )?;
                    break;
                }
                Msg::Line(s) => self.line(w, &s)?,
                Msg::Done(ok) => {
                    self.done(w, ok)?;
                    break;
                }
            }
        }
        if let Some(t) = &self.task
            && t.mode == Mode::Tunnel
        {
            t.flows.drain(&self.logs, w);
        }
        while let Some(Ok(msg)) = self.background.as_ref().map(|t| t.rx.try_recv()) {
            match msg {
                Msg::Line(line) if line == "VALID" => {
                    self.session = true;
                    self.verify_retry_secs = 0;
                    self.log(w, "登录态已续期");
                }
                Msg::Line(line) if matches!(line.as_str(), "EXPIRED" | "INVALID") => {
                    self.sign_out(
                        w,
                        if line == "INVALID" {
                            SignOut::Invalid
                        } else {
                            SignOut::Expired
                        },
                    )?;
                    break;
                }
                Msg::Done(ok) => {
                    self.background = None;
                    self.refresh = Instant::now();
                    if !ok {
                        self.log(w, "暂时无法续期，将重试");
                    }
                    if self.vpn() && !self.stopping {
                        self.start(w)?;
                    }
                }
                _ => {}
            }
        }
        self.finish_retiring(w)?;
        if !self.exit && self.last.elapsed().as_secs() >= 1 {
            self.last = Instant::now();
            if !self.stopping {
                self.probe(w, false);
            }
            let dark = if w.get_theme() == 2 {
                platform::dark()
            } else {
                w.get_dark()
            };
            let theme_changed = dark != w.get_dark();
            if theme_changed {
                w.invoke_apply_theme(dark);
            }
            if self.chart_visible {
                if theme_changed {
                    self.stats.draw(w)
                } else if self.stats.since.is_none() && self.stats.moving() {
                    self.stats.refresh(w)
                }
            }
            if let Some(t) = self.tray.as_mut() {
                t.update(self.flags[1], w);
            }
            self.renew_if_due(|| {
                let mut cmd = cli()?;
                cmd.arg("session-ui");
                Task::start(cmd, Mode::Refresh)
            })?;
        }
        Ok(())
    }

    fn refresh_interval(&self) -> u64 {
        let secs = self.cfg.settings.refresh_interval_secs;
        if self.vpn() && !self.session && self.verify_retry_secs != 0 {
            secs.min(self.verify_retry_secs)
        } else {
            secs
        }
    }

    fn smoke_ready(&self, w: &Desktop, wait_for_traffic: bool) -> bool {
        w.get_connected()
            && self.active_routes != 0
            && self.stats.since.is_some()
            && (!wait_for_traffic || std::path::Path::new("smoke-ok").is_file())
    }

    fn renew_if_due(&mut self, start: impl FnOnce() -> Result<Task>) -> Result<()> {
        // A WebVPN tunnel owns its own renewal timer, even during backoff.
        // Otherwise renew cached credentials independently of forwarding.
        if self.exit
            || self.stopping
            || !self.retiring.is_empty()
            || self.ignore_ticket
            || self.signing_out.is_some()
            || self.background.is_some()
            || (self.task.is_some() && self.vpn())
            || self.refresh.elapsed().as_secs() < self.refresh_interval()
            || !self.state.join("webvpn.cookie").is_file()
        {
            return Ok(());
        }
        self.refresh = Instant::now();
        if self.vpn() {
            self.task = Some(start()?);
        } else {
            self.background = Some(start()?);
        }
        Ok(())
    }
}
pub fn run() -> Result<()> {
    let smoke = env::args().any(|a| a == "--smoke");
    let tun = env::args().any(|a| a == "--tun");
    // Only the process that will run the UI may acquire the instance mutex.
    let handoff = !smoke && elevation::forwarding_requested();
    if !smoke && (elevation::relaunch() || !platform::first(handoff)) {
        return Ok(());
    }
    let w = login::desktop()?;
    platform::enable_drag(&w);
    if smoke && !tun {
        return smoke::offline(w);
    }
    let mut app = App::init(&w, smoke).inspect_err(|err| {
        if !smoke {
            platform::startup_error(err);
        }
    })?;
    if handoff && app.can_forward {
        app.want = true;
        app.remember(&w);
    }
    // A power-button handoff continues the same session. It already ran the
    // startup update check, and should connect even if the saved state was off.
    if !smoke && !handoff && updater::start(&app) {
        return Ok(());
    }
    w.show()?;
    if !smoke {
        updater::confirm_startup();
    }

    if let Err(e) = app.start(&w) {
        app.log(&w, &e.to_string());
    }

    let app = Rc::new(RefCell::new(app));
    let a = app.clone();
    let handle = w.as_weak();
    w.on_action(move |key, i| {
        if let Some(w) = handle.upgrade() {
            let mut app = a.borrow_mut();
            if let Err(e) = app.action(&w, &key, i as usize) {
                app.log(&w, &e.to_string());
            }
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
    let wait_for_traffic = smoke && env::args().any(|arg| arg == "--wait-for-traffic");
    let passed = Rc::new(std::cell::Cell::new(false));
    let passed_in_timer = passed.clone();
    let tray_warned = std::cell::Cell::new(false);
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
                    } else if started.elapsed().as_millis() > 2600 && !tray_warned.replace(true) {
                        a.log(&w, "托盘不可用，关闭窗口将退出")
                    }
                }
                if let Err(e) = a.poll(&w) {
                    a.log(&w, &e.to_string());
                }
                if smoke && !a.exit {
                    let ready = a.smoke_ready(&w, wait_for_traffic);
                    if ready || started.elapsed() >= Duration::from_secs(25) {
                        passed_in_timer.set(ready);
                        a.quit(&w);
                    }
                }
            }
        },
    );
    slint::run_event_loop()?;
    if smoke {
        ensure!(
            passed.get(),
            "GUI tunnel missing active routes, stats or expected traffic"
        )
    }
    Ok(())
}

#[cfg(test)]
mod session_tests;

#[cfg(test)]
mod probe_tests {
    use super::*;

    #[test]
    fn only_real_timeouts_are_displayed_as_such() {
        use std::os::windows::process::ExitStatusExt;
        let result = |status, stdout: &str, stderr: &str| {
            probe_result(Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(status),
                stdout: stdout.into(),
                stderr: stderr.into(),
            }))
        };
        assert_eq!(result(0, "fixture RTT 2.9 ms", ""), 3);
        assert_eq!(result(1, "", "deadline has elapsed"), TIMED_OUT);
        assert_eq!(result(1, "", "invalid node"), PROBE_FAILED);
        assert_eq!(result(1, "", "invalid probe_timeout_secs"), PROBE_FAILED);
        assert_eq!(result(1, "", "WebVPN session expired"), PROBE_FAILED);
        assert_eq!(
            result(1, "", "direct probe would use active tunnel"),
            NO_DIRECT_PROBE
        );
        assert_eq!(result(0, "unexpected", ""), PROBE_FAILED);
    }

    #[test]
    fn selected_refreshes_without_opening_and_does_not_overlap() {
        let mut state = ProbeState::default();
        let now = Instant::now();
        assert!(state.begin(true, false, now));
        assert!(!state.begin(true, true, now));
        assert!(state.finish(now, now, 5));
        assert!(!state.begin(true, true, now));
        assert!(state.begin(true, false, now + Duration::from_secs(5)));
    }

    #[test]
    fn old_probe_cannot_finish_a_new_measurement_after_login() {
        let mut state = ProbeState::default();
        let previous = Instant::now();
        let current = previous + Duration::from_secs(1);
        assert!(state.begin(true, false, current));
        assert!(!state.finish(previous, current, 5));
        assert!(!state.begin(true, false, current));
        assert!(state.finish(current, current, 5));
    }

    #[test]
    fn other_nodes_only_probe_on_open_and_ignore_superseded_results() {
        let mut state = ProbeState::default();
        let now = Instant::now();
        assert!(!state.begin(false, false, now));
        assert!(state.begin(false, true, now));
        assert!(!state.begin(true, false, now));
        state.measured(now, 5);
        assert!(!state.finish(now, now, 5));
        assert!(!state.begin(false, false, now + Duration::from_secs(10)));
    }
}

#[test]
fn exit_is_logged_once_when_session_ends() {
    let path = env::temp_dir().join(format!(
        "szut-link-session-{}-{}.log",
        std::process::id(),
        chrono::Local::now().timestamp_micros()
    ));
    {
        let log = SessionLog(path.clone());
        log.append(&chrono::Local::now(), "客户端已启动").unwrap();
        assert!(!fs::read_to_string(&path).unwrap().contains("客户端已退出"));
    }
    let text = fs::read_to_string(&path).unwrap();
    fs::remove_file(&path).unwrap();
    assert_eq!(text.matches("客户端已退出").count(), 1);
    assert!(text.trim_end().ends_with("客户端已退出"));
}
