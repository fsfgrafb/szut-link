use super::*;

// The installer accepts only a receipt from this launch. Wait until Slint
// is processing events, so an initialization failure still triggers rollback.
pub(super) fn awaiting_confirmation() -> bool {
    env::args().any(|arg| arg == "--updated")
        && env::var("SZUT_CONFIRM")
            .is_ok_and(|id| id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()))
}

// The installer removes the receipt after cleaning up the old signature.
// Do not stage another package while that cleanup can still delete its files.
fn confirm_install(receipt: &std::path::Path, timeout: Duration) -> bool {
    if fs::write(receipt, env!("CARGO_PKG_VERSION")).is_err() {
        return false;
    }
    let start = Instant::now();
    while start.elapsed() < timeout {
        match receipt.try_exists() {
            Ok(false) => return true,
            Ok(true) => thread::sleep(Duration::from_millis(100)),
            Err(_) => return false,
        }
    }
    false
}
fn command(action: &str) -> Command {
    let mut c = Command::new(
        PathBuf::from(env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()))
            .join("System32/WindowsPowerShell/v1.0/powershell.exe"),
    );
    // Only inject our numeric PID. PowerShell resolves the running image itself,
    // even if renamed, without accepting a path or PID from the environment.
    let script = format!(
        "$guiPid = {}\n{}",
        std::process::id(),
        include_str!("update.ps1")
    );
    c.creation_flags(0x08000000)
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .env("SZUT_KEY", include_str!("update-public.xml"))
        .env("SZUT_VERSION", env!("CARGO_PKG_VERSION"))
        .env("SZUT_ACTION", action)
        .env_remove("SZUT_CONFIRM")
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
// The embedded updater returns only an error category or an HTTP status.
fn failure_message(code: Option<i32>) -> String {
    match code {
        Some(10) => "无法连接发布页".into(),
        Some(11) => "最新版本链接或版本号无效".into(),
        Some(12) => "无法写入更新目录，请检查目录权限和磁盘空间".into(),
        Some(13) => "下载更新文件失败".into(),
        Some(14) => "更新包签名、版本或校验值不符，已拒绝安装".into(),
        Some(15) => "请求超时".into(),
        Some(16) => "安全连接验证失败".into(),
        Some(403) => "拒绝访问或请求达到限额，HTTP 403".into(),
        Some(404) => "找不到发布版本或更新文件，HTTP 404".into(),
        Some(429) => "请求过于频繁，HTTP 429".into(),
        Some(status @ 400..=599) => format!("请求失败，HTTP {status}"),
        Some(status) => format!("Windows PowerShell 检查失败，退出码 {status}"),
        None => "无法启动 Windows PowerShell".into(),
    }
}

// A successful fetch either finds no newer release or stages a verified package.
fn check_message(source: &str, code: Option<i32>, ready: bool) -> String {
    let channel = if source == "gitee" { "Gitee" } else { "GitHub" };
    match (code, ready) {
        (Some(0), false) => "已是最新版本".into(),
        (Some(0), true) => "新版本已验证，将在下次启动时安装".into(),
        (code, _) => format!("自动更新，{channel} {}", failure_message(code)),
    }
}

// Do not give up the single instance merely because PowerShell spawned.
// Wait for signature verification and a successful claim of the ready marker.
fn handoff(mut installer: Command) -> bool {
    let Ok(mut child) = installer.stdout(Stdio::piped()).spawn() else {
        return false;
    };
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let ready = BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
            .any(|line| line == "PREPARED");
        let _ = tx.send(ready);
    });
    if rx.recv_timeout(Duration::from_secs(15)) == Ok(true) {
        return true;
    }
    let _ = child.kill();
    let _ = child.wait();
    false
}

pub fn start(app: &App) -> bool {
    let confirming = awaiting_confirmation();
    let enabled = app.flags[2];
    if !confirming && !enabled {
        return false;
    }
    let tx = app.update_tx.clone();
    let Ok(gui) = env::current_exe() else {
        let _ = tx.send("无法确定当前程序路径，已跳过自动更新".into());
        return false;
    };
    let stage = gui.with_file_name(".szut-update");
    if stage.join("ready").is_file() && !env::args().any(|a| a == "--updated") {
        if handoff(command("apply")) {
            return true;
        }
        let _ = tx.send("更新准备失败，保留当前版本".into());
        return false;
    }
    let source = app.cfg.settings.update.source.clone();
    let retry = app.state.join(format!("update-check-failed-{source}"));
    let check = move || {
        if confirming {
            let id = env::var("SZUT_CONFIRM").unwrap();
            if !confirm_install(
                &stage.join(format!("started-{id}")),
                Duration::from_secs(30),
            ) {
                let _ = tx.send("未能确认更新结果，已跳过本次检查".into());
                return;
            }
            let _ = tx.send(concat!("已更新至 v", env!("CARGO_PKG_VERSION")).into());
            if !enabled {
                return;
            }
        } else if fs::remove_file(stage.join("warning")).is_ok() {
            let _ = tx.send("更新未安装，保留当前版本".into());
            let _ = fs::write(&retry, b"");
            return;
        }
        // Avoid repeating the same failed network request on every restart.
        if !confirming
            && fs::metadata(&retry)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .is_some_and(|age| age < Duration::from_secs(3600))
        {
            return;
        }
        let code = command("fetch")
            .env("SZUT_SOURCE", &source)
            .status()
            .ok()
            .and_then(|s| s.code());
        if code == Some(0) {
            let _ = fs::remove_file(retry);
        } else {
            let _ = fs::write(retry, b"");
        }
        let _ = tx.send(check_message(&source, code, stage.join("ready").is_file()));
    };
    if confirming {
        // Only acknowledge startup once the UI is processing events.
        slint::Timer::single_shot(Duration::from_millis(700), move || {
            thread::spawn(check);
        });
    } else {
        thread::spawn(check);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_waits_for_installer_cleanup() {
        let path = env::temp_dir().join(format!("szut-receipt-{}", std::process::id()));
        let _ = fs::remove_file(&path);
        assert!(!confirm_install(&path, Duration::ZERO));
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            env!("CARGO_PKG_VERSION")
        );
        fs::remove_file(&path).unwrap();
        let receipt = path.clone();
        let installer = thread::spawn(move || {
            for _ in 0..100 {
                if fs::read_to_string(&receipt).as_deref().ok() == Some(env!("CARGO_PKG_VERSION")) {
                    fs::remove_file(receipt).unwrap();
                    return;
                }
                thread::sleep(Duration::from_millis(10));
            }
            panic!("missing startup receipt");
        });
        assert!(confirm_install(&path, Duration::from_secs(3)));
        installer.join().unwrap();
    }

    #[test]
    fn successful_check_distinguishes_current_and_staged_versions() {
        assert_eq!(check_message("gitee", Some(0), false), "已是最新版本");
        assert_eq!(
            check_message("github", Some(0), true),
            "新版本已验证，将在下次启动时安装"
        );
    }

    #[test]
    fn failures_are_reported_even_with_a_stale_marker() {
        for ready in [false, true] {
            assert_eq!(
                check_message("gitee", None, ready),
                "自动更新，Gitee 无法启动 Windows PowerShell"
            );
            assert_eq!(
                check_message("github", Some(15), ready),
                "自动更新，GitHub 请求超时"
            );
            assert_eq!(
                check_message("gitee", Some(15), ready),
                "自动更新，Gitee 请求超时"
            );
            assert!(check_message("gitee", Some(14), ready).contains("已拒绝安装"));
        }
    }
}
