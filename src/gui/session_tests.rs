use super::*;

// Feed the same child events as the CLI without launching it, using the
// network or touching the user's session. No input pipe is needed here.
fn worker(mode: Mode, messages: impl IntoIterator<Item = Msg>) -> Task {
    let (tx, rx) = mpsc::channel();
    let (cancel, _) = mpsc::channel();
    for message in messages {
        tx.send(message).unwrap();
    }
    Task {
        flows: Default::default(),
        mode,
        input: None,
        rx,
        cancel,
    }
}

fn renewed() -> Task {
    worker(Mode::Refresh, [Msg::Line("VALID".into()), Msg::Done(true)])
}

#[test]
fn renewal_without_elevation_and_during_adapter_backoff() -> Result<()> {
    let dir = env::temp_dir().join(format!(
        "szut-ui-{}-{}",
        std::process::id(),
        chrono::Local::now().timestamp_micros()
    ));
    fs::create_dir(&dir)?;
    let config = dir.join("test.toml");
    fs::write(
        &config,
        r#"refresh_interval_secs = 5
[[nodes]]
name = "fixture"
address = "192.0.2.10"
via = "webvpn"
[[nodes]]
name = "local"
address = "192.0.2.11"
via = "direct"
"#,
    )?;
    let ticket = dir.join("webvpn.cookie");
    fs::write(&ticket, "dummy")?;
    let w = login::desktop()?;
    tray_menu::tests::exercise(&w);
    let mut app = App::with_config(&w, dir.clone(), config.clone())?;
    app.can_forward = false;
    app.flags[1] = false;
    app.prepare_window(true);
    assert!(app.visible && !app.checking_on_start);
    app.flags[1] = true;
    app.prepare_window(false);
    assert!(app.visible && !app.checking_on_start);
    app.prepare_window(true);
    assert!(!app.visible && app.checking_on_start);
    app.task = Some(renewed());
    app.poll(&w)?;
    assert!(!app.visible && !app.checking_on_start);
    assert!(app.session && !w.get_enabled_now() && !w.get_connected());
    assert!(app.task.is_none() && app.background.is_none());
    assert!(app.probes.iter().all(|p| p.started.is_none()));
    assert!(!dir.join("last-enabled").exists());

    let unexpected = || -> Result<Task> { panic!("unexpected overlapping refresh") };
    for _ in 0..3 {
        app.renew_if_due(unexpected)?;
        app.refresh = Instant::now() - Duration::from_secs(6);
        app.renew_if_due(|| Ok(renewed()))?;
        assert!(app.task.as_ref().is_some_and(|t| t.mode == Mode::Refresh));
        app.refresh = Instant::now() - Duration::from_secs(6);
        app.renew_if_due(unexpected)?;
        app.poll(&w)?;
        assert!(app.session && app.task.is_none() && !w.get_enabled_now());
    }
    assert_eq!(app.logs.text().matches("登录态已续期").count(), 4);
    assert_eq!(app.logs.text().matches(NEED_ADMIN).count(), 1);

    // A transient failure leaves the ticket intact and does not start a tunnel.
    app.refresh = Instant::now() - Duration::from_secs(6);
    app.renew_if_due(|| Ok(worker(Mode::Refresh, [Msg::Done(false)])))?;
    app.poll(&w)?;
    assert!(app.session && app.task.is_none() && ticket.exists());
    assert!(app.logs.text().contains("暂时无法续期"));
    app.refresh = Instant::now() - Duration::from_secs(6);
    app.renew_if_due(|| Ok(renewed()))?;
    app.poll(&w)?;
    assert_eq!(app.logs.text().matches("登录态已续期").count(), 5);

    // The tunnel owns renewal while retrying an actual adapter error.
    app.can_forward = true;
    app.want = true;
    app.probes[0] = ProbeState::default();
    app.flags[3] = false;
    w.set_enabled_now(true);
    app.task = Some(worker(Mode::Tunnel, []));
    app.refresh = Instant::now() - Duration::from_secs(6);
    app.renew_if_due(unexpected)?;
    app.line(&w, "2026-12-19T22:35:05.100+08:00 Connecting to fixture")?;
    assert_eq!(w.get_current().latency, UNMEASURED);
    // The node badge is fed by a separate handshake, never by STATS.
    app.probes[0].measured(Instant::now(), 5);
    app.latency(&w, 0, 9);
    assert_eq!(w.get_link_state(), LinkState::Connecting);
    assert!(!w.get_connected());
    app.line(&w, "2026-12-19T22:35:05.300+08:00 Tunnel ready")?;
    assert!(w.get_connected());
    let ready = app.stats.since.unwrap();
    assert!(!app.stats.sampled);
    // Even without reports, normal GUI polls must show every elapsed second.
    let mut seconds = Vec::new();
    for i in 0..=18 {
        app.stats.tick(&w, ready + Duration::from_millis(180 * i));
        seconds.push(w.get_metrics().row_data(0).unwrap().to_string());
    }
    seconds.dedup();
    assert_eq!(seconds, ["00:00:00", "00:00:01", "00:00:02", "00:00:03"]);
    app.line(&w, "STATS 42 84 9.1 42 84")?;
    assert_eq!(app.stats.since, Some(ready));
    assert!(app.stats.sampled);
    assert_eq!(app.logs.text().matches("已连接fixture").count(), 1);
    let flow_path = dir.join("gui.log");
    let flows = &app.task.as_ref().unwrap().flows;
    flows.receive(&flow_path,"2026-12-19 22:35:05  TCP 建立 192.0.2.10:22\t2026-12-19 22:35:06  UDP 连接失败 192.0.2.11:53");
    flows.drain(&app.logs, &w);
    assert!(
        app.logs
            .text()
            .ends_with("22:35:05  TCP 建立 192.0.2.10:22\n22:35:06  UDP 连接失败 192.0.2.11:53")
    );
    assert!(
        fs::read_to_string(flow_path)?
            .contains("22:35:05  TCP 建立 192.0.2.10:22\n2026-12-19 22:35:06  UDP 连接失败")
    );
    assert_eq!(w.get_current().latency, 9);

    // A manual stop must not erase the RTT or immediately start another probe.
    let deadline = app.probes[0].next;
    assert!(deadline.is_some());
    app.power(&w, |_| panic!("already elevated"))?;
    assert_eq!(w.get_link_state(), LinkState::Idle);
    assert_eq!(w.get_current().latency, 9);
    app.done(&w, true)?;
    assert_eq!(w.get_current().latency, 9);
    assert_eq!(app.probes[0].next, deadline);
    assert!(app.probes[0].started.is_none());
    // Simulate a fresh tunnel from the same node, without launching the CLI.
    app.want = true;
    w.set_enabled_now(true);
    app.task = Some(worker(Mode::Tunnel, []));
    app.connecting(&w);
    app.line(&w, "2026-12-19T22:35:05.400+08:00 Connecting to fixture")?;
    assert_eq!(w.get_link_state(), LinkState::Connecting);
    assert_eq!(w.get_current().latency, 9);
    assert_eq!(app.probes[0].next, deadline);
    app.line(&w, "STATS 42 84 6.4 42 84")?;
    app.visible = true;
    w.set_login(false);
    w.set_page(0);
    app.sync_chart(&w);
    assert!(app.chart_visible && app.monitor_active);
    // Queue a due measurement without launching a real CLI process.
    app.probes[0].next = None;
    app.probe(&w, false);
    assert!(app.probes[0].started.is_some());
    w.set_page(2);
    app.action(&w, "page", 2)?;
    assert!(!app.chart_visible && app.monitor_active);
    assert!(app.probe_pool.idle() && app.probes[0].started.is_none());
    app.probe(&w, false);
    assert!(app.probe_pool.idle());
    w.set_page(1);
    app.action(&w, "page", 1)?;
    app.probe(&w, false);
    assert!(app.probe_pool.idle());
    app.line(&w, "STATS 50 100 6.4 50 100")?;
    app.stats.since = Some(Instant::now() - Duration::from_secs(73));
    w.set_page(0);
    app.action(&w, "page", 0)?;
    assert!(app.chart_visible);
    assert_eq!(w.get_metrics().row_data(0).unwrap(), "00:01:13");
    assert!(app.probes[0].started.is_some());
    app.visible = false;
    app.sync_chart(&w);
    assert!(!app.chart_visible && !app.monitor_active);
    app.probe(&w, false);
    assert!(app.probe_pool.idle() && app.probes[0].started.is_none());
    assert!(w.get_connected());
    app.line(&w, "STATS 0 10000000 1961 0 10000000 responding")?;
    app.line(&w, "STATS 0 10000000 1961 0 10000000 responding")?;
    assert_eq!(app.logs.text().matches("1961 ms").count(), 1);
    assert_eq!(w.get_current().latency, 9);
    app.line(&w, "STATS 0 0 timeout 0 0")?;
    assert_eq!(w.get_current().latency, 9);
    assert!(!w.get_connected());
    app.line(&w, "STATS 0 128 timeout 0 128 responding")?;
    assert!(w.get_connected());
    app.line(&w, "2026-12-19T22:35:05.600+08:00 No active routes")?;
    app.line(&w, "STATS 0 0 4 0 0 responding")?;
    assert_eq!(w.get_link_state(), LinkState::NoRoutes);
    assert!(!app.smoke_ready(&w, false));
    app.line(&w, "2026-12-19T22:35:05.700+08:00 Active routes 1")?;
    assert!(w.get_connected());
    assert!(app.smoke_ready(&w, false));
    for message in [
        "No active routes",
        "Disconnected: node unresponsive",
        "Disconnected: create Wintun adapter (administrator required): Failed to create adapter",
        "Retry #1 in 1.0s",
        "WebVPN refresh deferred: redacted-error",
        "INFO WebVPN session refreshed",
    ] {
        app.line(&w, &format!("2026-12-19T22:35:06.100+08:00 {message}"))?;
    }
    assert_eq!(w.get_current().latency, 9);
    assert_eq!(w.get_link_state(), LinkState::Idle);
    app.line(&w, "STATS 123 456 1 123 456 responding")?;
    assert!(!w.get_connected() && app.stats.since.is_none());
    assert_eq!(w.get_current().latency, 9);
    let logs = app.logs.text();
    assert!(logs.contains("无可用转发路由") && logs.contains("节点响应超时"));
    assert!(logs.contains("无法创建 Wintun") && logs.contains("第 1 次重试"));
    assert!(!logs.contains("redacted-error"));
    assert_eq!(logs.matches("登录态已续期").count(), 6);
    assert!(app.refresh.elapsed() < Duration::from_secs(5));
    assert!(app.session && !w.get_connected());
    app.stopping = true;
    app.cfg.settings.nodes[0].via = config::Access::Direct;
    app.refresh = Instant::now() - Duration::from_secs(6);
    app.renew_if_due(unexpected)?;
    app.stopping = false;
    app.renew_if_due(|| Ok(renewed()))?;
    assert!(app.background.is_some());
    app.poll(&w)?;
    assert!(app.background.is_none());
    assert_eq!(app.logs.text().matches("登录态已续期").count(), 7);
    // Only a confirmed expiry should return to the login screen.
    app.task = None;
    app.can_forward = false;
    app.want = false;
    app.cfg.settings.nodes[0].via = config::Access::Webvpn;
    app.login_prefs.method = Method::Email;
    app.cfg.settings.refresh_interval_secs = 600;
    app.refresh = Instant::now() - Duration::from_secs(590);
    app.renew_if_due(unexpected)?;
    app.refresh = Instant::now() - Duration::from_secs(601);
    app.renew_if_due(|| Ok(worker(Mode::Refresh, [Msg::Line("EXPIRED".into())])))?;
    let previous = app.logs.text();
    let mut requested = false;
    app.power(&w, |hidden| {
        assert!(hidden);
        requested = true;
        false
    })?;
    assert!(requested && !app.exit && !app.want);
    assert!(app.logs.text().starts_with(&previous) && app.logs.text().ends_with(NEED_ADMIN));
    assert!(app.task.as_ref().is_some_and(|t| t.mode == Mode::Refresh));
    app.poll(&w)?;
    assert!(w.get_login() && !app.session && !ticket.exists());
    app.task = Some(worker(
        Mode::Login,
        [
            Msg::Line("Error: email not bound to a CAS account".into()),
            Msg::Done(false),
        ],
    ));
    app.poll(&w)?;
    assert!(app.logs.text().contains("邮箱未绑定账号"));
    assert!(w.get_login() && !w.get_auth_busy() && app.task.is_none());
    app.refresh = Instant::now() - Duration::from_secs(601);
    app.renew_if_due(unexpected)?;

    // An already open login should survive a redundant click, including
    // pending code requests and activation. Direct submission queues its own
    // code before the CLI asks, so PROMPT CODE cannot re-enable this form.
    app.task = Some(worker(Mode::Login, []));
    w.set_answer("123456".into());
    w.set_auth_busy(true);
    app.action(&w, "tab", Method::Email as usize)?;
    assert!(w.get_answer() == "123456" && app.task.is_some());
    app.line(&w, "PROMPT CODE")?;
    assert!(w.get_auth_busy() && w.get_answer() == "123456" && !w.get_can_submit());
    app.done(&w, false)?;
    assert!(!w.get_auth_busy() && w.get_answer().is_empty());
    app.task = Some(worker(Mode::Login, []));
    w.set_auth_busy(true);
    w.set_code_state(CodeState::Sending);
    app.submit_login(&w, true)?;
    app.line(&w, "PROMPT CODE")?;
    assert!(!w.get_auth_busy() && w.get_code_state() == CodeState::Sent);
    assert!(!w.get_can_request());
    w.set_code_state(CodeState::Sending);
    app.line(&w, "PROMPT EXISTING")?;
    assert_eq!(w.get_code_state(), CodeState::Resend);
    w.set_answer("123456".into());
    w.set_auth_busy(true);
    app.line(&w, "PROMPT PASSWORD")?;
    assert!(w.get_secret() && w.get_answer().is_empty() && !w.get_auth_busy());
    w.set_activation_password("fixture".into());

    // Simulate readonly state with directories at the target paths. A switch
    // must cancel the pending login and clear inputs even if saving fails.
    fs::create_dir(dir.join("last-node"))?;
    fs::create_dir(dir.join("last-enabled"))?;
    app.flags[3] = true;
    let (cancel, stopped) = mpsc::channel();
    app.task.as_mut().unwrap().cancel = cancel;
    platform::ACTION.store(
        platform::NODE_BASE + 1,
        std::sync::atomic::Ordering::Release,
    );
    app.poll(&w)?;
    assert!(stopped.try_recv().is_ok());
    assert_eq!(app.index, 1);
    assert!(!w.get_login() && !w.get_secret() && w.get_activation_password().is_empty());
    assert!(app.task.is_none() && !app.want && w.get_current().label == "local");
    app.can_forward = true;
    app.want = true;
    app.task = Some(worker(Mode::Tunnel, []));
    app.power(&w, |_| panic!("already elevated"))?;
    assert!(app.stopping && !app.want && !w.get_enabled_now());
    app.done(&w, true)?;
    assert!(!app.stopping && app.task.is_none());
    assert!(app.logs.text().contains("无法保存上次使用的节点"));
    assert!(app.logs.text().contains("无法保存上次连接状态"));
    fs::remove_dir(dir.join("last-node"))?;
    fs::remove_dir(dir.join("last-enabled"))?;
    app.can_forward = false;
    app.action(&w, "node", 0)?;
    assert!(w.get_login() && app.index == 0);

    // A transient failure at startup must not wait ten minutes for a retry.
    w.set_login(false);
    app.prepare_window(true);
    fs::write(&ticket, "fixture")?;
    for delay in [2, 4, 8, 16, 30, 30] {
        app.task = Some(worker(Mode::Refresh, [Msg::Done(false)]));
        app.poll(&w)?;
        assert_eq!(app.refresh_interval(), delay);
        assert!(!app.visible && app.checking_on_start);
        assert!(ticket.exists() && !w.get_login());
    }
    app.refresh = Instant::now() - Duration::from_secs(31);
    app.renew_if_due(|| Ok(renewed()))?;
    app.poll(&w)?;
    assert!(app.session && !w.get_login());
    assert!(!app.visible && !app.checking_on_start);
    assert_eq!(app.refresh_interval(), 600);
    for reply in ["EXPIRED", "INVALID", ""] {
        app.session = false;
        w.set_login(false);
        app.prepare_window(true);
        if reply.is_empty() {
            assert!(!ticket.exists());
            app.start(&w)?;
        } else {
            fs::write(&ticket, "fixture")?;
            app.task = Some(worker(Mode::Refresh, [Msg::Line(reply.into())]));
            app.poll(&w)?;
        }
        assert!(app.visible && w.window().is_visible() && !app.checking_on_start);
        assert!(!app.session && w.get_login() && !ticket.exists());
        w.hide()?;
    }
    assert!(app.logs.text().contains("登录缓存无效"));
    logout_cases(&mut app, &w, &ticket)?;

    switch_scan_cases(&mut app, &w)?;
    let verify = dir.join("scan-reply");
    // On Windows ChildStdin writes at offset zero. Append mode gives a
    // temporary file the same sequential semantics as the real pipe.
    let reply = fs::OpenOptions::new()
        .append(true)
        .create_new(true)
        .open(&verify)?;
    let (scan_tx, scan_rx) = mpsc::channel();
    let mut scan = worker(Mode::Scan, []);
    scan.rx = scan_rx;
    scan.input = Some(std::os::windows::io::OwnedHandle::from(reply).into());
    app.task = Some(scan);
    w.set_scan_state(ScanState::Loading);
    let image = format!("QR {}", smoke::qr_fixture());
    scan_tx.send(Msg::Line(image.clone()))?;
    app.poll(&w)?;
    assert_eq!(w.get_scan_state(), ScanState::Ready);
    assert_eq!(w.get_qr().size().width, 29);
    scan_tx.send(Msg::Line("SCANNED".into()))?;
    scan_tx.send(Msg::Line("SCANNED".into()))?;
    scan_tx.send(Msg::Line(image.clone()))?;
    app.poll(&w)?;
    assert_eq!(w.get_scan_state(), ScanState::Scanned);
    assert!(w.get_login() && !app.session && w.get_qr().size().width == 0);
    for line in ["SCAN_WAITING", "SCANNED", "SCAN_VERIFYING"] {
        scan_tx.send(Msg::Line(line.into()))?;
    }
    app.poll(&w)?;
    assert_eq!(w.get_scan_state(), ScanState::Loading);
    assert_eq!(fs::metadata(&verify)?.len(), 0);
    scan_tx.send(Msg::Line(image.clone()))?;
    for line in ["SCAN_VERIFYING", "SCANNED", "SCAN_WAITING", &image] {
        scan_tx.send(Msg::Line(line.into()))?;
    }
    app.poll(&w)?;
    assert_eq!(w.get_scan_state(), ScanState::Verifying);
    app.line(&w, "SCAN_VERIFYING")?;
    app.action(&w, "tab", 2)?;
    app.action(&w, "provider", 1)?;
    app.action(&w, "refresh-qr", 0)?;
    assert_eq!(w.get_tab(), 0);
    assert_eq!(w.get_scan_provider(), 0);
    assert!(app.task.is_some() && app.retiring.is_empty());
    assert!(w.get_login() && !app.session);
    scan_tx.send(Msg::Done(false))?;
    app.poll(&w)?;
    assert_eq!(fs::read_to_string(&verify)?, "VERIFY\n");
    fs::remove_file(verify)?;
    assert_eq!(w.get_scan_state(), ScanState::Ended);
    assert_eq!(w.get_qr().size().width, 0);

    // All registry operations are stubbed. Conflicting edits must prevent
    // registry writes and a failed registry operation must restore the config.
    assert!(
        app.set_autostart(true, |_| anyhow::bail!("fixture"))
            .is_err()
    );
    let saved: szut_link::config::client::Config = toml::from_str(&fs::read_to_string(&config)?)?;
    assert!(!saved.ui.autostart);
    fs::write(&config, "nodes=[]")?;
    assert!(
        app.set_autostart(true, |_| panic!("concurrent edit"))
            .is_err()
    );
    // A dead tunnel leaves the button in the off state. One click should
    // attempt a new launch, which must detect the external file edit first.
    w.set_login(false);
    app.can_forward = true;
    app.cfg.settings.nodes[0].via = config::Access::Direct;
    app.want = true;
    w.set_enabled_now(true);
    app.task = Some(worker(Mode::Tunnel, [Msg::Done(false)]));
    app.poll(&w)?;
    assert!(!app.want && !w.get_enabled_now() && !w.get_connected());
    assert!(
        app.power(&w, |_| panic!("already elevated"))
            .unwrap_err()
            .to_string()
            .contains("配置已更改")
    );
    assert!(app.task.is_none() && !app.want && !w.get_enabled_now());
    fs::remove_file(dir.join("last-enabled"))?;
    app.can_forward = false;
    app.visible = true;
    app.power(&w, |hidden| {
        assert!(!hidden);
        true
    })?;
    assert!(app.exit);
    drop(app);
    for file in [
        config,
        dir.join("gui.log"),
        dir.join("last-node"),
        dir.join("login.dat"),
    ] {
        fs::remove_file(file)?;
    }
    fs::remove_dir(dir)?;
    Ok(())
}

fn switch_scan_cases(app: &mut App, w: &Desktop) -> Result<()> {
    app.login_prefs.method = Method::Scan;
    app.login_prefs.prefill(w);
    assert_eq!(w.get_scan_provider(), 1);
    assert_eq!(app.login_prefs.scan_command(), "wechat-ui");

    let (tx, rx) = mpsc::channel();
    let (cancel, stopped) = mpsc::channel();
    let mut scan = worker(Mode::Scan, []);
    scan.rx = rx;
    scan.cancel = cancel;
    app.task = Some(scan);
    w.set_scan_state(ScanState::Ready);
    app.action(w, "provider", 1)?;
    app.action(w, "provider", usize::MAX)?;
    assert!(app.task.is_some() && app.retiring.is_empty());
    app.action(w, "provider", 0)?;
    assert!(stopped.try_recv().is_ok());
    assert!(w.get_auth_switching() && app.task.is_none());
    assert_eq!(w.get_scan_provider(), 0);
    assert_eq!(LoginPrefs::load(&app.state)?.scan_command(), "wecom-ui");
    tx.send(Msg::Line(format!("QR {}", smoke::qr_fixture())))?;
    tx.send(Msg::Line("SCANNED".into()))?;
    tx.send(Msg::Line("SCAN_VERIFYING".into()))?;
    app.poll(w)?;
    assert_eq!(w.get_scan_state(), ScanState::Loading);
    assert_eq!(w.get_qr().size().width, 0);
    app.action(w, "refresh-qr", 0)?;
    assert_eq!(w.get_scan_provider(), 0);
    app.action(w, "provider", 1)?;
    assert_eq!(LoginPrefs::load(&app.state)?.scan_command(), "wechat-ui");
    app.action(w, "provider", 0)?;
    assert!(app.task.is_none() && app.retiring.len() == 1);
    app.action(w, "tab", 2)?;
    w.set_account("test@example.invalid".into());
    assert!(!w.get_can_request());
    tx.send(Msg::Done(true))?;
    app.poll(w)?;
    assert!(!app.session && app.task.is_none() && app.retiring.is_empty());
    assert!(w.get_login() && w.get_can_request());
    app.login_prefs = LoginPrefs::load(&app.state)?;
    assert!(app.login_prefs.method == Method::Email);
    w.set_scan_provider(1);
    app.login_prefs.method = Method::Scan;
    app.login_prefs.prefill(w);
    assert_eq!(w.get_scan_provider(), 0);
    Ok(())
}

fn logout_cases(app: &mut App, w: &Desktop, ticket: &std::path::Path) -> Result<()> {
    for explicit in [true, false] {
        fs::write(ticket, "old")?;
        app.session = true;
        w.set_login(false);
        let mut messages = vec![Msg::Done(false)];
        if !explicit {
            messages.insert(0, Msg::Line("EXPIRED".into()));
        }
        app.task = Some(worker(Mode::Tunnel, messages));
        if explicit {
            app.action(w, "logout", 0)?;
        } else {
            app.poll(w)?;
        }
        assert!(app.stopping && ticket.exists() && !app.session);
        // Simulate the old CLI finishing a rotation after it received EOF.
        fs::write(ticket, "late rotation")?;
        app.poll(w)?;
        assert!(w.get_login() && !ticket.exists() && app.task.is_none());
    }

    // A directory at the cache path makes deletion fail on all platforms.
    fs::create_dir(ticket)?;
    w.set_login(false);
    app.action(w, "logout", 0)?;
    app.poll(w)?;
    assert!(app.ignore_ticket && app.logs.text().contains("无法删除登录缓存"));
    fs::remove_dir(ticket)?;
    fs::write(ticket, "old")?;
    app.start(w)?;
    assert!(w.get_login() && !app.session && app.task.is_none());
    fs::remove_file(ticket)?;

    // A direct connection should continue while a background refresh exits.
    w.set_login(false);
    app.cfg.settings.nodes[0].via = config::Access::Direct;
    app.task = Some(worker(Mode::Tunnel, []));
    let (tx, rx) = mpsc::channel();
    let mut background = worker(Mode::Refresh, []);
    background.rx = rx;
    app.background = Some(background);
    fs::write(ticket, "old")?;
    app.action(w, "logout", 0)?;
    app.poll(w)?;
    assert!(ticket.exists() && app.signing_out.is_some());
    tx.send(Msg::Done(false))?;
    app.poll(w)?;
    assert!(!ticket.exists() && app.signing_out.is_none());
    assert!(app.task.is_some() && !app.stopping && !w.get_login());
    app.task = None;
    app.cfg.settings.nodes[0].via = config::Access::Webvpn;
    w.set_login(true);
    Ok(())
}
