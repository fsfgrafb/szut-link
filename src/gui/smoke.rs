//! Offline UI checks. Only entered by --smoke without --tun.
use super::*;

pub(super) fn offline(w: Desktop) -> Result<()> {
    w.show()?;
    // Smoke runs before winit enters its event loop. Apply the test DPI
    // here so snapshots and pointer checks use the requested scale.
    if let Some(scale_factor) = env::var("SLINT_SCALE_FACTOR")
        .ok()
        .and_then(|s| s.parse::<f32>().ok())
        .filter(|factor| (0.5..=4.).contains(factor))
    {
        let window = w.window();
        let logical = window.size().to_logical(window.scale_factor());
        window.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor });
        let size = slint::PhysicalSize::new(
            (logical.width * scale_factor).round() as u32,
            (logical.height * scale_factor).round() as u32,
        );
        window.set_size(size);
        ensure!(
            window.size() == size,
            "测试窗口缩放失败，预期 {size:?}，实际 {:?}",
            window.size()
        );
    }
    let mut stats = Stats::default();
    stats.add(&["25", "43", "5", "2", "30", "45"]);
    stats.draw(&w);
    w.set_flags(model(vec![false, true, true, true]));
    // Exercise pointer routing, including the first click after leaving the title.
    use slint::platform::{PointerEventButton, WindowEvent};
    let seen = Rc::new(RefCell::new(Vec::new()));
    let actions = seen.clone();
    w.on_action(move |name, i| actions.borrow_mut().push((name.to_string(), i)));
    let click = |x, y| {
        let position = slint::LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        w.window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        w.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        w.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
    };
    let _ = w.window().take_snapshot()?;
    click(80., 26.);
    let nav_y = w
        .window()
        .size()
        .to_logical(w.window().scale_factor())
        .height
        - 30.;
    click(210., 212.);
    click(210., nav_y);
    ensure!(w.get_page() == 1, "日志页点击失败");
    if let Some(folder) = env::var_os("SZUT_SMOKE_PREVIEW") {
        let preview = RecentLogs::bind(&w);
        for (time, message) in [
            ("21:04:14", "客户端已启动"),
            ("21:06:55", "登录成功"),
            ("21:06:56", "转发已连接"),
            ("21:07:02", "连接中断，正在重试"),
            ("21:07:02", "无法创建 Wintun 网卡，请检查管理员权限及驱动"),
            ("21:07:03", "第 1 次重试将在 1.0 秒后进行"),
            ("21:07:03", "第 2 次重试将在 2.1 秒后进行"),
            ("21:07:06", "转发已连接"),
            ("21:17:06", "登录态已续期"),
            ("21:24:16", "转发已断开"),
        ] {
            preview.push(time, message);
        }
        for (dark, name) in [(true, "logs-dark"), (false, "logs-light")] {
            w.invoke_apply_theme(dark);
            let pixels = w.window().take_snapshot()?;
            let path = PathBuf::from(&folder).join(format!(
                "{name}-{}-{}.rgba",
                pixels.width(),
                pixels.height()
            ));
            fs::write(path, pixels.as_bytes())?;
        }
    }
    let recent = RecentLogs::bind(&w);
    for i in 0..1005 {
        recent.push("12:00:00", &format!("测试 {i}"));
    }
    let text = recent.text();
    ensure!(
        text.lines()
            .eq((5..1005).map(|i| format!("12:00:00  测试 {i}"))),
        "日志顺序或条数错误"
    );
    let _ = w.window().take_snapshot()?;
    click(282., 72.);
    click(358., 72.);
    click(345., nav_y);
    ensure!(w.get_page() == 2, "设置页点击失败");
    let _ = w.window().take_snapshot()?;
    click(275., 87.);
    for i in 0..4 {
        let y = 153.0 + 66.0 * i as f32;
        let count = seen.borrow().len();
        click(60., y);
        click(210., y);
        click(335., y);
        ensure!(seen.borrow().len() == count, "点击设置行背景触发了开关 {i}");
        click(360., y);
    }
    let before = seen.borrow().len();
    click(60., 416.);
    ensure!(seen.borrow().len() == before, "退出登录按钮越界");
    click(210., 416.);
    click(75., nav_y);
    ensure!(w.get_page() == 0, "首页点击失败");
    let expected = [
        ("power", 0),
        ("copy", 0),
        ("open-log", 0),
        ("theme", 0),
        ("flag", 0),
        ("flag", 1),
        ("flag", 2),
        ("flag", 3),
        ("logout", 0),
    ];
    ensure!(
        seen.borrow()
            .iter()
            .map(|(a, i)| (a.as_str(), *i))
            .eq(expected),
        "点击事件异常：{:?}",
        seen.borrow()
    );
    if let Some(folder) = env::var_os("SZUT_SMOKE_PREVIEW") {
        w.set_page(0);
        w.invoke_apply_theme(true);
        w.set_current(Peer {
            label: "主节点".into(),
            latency: 4,
        });
        w.set_enabled_now(true);
        w.set_link_state(LinkState::Connected);
        stats.preview(&w);
        let pixels = w.window().take_snapshot()?;
        fs::write(
            PathBuf::from(&folder).join(format!(
                "chart-{}-{}.rgba",
                pixels.width(),
                pixels.height()
            )),
            pixels.as_bytes(),
        )?;
        w.set_page(2);
        for (theme, name) in [(0, "light"), (1, "dark")] {
            w.set_theme(theme);
            w.invoke_apply_theme(theme == 1);
            let pixels = w.window().take_snapshot()?;
            let path = PathBuf::from(&folder).join(format!(
                "{name}-{}-{}.rgba",
                pixels.width(),
                pixels.height()
            ));
            fs::write(path, pixels.as_bytes())?;
        }
    }
    for page in [0, 1, 2] {
        w.set_page(page);
        w.invoke_apply_theme(page == 2);
        let _ = w.window().take_snapshot()?;
    }
    w.set_page(0);
    let snapshot = |name: &str| -> Result<_> {
        let pixels = w.window().take_snapshot()?;
        if let Some(folder) = env::var_os("SZUT_SMOKE_PREVIEW") {
            let path = PathBuf::from(folder).join(format!(
                "{name}-{}-{}.rgba",
                pixels.width(),
                pixels.height()
            ));
            fs::write(path, pixels.as_bytes())?;
        }
        Ok(pixels)
    };
    // The picker floats above the power switch. An outside click dismisses
    // the popup without toggling the switch underneath it.
    let primary = Peer {
        label: "主节点".into(),
        latency: 4,
    };
    w.set_current(primary.clone());
    w.set_enabled_now(false);
    w.set_link_state(LinkState::Idle);
    let idle = snapshot("power-idle")?;
    w.set_enabled_now(true);
    w.set_link_state(LinkState::Connecting);
    let starting = snapshot("power-connecting")?;
    thread::sleep(Duration::from_millis(170));
    slint::platform::update_timers_and_animations();
    let spinning = snapshot("power-next")?;
    ensure!(
        idle.as_bytes() != starting.as_bytes() && starting.as_bytes() != spinning.as_bytes(),
        "连接动画未更新"
    );
    let before = seen.borrow().len();
    click(210., 212.);
    ensure!(
        seen.borrow().len() == before + 1 && seen.borrow().last() == Some(&("power".into(), 0)),
        "连接中无法取消"
    );
    w.set_link_state(LinkState::Connected);
    let ready = snapshot("power-ready")?;
    ensure!(
        spinning.as_bytes() != ready.as_bytes(),
        "连接完成后按钮未变化"
    );
    let mut pending = primary.clone();
    pending.latency = UNMEASURED;
    w.set_current(pending.clone());
    let hidden = snapshot("latency-hidden")?;
    pending.latency = MEASURING;
    w.set_current(pending);
    let measuring = snapshot("latency-pending")?;
    thread::sleep(Duration::from_millis(160));
    slint::platform::update_timers_and_animations();
    let next = snapshot("latency-next")?;
    ensure!(
        hidden.as_bytes() != measuring.as_bytes() && measuring.as_bytes() != next.as_bytes(),
        "节点测速动画未更新"
    );
    w.set_current(primary.clone());
    w.set_peers(model(vec![primary]));
    let closed = snapshot("picker-closed")?;
    click(210., 90.);
    ensure!(w.get_expanded(), "节点下拉框未弹出");
    let open = snapshot("picker-one")?;
    // A single row covers only the top of the switch. Its center and lower
    // half must stay in place while the popup is showing.
    let width = open.width() as usize;
    let band = |y: usize| width * (open.height() as usize * y / 570);
    ensure!(
        open.as_slice()[band(205)..band(275)] == closed.as_slice()[band(205)..band(275)],
        "节点列表改变了开关位置或可见性"
    );
    let before = seen.borrow().len();
    click(210., 234.);
    ensure!(
        !w.get_expanded() && seen.borrow().len() == before,
        "点击外部未关闭下拉框或误触开关"
    );
    click(210., 234.);
    ensure!(
        seen.borrow().last() == Some(&("power".into(), 0)),
        "关闭下拉框后开关无响应"
    );
    w.set_peers(model(
        (0..5)
            .map(|i| Peer {
                label: format!("节点 {}", i + 1).into(),
                latency: 4 + i * 10,
            })
            .collect(),
    ));
    w.set_current(Peer {
        label: "节点 2".into(),
        latency: 14,
    });
    click(210., 90.);
    let _ = snapshot("nodes")?;
    click(210., 272.);
    ensure!(
        !w.get_expanded() && seen.borrow().last() == Some(&("node".into(), 3)),
        "第四个节点点击后列表展开状态为 {}，最后一次操作为 {:?}",
        w.get_expanded(),
        seen.borrow().last()
    );
    click(210., 90.);
    ensure!(w.get_expanded(), "节点列表无法再次打开");
    w.window().dispatch_event(WindowEvent::KeyPressed {
        text: slint::platform::Key::Escape.into(),
    });
    ensure!(!w.get_expanded(), "Esc 未关闭节点列表");
    if env::var_os("SZUT_SMOKE_PREVIEW").is_some() {
        w.invoke_apply_theme(false);
        stats.preview(&w);
        let _ = snapshot("chart-light")?;
        w.set_link_state(LinkState::Connecting);
        let _ = snapshot("power-light")?;
        w.set_link_state(LinkState::Connected);
        w.invoke_apply_theme(true);
    }
    w.set_login(true);
    w.set_tab(0);
    w.set_qr_pending(true);
    let loading = snapshot("loading")?;
    thread::sleep(Duration::from_millis(160));
    slint::platform::update_timers_and_animations();
    let next = snapshot("loading-next")?;
    ensure!(loading.as_bytes() != next.as_bytes(), "加载动画未更新");
    w.set_qr_pending(false);
    let ended = snapshot("scan-ended")?;
    ensure!(
        ended.as_bytes() != next.as_bytes(),
        "扫码结束后仍显示加载状态"
    );
    // A synthetic test pattern only. Never export an actual login QR code.
    let pattern: String = (0..29 * 29)
        .map(|i| {
            let (x, y) = (i % 29, i / 29);
            if (4..25).contains(&x) && (4..25).contains(&y) && (x + y) % 2 == 0 {
                '1'
            } else {
                '0'
            }
        })
        .collect();
    w.set_qr(stats::qr(&format!("29 {pattern}"))?);
    let filled = snapshot("qr-size")?;
    ensure!(filled.as_bytes() != next.as_bytes(), "二维码未显示");
    let before = seen.borrow().len();
    click(60., 457.);
    ensure!(seen.borrow().len() == before, "刷新按钮越界");
    click(210., 457.);
    ensure!(
        seen.borrow().last() == Some(&("refresh-qr".into(), 0)),
        "刷新按钮无响应"
    );
    // A mixed configuration must expose the node selector above the
    // login form, without forwarding clicks to its underlying controls.
    w.set_direct_available(true);
    let _ = snapshot("mixed-login")?;
    click(210., 90.);
    ensure!(w.get_expanded(), "登录时无法展开节点列表");
    let _ = snapshot("mixed-nodes")?;
    click(210., 152.);
    ensure!(
        !w.get_expanded() && seen.borrow().last() == Some(&("node".into(), 0)),
        "登录时无法选择直连节点"
    );
    click(210., 471.);
    ensure!(
        seen.borrow().last() == Some(&("refresh-qr".into(), 0)),
        "混合节点刷新按钮无响应"
    );
    w.set_direct_available(false);
    // Exercise the actual editor, not just the containing window. Use
    // synthetic values only, including when exporting smoke snapshots.
    let login_preview = |form: &str| -> Result<()> {
        for (dark, theme) in [(false, "light"), (true, "dark")] {
            w.invoke_apply_theme(dark);
            let pixels = snapshot(&format!("{form}-{theme}"))?;
            let width = pixels.width() as usize;
            let px = |n: usize| n * width / 420;
            // Ignore the outline, cursor and clear button. Both a value
            // and its placeholder must contrast with the field surface.
            for top in [200, 266, 332]
                .into_iter()
                .take(if w.get_secret() { 3 } else { 2 })
            {
                let ink = pixels
                    .as_slice()
                    .chunks_exact(width)
                    .skip(px(top + 9))
                    .take(px(30))
                    .flat_map(|row| &row[px(70)..px(210)])
                    .filter(|p| if dark { p.g > 150 } else { p.g < 135 })
                    .count();
                ensure!(ink > 25, "{form}-{theme} 登录输入框文字不可见 (y={top})");
            }
        }
        Ok(())
    };
    w.set_tab(1);
    w.set_account("10000000000".into());
    login_preview("phone")?;
    click(123., 290.);
    w.window()
        .dispatch_event(WindowEvent::KeyPressed { text: "5".into() });
    w.window()
        .dispatch_event(WindowEvent::KeyReleased { text: "5".into() });
    ensure!(w.get_answer() == "5", "验证码输入失败");
    w.invoke_apply_theme(false);
    ensure!(
        w.get_answer() == "5" && w.get_account() == "10000000000",
        "切换主题时丢失登录输入"
    );
    w.set_tab(2);
    w.set_account("demo@example.invalid".into());
    w.set_answer("123456".into());
    login_preview("email")?;
    // Hit areas must leave both visual gaps inactive, including on hover.
    let before = seen.borrow().len();
    for x in [90., 150., 210., 270., 330.] {
        click(x, 115.);
    }
    ensure!(
        seen.borrow()[before..] == [("tab".into(), 0), ("tab".into(), 1), ("tab".into(), 2)],
        "登录方式按钮或间距点击异常"
    );
    if env::var_os("SZUT_SMOKE_PREVIEW").is_some() {
        w.window().dispatch_event(WindowEvent::PointerMoved {
            position: slint::LogicalPosition::new(210., 115.),
        });
        for (dark, name) in [(false, "tabs-light"), (true, "tabs-dark")] {
            w.invoke_apply_theme(dark);
            let _ = snapshot(name)?;
        }
        w.window().dispatch_event(WindowEvent::PointerExited);
    }
    w.set_secret(true);
    w.set_answer("".into());
    w.set_activation_password("test".into());
    login_preview("activate")?;
    let _ = snapshot("activation")?;
    click(210., 432.);
    ensure!(
        seen.borrow().last() == Some(&("submit".into(), 0)),
        "激活按钮无响应"
    );
    let mut prefs = LoginPrefs::default();
    for (next, value, expected) in [
        (Method::Phone, "", ""),
        (Method::Email, "10000000000", ""),
        (Method::Phone, "demo@example.invalid", "10000000000"),
        (Method::Scan, "10000000000", ""),
        (Method::Email, "", "demo@example.invalid"),
    ] {
        w.set_account(value.into());
        w.set_answer("123456".into());
        w.set_secret(true);
        w.set_activation_password("fixture".into());
        w.set_auth_busy(true);
        prefs.select(next, &w.get_account());
        prefs.prefill(&w);
        ensure!(
            w.get_tab() == next as i32 && w.get_account() == expected,
            "登录账号预填失败"
        );
        ensure!(
            w.get_answer().is_empty()
                && w.get_activation_password().is_empty()
                && !w.get_secret()
                && !w.get_auth_busy(),
            "认证输入未清空"
        );
        let _ = w.window().take_snapshot()?;
    }
    w.hide()?;
    Ok(())
}
