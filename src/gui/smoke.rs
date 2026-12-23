//! Offline UI checks. Only entered by --smoke without --tun.
#[cfg(feature = "gui-smoke")]
use super::*;

// An ordinary QR containing just the text "SZUT Link test".
pub(super) fn qr_fixture() -> String {
    let bits = include_str!("../../tools/test/qr.txt")
        .lines()
        .collect::<String>();
    format!("29 {bits}")
}

#[cfg(feature = "gui-smoke")]
pub(super) fn offline(w: Desktop) -> Result<()> {
    if env::args_os().any(|arg| arg == "--autostart") {
        // Exercise the actual Windows event loop without a login or adapter.
        let result = Rc::new(RefCell::new(None));
        let check = result.clone();
        let window = w.clone_strong();
        slint::Timer::single_shot(Duration::from_millis(300), move || {
            *check.borrow_mut() = Some(platform::check_hidden_tray(&window));
            let _ = slint::quit_event_loop();
        });
        slint::run_event_loop_until_quit()?;
        return result.take().context("autostart timer did not run")?;
    }
    let preview_dir = env::var_os("SZUT_SMOKE_PREVIEW").map(PathBuf::from);
    let save = |name: &str, pixels: &slint::SharedPixelBuffer<slint::Rgba8Pixel>| -> Result<()> {
        if let Some(dir) = &preview_dir {
            let file = format!("{name}-{}-{}.rgba", pixels.width(), pixels.height());
            fs::write(dir.join(file), pixels.as_bytes())?;
        }
        Ok(())
    };
    w.show()?;
    // Windows Server can request reduced motion. Only the offline harness
    // needs intermediate frames, so override the local Slint context only.
    i_slint_core::with_existing_context(|ctx| {
        eprintln!("Desktop motion preference: {:?}", ctx.motion_preference());
        ctx.set_motion_preference(i_slint_core::MotionPreference::NoPreference);
    })?;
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
    stats.add(&["25", "43", "5", "30", "45"]);
    stats.draw(&w);
    // Keep the numbers live during a zoom, and ensure a hidden window
    // cannot receive a late frame from the previous transition.
    let before_zoom = w.get_chart();
    stats.add(&["512", "65536", "5", "512", "65536"]);
    stats.refresh(&w);
    thread::sleep(Duration::from_millis(90));
    slint::platform::update_timers_and_animations();
    let middle = w.get_chart();
    ensure!(middle != before_zoom, "曲线过渡未启动");
    stats.pause();
    thread::sleep(Duration::from_millis(80));
    slint::platform::update_timers_and_animations();
    ensure!(middle == w.get_chart(), "后台仍在绘图");
    stats.draw(&w);
    w.set_flags(model(vec![false, true, true, true]));
    // Exercise pointer routing, including the first click after leaving the title.
    use slint::platform::{PointerEventButton, WindowEvent};
    let seen = Rc::new(RefCell::new(Vec::new()));
    let actions = seen.clone();
    w.on_action(move |name, i| actions.borrow_mut().push((name.to_string(), i)));
    let hover = |x, y| {
        w.window().dispatch_event(WindowEvent::PointerMoved {
            position: slint::LogicalPosition::new(x, y),
        });
        slint::platform::update_timers_and_animations();
    };
    let click = |x, y| {
        let position = slint::LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        hover(x, y);
        w.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        w.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
    };
    // The offline runner has no event loop. Start lazy bindings, then
    // advance Slint before checking settled geometry or exporting a frame.
    let settle = || -> Result<()> {
        let _ = w.window().take_snapshot()?;
        thread::sleep(Duration::from_millis(230));
        slint::platform::update_timers_and_animations();
        Ok(())
    };
    // Compare just the strip, ignoring unrelated animations and blinking carets.
    let check_strip = |name: &str, x, y: usize| -> Result<()> {
        let idle = w.window().take_snapshot()?;
        hover(x, y as f32);
        settle()?;
        let over = w.window().take_snapshot()?;
        save(name, &over)?;
        let row = |y| y * idle.height() as usize / 560 * idle.width() as usize;
        let band = row(y - 10)..row(y + 10);
        ensure!(
            idle.as_slice()[band.clone()] == over.as_slice()[band],
            "{name} 悬停改变了选项高亮"
        );
        Ok(())
    };
    let check_toolbar = |name: &str, x| -> Result<()> {
        let idle = w.window().take_snapshot()?;
        hover(x, 77.);
        settle()?;
        let over = w.window().take_snapshot()?;
        save(name, &over)?;
        let width = idle.width() as usize;
        let row = 77 * idle.height() as usize / 560 * width;
        let band = row..row + width;
        let canvas = idle.as_slice()[row + width / 2];
        // Padding should change from the page background to the hover fill.
        ensure!(
            idle.as_slice()[band.clone()]
                .iter()
                .zip(&over.as_slice()[band.clone()])
                .any(|(a, b)| *a == canvas && a != b),
            "{name} 缺少悬停底色或默认带框"
        );
        hover(210., 77.);
        settle()?;
        ensure!(
            idle.as_slice()[band.clone()] == w.window().take_snapshot()?.as_slice()[band],
            "{name} 移出后仍有底色"
        );
        Ok(())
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
    let nav_start = w.window().take_snapshot()?;
    check_strip("nav-hover", 210., nav_y as usize)?;
    let nav_top = nav_start.width() as usize * (nav_start.height() as usize * 500 / 560);
    ensure!(w.get_page() == 0, "悬停导致切页");
    for gap in [277., 143.] {
        click(gap, nav_y);
        settle()?;
        ensure!(
            w.get_page() == 0
                && w.window().take_snapshot()?.as_slice()[nav_top..]
                    == nav_start.as_slice()[nav_top..],
            "导航间隙触发高亮或切页"
        );
    }
    click(210., nav_y);
    ensure!(w.get_page() == 1, "日志页点击失败");
    let _ = w.window().take_snapshot()?;
    thread::sleep(Duration::from_millis(55));
    slint::platform::update_timers_and_animations();
    let nav_middle = w.window().take_snapshot()?;
    settle()?;
    let nav_end = w.window().take_snapshot()?;
    ensure!(
        nav_start.as_slice()[nav_top..] != nav_end.as_slice()[nav_top..]
            && nav_start.as_slice()[nav_top..] != nav_middle.as_slice()[nav_top..]
            && nav_middle.as_slice()[nav_top..] != nav_end.as_slice()[nav_top..],
        "点击后导航高亮未滑动"
    );
    hover(210., 476.);
    settle()?;
    ensure!(
        w.window().take_snapshot()?.as_slice()[nav_top..] == nav_end.as_slice()[nav_top..],
        "点击后移出导航导致高亮回弹"
    );
    if preview_dir.is_some() {
        let preview = RecentLogs::bind(&w);
        for (time, message) in [
            ("13:16:04", STARTUP_LOG),
            ("13:16:05", "已是最新版本"),
            ("13:17:52", "登录失败，请检查账号和验证码"),
            ("13:18:21", "登录成功"),
            ("13:18:21", "正在连接主节点"),
            ("13:18:25", "已连接主节点"),
            ("13:18:26", "TCP 建立 192.0.2.10:443"),
            ("13:18:26", "UDP 建立 192.0.2.20:25565"),
            ("13:18:27", "TCP 连接失败 192.0.2.30:8080"),
            ("13:18:28", "TCP 断开 192.0.2.10:443"),
            ("13:18:29", "UDP 断开 192.0.2.20:25565"),
            ("13:18:29", "转发已断开"),
            ("13:18:36", "正在连接主节点"),
            ("13:18:40", "已连接主节点"),
        ] {
            preview.push(time, message);
        }
        for (dark, name) in [(true, "logs-dark"), (false, "logs-light")] {
            w.invoke_apply_theme(dark);
            settle()?;
            let pixels = w.window().take_snapshot()?;
            save(name, &pixels)?;
        }
    }
    // Select a literal IP without relying on ASCII or CJK glyph widths.
    let selection = RecentLogs::bind(&w);
    selection.push("12:00:00", "192.0.2.1:443");
    selection.push("12:00:01", "已连接");
    selection.push("12:00:02", "已断开");
    w.invoke_logs_changed(0);
    settle()?;
    let drag = |x, y, to_x, to_y| {
        let button = PointerEventButton::Left;
        hover(x, y);
        w.window().dispatch_event(WindowEvent::PointerPressed {
            position: slint::LogicalPosition::new(x, y),
            button,
        });
        hover(to_x, to_y);
        w.window().dispatch_event(WindowEvent::PointerReleased {
            position: slint::LogicalPosition::new(to_x, to_y),
            button,
        });
    };
    let message_x = 25. + w.get_body_x();
    w.set_log_ruler("192.0.2.1".into());
    let end = message_x + w.get_log_ruler_width();
    drag(end, 127., message_x, 127.);
    ensure!(
        selection.selection(&w) == "192.0.2.1",
        "无法单独选择日志中的地址"
    );
    // Force the in-window fallback when capturing a menu without a native event loop.
    if preview_dir.is_some() && env::var_os("SLINT_NO_MUDA").is_some() {
        let position = slint::LogicalPosition::new(135., 127.);
        let button = PointerEventButton::Right;
        hover(135., 127.);
        w.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        w.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        settle()?;
        save("logs-menu", &w.window().take_snapshot()?)?;
        ensure!(selection.selection(&w) == "192.0.2.1", "右键重设了选区");
        w.window().dispatch_event(WindowEvent::KeyPressed {
            text: slint::platform::Key::Escape.into(),
        });
    }
    drag(98., 169., 135., 127.);
    ensure!(
        selection.selection(&w) == selection.text(),
        "多行反向拖选失败"
    );
    click(100., 127.);
    ensure!(
        w.get_log_first() == 0 && w.get_log_last() == 0,
        "单击未选中当前日志"
    );
    use slint::platform::Key;
    let key = |text: slint::SharedString| {
        w.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        w.window().dispatch_event(WindowEvent::KeyReleased { text });
    };
    w.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Control.into(),
    });
    key("a".into());
    key("c".into());
    w.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Control.into(),
    });
    ensure!(
        selection.selection(&w) == selection.text()
            && seen.borrow_mut().pop() == Some(("copy".into(), 0)),
        "日志全选或复制快捷键失效"
    );
    key(Key::Escape.into());
    ensure!(w.get_log_first() < 0, "Esc 未取消日志选择");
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
    // A red final row is a visible marker even after the model reaches its cap.
    let marker_visible = || -> Result<bool> {
        for _ in 0..3 {
            let _ = w.window().take_snapshot()?;
            slint::platform::update_timers_and_animations();
        }
        let pixels = w.window().take_snapshot()?;
        Ok(pixels
            .as_slice()
            .iter()
            .filter(|p| p.r.saturating_sub(p.g) > 60)
            .count()
            > 20)
    };
    let scroll = |delta_y| {
        w.window().dispatch_event(WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(200., 300.),
            delta_x: 0.,
            delta_y,
        })
    };
    // Hosted runners may have no CJK fonts. Keep the color markers and
    // horizontal overflow measurable even if those glyphs are missing.
    recent.push("12:00:01", "错误标记：日志末尾 END");
    w.invoke_logs_changed(1);
    ensure!(marker_visible()?, "日志未自动滚动至末尾");
    scroll(180.);
    ensure!(!marker_visible()?, "无法上翻日志");
    recent.push("12:00:02", "错误标记：新日志 NEW");
    w.invoke_logs_changed(1);
    ensure!(!marker_visible()?, "新日志打断了历史阅读");
    scroll(-1000.);
    ensure!(marker_visible()?, "无法返回日志底部");
    drag(80., 202., 180., 280.);
    let selected = recent.selection(&w);
    ensure!(selected.lines().count() > 1, "多行正向拖选失败");
    // Inspect the first selection frame, before scrolling can repaint a seam.
    let frame = w.window().take_snapshot()?;
    save("logs-selected", &frame)?;
    let scale = w.window().scale_factor();
    let at = |y: usize| frame.as_slice()[y * frame.width() as usize + (31. * scale) as usize];
    let fill = at((235. * scale) as usize);
    ensure!(
        fill.b.saturating_sub(fill.r) > 35
            && ((204. * scale) as usize..(278. * scale) as usize).all(|y| at(y) == fill),
        "多行日志选区出现空隙"
    );
    w.invoke_logs_changed(recent.push("12:00:03", "测试"));
    settle()?;
    ensure!(recent.selection(&w) == selected, "日志轮换时选区错位");
    key(Key::Escape.into());
    for _ in 0..30 {
        recent.push("12:00:03", "测试");
    }
    recent.push("12:00:04", "错误标记：继续跟随 FOLLOW");
    w.invoke_logs_changed(31);
    ensure!(marker_visible()?, "日志未恢复跟随");
    w.set_page(0);
    let _ = w.window().take_snapshot()?;
    w.set_page(1);
    ensure!(marker_visible()?, "重新进入日志页未显示最新日志");
    recent.push(
        "12:00:05",
        "正在连接 WebVPN  This long node name exercises horizontal scrolling in the log viewer",
    );
    w.invoke_logs_changed(1);
    let _ = marker_visible()?;
    let left = w.window().take_snapshot()?;
    w.window().dispatch_event(WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(200., 300.),
        delta_x: -120.,
        delta_y: 0.,
    });
    thread::sleep(Duration::from_millis(240));
    slint::platform::update_timers_and_animations();
    let right = w.window().take_snapshot()?;
    if preview_dir.is_some() {
        for (name, pixels) in [("logs-left", &left), ("logs-right", &right)] {
            save(name, pixels)?;
        }
    }
    ensure!(left.as_bytes() != right.as_bytes(), "日志无法水平滚动");
    check_toolbar("copy-hover", 296.)?;
    check_toolbar("open-log-hover", 358.)?;
    click(296., 72.);
    w.set_copied(true);
    let _ = w.window().take_snapshot()?;
    click(358., 72.);
    click(345., nav_y);
    ensure!(w.get_page() == 2, "设置页点击失败");
    settle()?;
    check_toolbar("logout-hover", 358.)?;
    let theme_before = w.get_theme();
    check_strip("theme-hover", 275., 137)?;
    ensure!(w.get_theme() == theme_before, "悬停改变了主题设置");
    click(275., 137.);
    for (i, y) in [211., 269., 327., 443.].into_iter().enumerate() {
        let count = seen.borrow().len();
        click(60., y);
        click(210., y);
        click(335., y);
        ensure!(seen.borrow().len() == count, "点击设置行背景触发了开关 {i}");
        click(360., y);
    }
    // A source can be chosen without enabling automatic updates.
    w.set_flags(model(vec![false, true, false, true]));
    let before = seen.borrow().len();
    check_strip("channel-hover", 350., 385)?;
    click(317., 385.);
    ensure!(
        seen.borrow().len() == before,
        "悬停或点击间隙改变了更新渠道"
    );
    click(350., 385.);
    w.set_update_source(1);
    click(280., 385.);
    w.set_update_source(0);
    w.set_flags(model(vec![false, true, true, true]));
    let before = seen.borrow().len();
    click(210., 416.);
    click(310., 72.);
    ensure!(seen.borrow().len() == before, "退出登录按钮越界");
    click(358., 72.);
    click(75., nav_y);
    ensure!(w.get_page() == 0, "首页点击失败");
    // A two-tab jump must start moving immediately and finish with just a fade.
    // Sample the static node selector with Slint's clock, independent of render time.
    let selector = || -> Result<_> {
        let frame = w.window().take_snapshot()?;
        let row = |y: usize| y * frame.height() as usize / 560 * frame.width() as usize * 4;
        Ok(frame.as_bytes()[row(64)..row(114)].to_vec())
    };
    let first = selector()?;
    let start = i_slint_core::animations::current_tick();
    i_slint_core::animations::update_animations(start + Duration::from_millis(33));
    ensure!(first != selector()?, "跨页切换时正文起步停顿");
    i_slint_core::animations::update_animations(start + Duration::from_millis(160));
    let tail = selector()?;
    settle()?; // Let the platform clock catch up before the next interaction.
    ensure!(
        tail.iter()
            .zip(selector()?)
            .all(|(a, b)| a.abs_diff(b) <= 12),
        "切页收尾时正文仍有像素跳动"
    );
    let expected = [
        ("power", 0),
        ("page", 1),
        ("copy", 0),
        ("open-log", 0),
        ("page", 2),
        ("theme", 0),
        ("flag", 0),
        ("flag", 1),
        ("flag", 2),
        ("flag", 3),
        ("update-source", 1),
        ("update-source", 0),
        ("logout", 0),
        ("page", 0),
    ];
    ensure!(
        seen.borrow()
            .iter()
            .map(|(a, i)| (a.as_str(), *i))
            .eq(expected),
        "点击事件异常：{:?}",
        seen.borrow()
    );
    if preview_dir.is_some() {
        w.window().dispatch_event(WindowEvent::PointerExited);
        w.set_page(0);
        w.invoke_apply_theme(true);
        w.set_current(Peer {
            label: "主节点".into(),
            latency: 4,
        });
        w.set_enabled_now(true);
        w.set_link_state(LinkState::Connected);
        stats.preview(&w);
        settle()?;
        let pixels = w.window().take_snapshot()?;
        save("chart", &pixels)?;
        w.set_page(2);
        for (theme, name) in [(0, "light"), (1, "dark")] {
            w.set_theme(theme);
            w.invoke_apply_theme(theme == 1);
            settle()?;
            let pixels = w.window().take_snapshot()?;
            // The minimize glyph must finish changing with the window surface.
            let width = pixels.width() as usize;
            let px = |n: usize| n * width / 420;
            let contrast = pixels
                .as_slice()
                .chunks_exact(width)
                .skip(px(26))
                .take(px(9))
                .flat_map(|row| &row[px(330)..px(350)])
                .filter(|p| if theme == 0 { p.g < 105 } else { p.g > 175 })
                .count();
            ensure!(contrast > 5, "{name} 主题切换后标题栏图标对比度不足");
            save(name, &pixels)?;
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
        save(name, &pixels)?;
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
    settle()?;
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
    let _ = snapshot("power-start")?;
    thread::sleep(Duration::from_millis(75));
    slint::platform::update_timers_and_animations();
    let fade = snapshot("power-fade")?;
    thread::sleep(Duration::from_millis(150));
    slint::platform::update_timers_and_animations();
    let ready = snapshot("power-ready")?;
    ensure!(fade.as_bytes() != ready.as_bytes(), "接通颜色过渡未更新");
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
    let band = |y: usize| width * (open.height() as usize * y / 560);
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
    settle()?;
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
    if preview_dir.is_some() {
        w.invoke_apply_theme(false);
        stats.preview(&w);
        settle()?;
        let _ = snapshot("chart-light")?;
        w.set_link_state(LinkState::Connecting);
        let _ = snapshot("power-light")?;
        w.set_link_state(LinkState::Connected);
        w.invoke_apply_theme(true);
    }
    w.set_login(true);
    w.set_tab(0);
    w.window().dispatch_event(WindowEvent::PointerMoved {
        position: slint::LogicalPosition::new(40., 300.),
    });
    w.set_scan_state(ScanState::Loading);
    settle()?;
    let loading = snapshot("loading")?;
    thread::sleep(Duration::from_millis(160));
    slint::platform::update_timers_and_animations();
    let next = snapshot("loading-next")?;
    ensure!(loading.as_bytes() != next.as_bytes(), "加载动画未更新");
    w.set_scan_state(ScanState::Ended);
    let ended = snapshot("scan-ended")?;
    ensure!(
        ended.as_bytes() != next.as_bytes(),
        "扫码结束后仍显示加载状态"
    );
    w.set_qr(stats::qr(&qr_fixture())?);
    w.set_scan_state(ScanState::Ready);
    let filled = snapshot("qr-size")?;
    ensure!(filled.as_bytes() != next.as_bytes(), "二维码未显示");
    w.set_scan_state(ScanState::Scanned);
    settle()?;
    let scanned = snapshot("scanned")?;
    w.set_scan_state(ScanState::Verifying);
    let verifying = snapshot("verifying")?;
    ensure!(
        scanned.as_bytes() != filled.as_bytes() && scanned.as_bytes() != verifying.as_bytes(),
        "未区分扫码和确认登录"
    );
    let before = seen.borrow().len();
    click(179., 451.);
    click(210., 115.);
    ensure!(seen.borrow().len() == before, "验证中不应切换登录方式");
    w.set_scan_state(ScanState::Ready);
    ensure!(w.get_scan_provider() == 1, "默认扫码方式应为微信");
    click(241., 451.);
    click(210., 451.);
    click(125., 300.);
    ensure!(
        seen.borrow().len() == before,
        "重复选择、按钮间隙或二维码边缘误触"
    );
    click(179., 451.);
    w.set_scan_provider(0);
    settle()?;
    let _ = snapshot("qr-wecom")?;
    if preview_dir.is_some() {
        w.invoke_apply_theme(false);
        settle()?;
        let _ = snapshot("qr-wecom-light")?;
        w.invoke_apply_theme(true);
    }
    click(179., 451.);
    click(241., 451.);
    ensure!(
        seen.borrow()[before..] == [("provider".into(), 0), ("provider".into(), 1)],
        "扫码方式切换无响应"
    );
    w.set_scan_provider(1);
    w.window().dispatch_event(WindowEvent::PointerMoved {
        position: slint::LogicalPosition::new(125., 300.),
    });
    let _ = w.window().take_snapshot()?;
    thread::sleep(Duration::from_millis(160));
    slint::platform::update_timers_and_animations();
    let hovered = snapshot("qr-hover")?;
    ensure!(hovered.as_bytes() != filled.as_bytes(), "刷新图标未浮现");
    click(210., 292.);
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
    click(210., 312.);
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
            settle()?;
            let pixels = snapshot(&format!("{form}-{theme}"))?;
            let width = pixels.width() as usize;
            let px = |n: usize| n * width / 420;
            // Ignore the outline, cursor and clear button. Both a value
            // and its placeholder must contrast with the field surface.
            for top in [196, 262, 328]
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
    let before = seen.borrow().len();
    w.set_account("  ".into());
    w.set_answer("123456".into());
    let _ = snapshot("no-account")?;
    click(300., 290.);
    click(210., 367.);
    w.set_account("10000000000".into());
    w.set_answer("".into());
    login_preview("phone")?;
    let enter = || {
        for event in [
            WindowEvent::KeyPressed {
                text: slint::platform::Key::Return.into(),
            },
            WindowEvent::KeyReleased {
                text: slint::platform::Key::Return.into(),
            },
        ] {
            w.window().dispatch_event(event);
        }
    };
    click(123., 290.);
    enter();
    click(210., 367.);
    ensure!(seen.borrow().len() == before, "空表单触发了登录或发码");
    click(300., 290.);
    ensure!(
        seen.borrow().last() == Some(&("code".into(), 0)),
        "无法获取验证码"
    );
    w.set_code_state(CodeState::Sent);
    let _ = snapshot("code-sent")?;
    click(300., 290.);
    ensure!(seen.borrow().len() == before + 1, "发送完成后重复发码");
    slint::platform::update_timers_and_animations();
    thread::sleep(Duration::from_millis(3100));
    slint::platform::update_timers_and_animations();
    ensure!(!w.get_copied(), "复制反馈未恢复");
    ensure!(
        w.get_code_state() == CodeState::Resend,
        "发码反馈未按时恢复"
    );
    let _ = snapshot("code-resend")?;
    click(300., 290.);
    ensure!(seen.borrow().len() == before + 2, "无法重新发送");
    w.set_code_state(CodeState::Idle);
    click(123., 290.);
    w.window()
        .dispatch_event(WindowEvent::KeyPressed { text: "5".into() });
    w.window()
        .dispatch_event(WindowEvent::KeyReleased { text: "5".into() });
    ensure!(w.get_answer() == "5", "验证码输入失败");
    enter();
    ensure!(seen.borrow().len() == before + 3, "填写验证码后回车未提交");
    click(210., 367.);
    ensure!(
        seen.borrow().len() == before + 4 && seen.borrow().last() == Some(&("submit".into(), 0)),
        "完整表单无法提交"
    );
    w.set_auth_busy(true);
    settle()?;
    let _ = snapshot("login-pending")?;
    click(210., 367.);
    enter();
    ensure!(
        seen.borrow().len() == before + 4 && w.get_answer() == "5" && !w.get_can_request(),
        "登录等待期间应保留验证码并禁止重复提交"
    );
    w.set_auth_busy(false);
    w.invoke_apply_theme(false);
    ensure!(
        w.get_answer() == "5" && w.get_account() == "10000000000",
        "切换主题时丢失登录输入"
    );
    w.set_tab(2);
    w.set_account("demo@example.invalid".into());
    w.set_answer("123456".into());
    login_preview("email")?;
    check_strip("login-hover", 210., 115)?;
    // Change the shared editor's contents only after the outgoing form exits.
    let before = seen.borrow().len();
    click(210., 115.);
    let _ = snapshot("email-exit-start")?;
    ensure!(seen.borrow().len() == before, "退出动画前切换了登录表单");
    thread::sleep(Duration::from_millis(45));
    slint::platform::update_timers_and_animations();
    let _ = snapshot("email-exit")?;
    thread::sleep(Duration::from_millis(60));
    slint::platform::update_timers_and_animations();
    ensure!(
        seen.borrow()[before..] == [("tab".into(), 1)],
        "移出后未切换到手机登录"
    );
    w.set_tab(1);
    w.set_account("10000000000".into());
    settle()?;
    click(330., 115.);
    settle()?;
    ensure!(
        seen.borrow().last() == Some(&("tab".into(), 2)),
        "未切回邮箱登录"
    );
    w.set_tab(2);
    w.set_account("demo@example.invalid".into());
    settle()?;
    // Retarget before the midpoint. No delayed tab operation may survive.
    let before = seen.borrow().len();
    click(210., 115.);
    click(330., 115.);
    settle()?;
    ensure!(
        seen.borrow()[before..].iter().all(|(_, tab)| *tab == 2),
        "快速改选后仍切换到旧目标"
    );
    // Hit areas must leave both visual gaps inactive, including on hover.
    let before = seen.borrow().len();
    for x in [90., 150., 270., 330.] {
        click(x, 115.);
    }
    ensure!(
        seen.borrow()[before..] == [("tab".into(), 0), ("tab".into(), 2)],
        "登录方式按钮或间距点击异常"
    );
    if preview_dir.is_some() {
        w.window().dispatch_event(WindowEvent::PointerMoved {
            position: slint::LogicalPosition::new(210., 115.),
        });
        for (dark, name) in [(false, "tabs-light"), (true, "tabs-dark")] {
            w.invoke_apply_theme(dark);
            settle()?;
            let _ = snapshot(name)?;
        }
        w.window().dispatch_event(WindowEvent::PointerExited);
    }
    w.set_secret(true);
    w.set_answer("".into());
    w.set_activation_password("  ".into());
    let _ = snapshot("empty-activation")?;
    let before = seen.borrow().len();
    click(210., 432.);
    ensure!(seen.borrow().len() == before, "空白密码触发激活");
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
