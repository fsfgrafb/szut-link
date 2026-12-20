#[cfg(feature = "webvpn")]
#[path = "../auth/mod.rs"]
mod auth;
// Keep the multi-thread runtime: the CLI future and the worker run separately.
// The CPU matrix varies the worker count via TOKIO_WORKER_THREADS.
#[cfg_attr(feature = "bench-netns", tokio::main)]
#[cfg_attr(not(feature = "bench-netns"), tokio::main(worker_threads = 1))]
async fn main() -> anyhow::Result<()> {
    use anyhow::{Context, bail};
    use std::{fs, path::PathBuf, time::Duration};
    use szut_link::{client, logging};
    #[cfg(unix)]
    use tokio::signal::unix::{SignalKind, signal};
    let mut args = std::env::args().skip(1);
    #[cfg(feature = "webvpn")]
    let mut identity = None;
    let mut path = None;
    let mut explicit = None;
    let mut supervised = false;
    let mut action = String::new();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-c" | "--config" => path = Some(PathBuf::from(args.next().context("expected file")?)),
            #[cfg(feature = "webvpn")]
            "--login" => identity = Some(args.next().context("expected email or mobile")?),
            #[cfg(feature = "webvpn")]
            "session-ui" | "login-ui" | "login-code-ui" | "wechat-ui" | "wecom-ui" | "login"
            | "logout" => action = arg,
            #[cfg(feature = "webvpn")]
            "--wechat" | "--wecom" => action = arg[2..].to_owned(),
            "--exit-on-eof" => supervised = true,
            "--low-latency" => bail!("--low-latency was removed; start without it"),
            "--node" => explicit = Some(args.next().context("expected node")?),
            "check" | "nodes" | "probe" | "probe-ui" => action = arg,
            "-h" | "--help" => {
                println!(
                    "szut-link [-c client.toml] [--node NAME] [check|nodes|probe]
WebVPN feature: [login [--wechat|--wecom]|logout] [--login EMAIL_OR_MOBILE]"
                );
                return Ok(());
            }
            "--version" => {
                println!("{}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            _ => bail!("unknown argument {arg}"),
        }
    }
    let dir = logging::state_dir("szut-link");
    #[cfg(feature = "webvpn")]
    match action.as_str() {
        "session-ui" => return auth::refresh_cached(&dir).await,
        "login-ui" => return auth::desktop(&dir, szut_link::webvpn::CodeSource::Request).await,
        "login-code-ui" => {
            return auth::desktop(&dir, szut_link::webvpn::CodeSource::Existing).await;
        }
        "wechat-ui" | "wechat" | "wecom-ui" | "wecom" => {
            use szut_link::webvpn::scan::Provider;
            let provider = if action.starts_with("wecom") {
                Provider::WeCom
            } else {
                Provider::WeChat
            };
            return auth::scan(&dir, provider, action.ends_with("-ui")).await;
        }
        "logout" => return auth::logout(&dir),
        "login" => {
            auth::Auth::open(&dir, identity, auth::Mode::Login, None).await?;
            println!("WebVPN session verified");
            return Ok(());
        }
        _ => {}
    }
    let state = dir.join("last-node");
    let path = match path {
        Some(p) => p,
        None => szut_link::config::client_path()?,
    };
    let cfg = client::Config::parse(
        &fs::read_to_string(&path).with_context(|| path.display().to_string())?,
    )?;
    if cfg.used_split() {
        eprintln!("mode = split has been retired; using one WebSocket");
    }
    let previous = fs::read_to_string(&state).ok();
    let node = cfg.select(explicit.as_deref(), previous.as_deref())?;
    if action == "check" || action == "nodes" {
        if action == "check" {
            println!("Single / 64 KiB");
        }
        for n in &cfg.nodes {
            println!(
                "{} {} {}",
                if n.name == node.name { "*" } else { " " },
                n.name,
                n.address
            );
        }
        return Ok(());
    }
    // Only the standalone CLI accepts a Cookie header. In supervised mode
    // stdin carries visibility and EOF only, never authentication data.
    #[cfg(feature = "webvpn")]
    let header = if !supervised
        && action != "probe-ui"
        && node.via == client::Access::Webvpn
        && identity.is_none()
    {
        auth::read_header()?
    } else {
        None
    };
    #[cfg(feature = "webvpn")]
    anyhow::ensure!(
        !supervised || identity.is_none(),
        "--login requires a standalone terminal"
    );
    if matches!(action.as_str(), "probe" | "probe-ui") {
        let measure = async {
            #[cfg(feature = "webvpn")]
            let cookie = if node.via == client::Access::Webvpn {
                if action == "probe-ui" {
                    // Renewal belongs to the GUI or tunnel. A short-lived probe
                    // must not trigger a separate login or session refresh.
                    let cached = fs::read_to_string(dir.join("webvpn.cookie"))?;
                    szut_link::webvpn::Session::new(Some(&cached))?.cookie()?
                } else {
                    auth::Auth::open(&dir, identity, auth::Mode::Auto, header)
                        .await?
                        .cookie()?
                }
            } else {
                anyhow::ensure!(identity.is_none(), "--login requires via = 'webvpn'");
                String::new()
            };
            #[cfg(not(feature = "webvpn"))]
            let cookie = String::new();
            client::probe(node, &cookie).await
        };
        let rtt = tokio::time::timeout(Duration::from_secs(cfg.probe_timeout_secs), measure)
            .await
            .context("node probe timeout")??;
        println!(
            "{} protocol handshake OK  RTT {:.2} ms",
            node.name,
            rtt.as_secs_f64() * 1000.0
        );
        return Ok(());
    }
    // The GUI owns the write end. Even an unexpected GUI exit closes the pipe.
    let mut cfg_run = client::Monitor::new(supervised);
    let visibility = cfg_run.visibility();
    let supervisor = async {
        if !supervised {
            std::future::pending::<()>().await;
        }
        let (done, wait) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            use std::io::Read;
            let mut input = std::io::stdin().lock();
            let mut buf = [0u8; 64];
            while let Ok(n) = input.read(&mut buf) {
                if n == 0 {
                    break;
                }
                for &byte in &buf[..n] {
                    if matches!(byte, b'0' | b'1') {
                        visibility.send_replace(byte == b'1');
                    }
                }
            }
            let _ = done.send(());
        });
        let _ = wait.await;
    };
    tokio::pin!(supervisor);
    #[cfg(feature = "webvpn")]
    let mut auth = if node.via == client::Access::Webvpn {
        let mode = if supervised {
            auth::Mode::Supervised
        } else {
            auth::Mode::Auto
        };
        tokio::select! {
            _ = &mut supervisor => return Ok(()),
            result = auth::Auth::open(&dir, identity, mode, header) => Some(result?),
        }
    } else {
        anyhow::ensure!(identity.is_none(), "--login requires via = 'webvpn'");
        None
    };
    #[cfg(feature = "webvpn")]
    let current = |session: &Option<auth::Auth>| {
        session
            .as_ref()
            .map(auth::Auth::cookie)
            .transpose()
            .map(|header| header.unwrap_or_default())
    };
    #[cfg(not(feature = "webvpn"))]
    let current = |_: &()| Ok::<String, anyhow::Error>(String::new());
    #[cfg(not(feature = "webvpn"))]
    let auth = ();
    let cookie = current(&auth)?;
    logging::init("szut-link");
    #[cfg(unix)]
    let mut term = signal(SignalKind::terminate())?;
    #[cfg(windows)]
    let mut term = tokio::signal::windows::ctrl_break()?;
    let (updates, latest) = tokio::sync::watch::channel(cookie);
    let (retry, reconnect) = tokio::sync::mpsc::channel(1);
    let maintain = async {
        #[cfg(feature = "webvpn")]
        if let Some(auth) = &mut auth {
            return auth
                .maintain(
                    Duration::from_secs(cfg.refresh_interval_secs),
                    updates,
                    reconnect,
                )
                .await;
        }
        #[cfg(not(feature = "webvpn"))]
        let _ = (updates, reconnect);
        std::future::pending::<anyhow::Result<()>>().await
    };
    tokio::pin!(maintain);
    let mut failures = 0u32;
    loop {
        logging::log(&format!("Connecting to {}", node.name));

        let (shutdown, stop) = tokio::sync::oneshot::channel();
        let cookie = latest.borrow().clone();
        let run = async {
            let result = client::run(&cfg, node, &cookie, stop, &mut cfg_run).await;
            (result, cfg_run.uptime())
        };
        tokio::pin!(run);
        let outcome = tokio::select! {
            _=tokio::signal::ctrl_c()=>None,
            _=term.recv()=>None,
            _=&mut supervisor=>None,
            result=&mut maintain=>{result?;break;}
            result=&mut run=>Some(result),
        };
        let Some((result, uptime)) = outcome else {
            let _ = shutdown.send(());
            let _ = tokio::time::timeout(Duration::from_secs(3), run).await;
            break;
        };
        if uptime >= Duration::from_secs(30) {
            failures = 0;
        }
        failures = failures.saturating_add(1);
        use std::hash::{BuildHasher, RandomState};
        let delay = retry_delay(failures, RandomState::new().hash_one(failures));
        let reason = result
            .err()
            .map(|e| format!("{e:#}"))
            .unwrap_or_else(|| "tunnel closed".into());
        logging::log(&format!("Disconnected: {reason}"));
        logging::log(&format!(
            "Retry #{} in {:.1}s",
            failures,
            delay.as_secs_f64()
        ));
        if !reason.contains("Wintun") && !reason.contains("wintun.dll") {
            let _ = retry.try_send(());
        }
        tokio::select! {
            _=tokio::signal::ctrl_c()=>break,
            _=term.recv()=>break,
            _=&mut supervisor=>break,
            result=&mut maintain=>{result?;break;}
            _=tokio::time::sleep(delay)=>{}
        }
    }
    // The GUI may have selected a different node while this child stopped.
    if !supervised {
        fs::create_dir_all(&dir)?;
        fs::write(state, &node.name)?;
    }
    logging::log("Disconnected");
    Ok(())
}

// Keep adjacent retry windows disjoint until the five-minute cap.
// Sample uniformly within ±5%, including jitter at the ceiling.
fn retry_delay(failures: u32, sample: u64) -> std::time::Duration {
    let base = (1000u64 << failures.saturating_sub(1).min(9)).min(300_000);
    let low = base - base / 20;
    let high = (base + base / 20).min(300_000);
    std::time::Duration::from_millis(low + sample % (high - low + 1))
}

#[test]
fn retry_grows_and_stays_bounded() {
    for attempt in 1..10 {
        assert!(retry_delay(attempt, 100 << (attempt - 1)) < retry_delay(attempt + 1, 0));
    }
    assert_eq!(retry_delay(1, 0).as_millis(), 950);
    assert_eq!(retry_delay(1, 100).as_millis(), 1050);
    assert_eq!(retry_delay(u32::MAX, 0).as_secs(), 285);
    assert_eq!(retry_delay(u32::MAX, 15000).as_secs(), 300);
}
