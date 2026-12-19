use super::*;
fn command(action: &str, home: &std::path::Path) -> Command {
    let mut c = Command::new(
        PathBuf::from(env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
            .join("System32/WindowsPowerShell/v1.0/powershell.exe"),
    );
    c.creation_flags(0x08000000)
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            include_str!("update.ps1"),
        ])
        .env("SZUT_HOME", home)
        .env("SZUT_KEY", include_str!("update-public.xml"))
        .env("SZUT_VERSION", env!("CARGO_PKG_VERSION"))
        .env("SZUT_ACTION", action)
        .env("SZUT_PID", std::process::id().to_string())
        .env(
            "SZUT_AUTO",
            if env::args().any(|s| s == "--autostart") {
                "1"
            } else {
                "0"
            },
        )
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    c
}
pub fn start(app: &App) -> bool {
    if !app.flags[2] || app.prefs.update.source != "github" {
        return false;
    }
    let home = app.cfg.path.parent().unwrap().to_owned();
    let stage = home.join(".szut-update");
    if stage.join("ready").is_file()
        && !env::args().any(|a| a == "--updated")
        && command("apply", &home).spawn().is_ok()
    {
        return true;
    }
    let tx = app.tx.clone();
    thread::spawn(move || {
        if fs::remove_file(stage.join("warning")).is_ok() {
            let _ = tx.send(Event::Update("更新未安装，保留当前版本".into()));
        }
        if !command("fetch", &home).status().is_ok_and(|s| s.success()) {
            let _ = tx.send(Event::Update("警告：本次更新检查未完成".into()));
        } else if stage.join("ready").exists() {
            let _ = tx.send(Event::Update("新版本已验证，将在下次启动时安装".into()));
        }
    });
    false
}
