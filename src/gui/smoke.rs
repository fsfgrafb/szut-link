use super::*;
use std::fs;

fn until(app: &mut App, condition: impl Fn(&App) -> bool) -> Result<()> {
    let start = Instant::now();
    while !condition(app) {
        app.ui.event(false);
        app.poll()?;
        ensure!(
            start.elapsed() < Duration::from_secs(8),
            "GUI timeout: {}",
            app.ui.get(NOTICE)
        );
        thread::sleep(Duration::from_millis(30));
    }
    Ok(())
}

pub fn run(ui: Ui, tun: bool) -> Result<()> {
    let dir = env::temp_dir().join(format!("szut-gui-test-{}", std::process::id()));
    fs::create_dir(&dir)?;
    let cfg = Config::new(dir.join("client.toml"), dir.join("state"));
    fs::write(&cfg.path, "# keep\nroutes=['192.0.2.1/32']\nnodes=[]\n")?;
    let mut a = App::new(ui, cfg);
    a.action(RELOAD)?;
    let pattern = format!("QR 49 {}0", "01".repeat(1200));
    a.line(Mode::Scan, &pattern)?;
    a.ui.event(false);
    a.ui.hide_code();
    a.ui.set(SUBMIT, "提交");
    a.render();
    a.action(NEW)?;
    a.ui.set(NAME, "临时");
    a.ui.set(ADDRESS, "127.0.0.1");
    a.action(SAVE)?;
    a.ui.set(NAME, "test");
    a.action(SAVE)?;
    ensure!(a.cfg.nodes.len() == 1 && a.cfg.nodes[0].name == "test");
    a.action(NEW)?;
    a.ui.set(NAME, "test");
    a.ui.set(ADDRESS, "127.0.0.1");
    ensure!(a.action(SAVE).is_err());
    a.action(RELOAD)?;
    a.action(DELETE)?;
    a.action(DELETE)?;
    ensure!(a.cfg.nodes.is_empty() && fs::read_to_string(&a.cfg.path)?.contains("# keep"));
    a.ui.set(NAME, "local");
    a.ui.set(ADDRESS, "127.0.0.1");
    a.action(SAVE)?;
    if tun {
        a.action(LOGIN)?;
        until(&mut a, |a| a.ui.get(PROMPT) == "邮箱或手机号")?;
        a.action(CONNECT)?;
        until(&mut a, |a| a.task.is_none())?;
        a.action(PROBE)?;
        until(&mut a, |a| a.task.is_none())?;
        ensure!(a.ui.get(NOTICE).contains("RTT"));
        for end in [CONNECT, EXIT] {
            a.action(CONNECT)?;
            until(&mut a, |a| {
                a.ui.get(METRICS).contains("KiB/s") && !a.ui.get(METRICS).contains("RTT -")
            })?;
            ensure!(fs::read_to_string(&a.cfg.state)? == "local");
            a.action(end)?;
            until(&mut a, |a| a.task.is_none())?;
        }
        fs::remove_file(&a.cfg.state)?;
    }
    fs::remove_file(&a.cfg.path)?;
    fs::remove_dir(dir)?;
    println!("Native GUI smoke OK");
    Ok(())
}
