#[cfg(feature = "webvpn")]
#[path = "client/auth.rs"]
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
            "login-ui" | "wechat-ui" | "login" | "logout" => action = arg,
            #[cfg(feature = "webvpn")]
            "--wechat" => action = "wechat".to_owned(),
            "--exit-on-eof" => supervised = true,
            "--low-latency" => bail!("--low-latency was removed; start without it"),
            "--node" => explicit = Some(args.next().context("expected node")?),
            "check" | "nodes" | "probe" => action = arg,
            "-h" | "--help" => {
                println!(
                    "szut-link [-c client.toml] [--node NAME] [check|nodes|probe]
WebVPN feature: [login [--wechat]|logout] [--login EMAIL_OR_MOBILE]"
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
        "login-ui" => return auth::desktop(&dir).await,
        "wechat-ui" | "wechat" => return auth::scan(&dir, action == "wechat-ui").await,
        "logout" => return auth::logout(&dir),
        "login" => {
            auth::Auth::open(&dir, identity, true).await?;
            println!("WebVPN session verified");
            return Ok(());
        }
        _ => {}
    }
    let state = dir.join("last-node");
    let path = match path {
        Some(p) => p,
        None => {
            let base = std::env::var_os("XDG_CONFIG_HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| {
                    PathBuf::from(
                        std::env::var_os("HOME")
                            .or_else(|| std::env::var_os("USERPROFILE"))
                            .unwrap_or_default(),
                    )
                    .join(".config")
                });
            let folder = base.join("szut-link");
            fs::create_dir_all(&folder)?;
            let p = folder.join("client.toml");
            if !p.try_exists()? {
                fs::write(&p, "[[nodes]]\nname = 'core'\naddress = '10.18.47.77'\n")?;
            }
            p
        }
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
    #[cfg(feature = "webvpn")]
    let mut auth = if node.via == client::Access::Webvpn {
        Some(auth::Auth::open(&dir, identity, false).await?)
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
    if action == "probe" {
        let rtt = client::probe(node, &cookie).await?;
        println!(
            "{} protocol handshake OK · RTT {:.2} ms",
            node.name,
            rtt.as_secs_f64() * 1000.0
        );
        return Ok(());
    }
    logging::init("szut-link");
    let mut cfg_run = client::Monitor::new(supervised);
    #[cfg(unix)]
    let mut term = signal(SignalKind::terminate())?;
    #[cfg(windows)]
    let mut term = tokio::signal::windows::ctrl_break()?;
    // The GUI owns the write end. Even an unexpected GUI exit closes the pipe.
    let supervisor = async {
        if !supervised {
            std::future::pending::<()>().await;
        }
        let (done, wait) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
            let _ = done.send(());
        });
        let _ = wait.await;
    };
    tokio::pin!(supervisor);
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
    let mut backoff = 1;
    loop {
        logging::log(&format!("Connecting to {}", node.name));
        let started = std::time::Instant::now();
        let (shutdown, stop) = tokio::sync::oneshot::channel();
        let cookie = latest.borrow().clone();
        let run = client::run(&cfg, node, &cookie, stop, &mut cfg_run);
        tokio::pin!(run);
        let interrupted = tokio::select! {
            _=tokio::signal::ctrl_c()=>true,
            _=term.recv()=>true,
            _=&mut supervisor=>true,
            result=&mut maintain=>{result?;break;}
            result=&mut run=>{
                if let Err(e)=result{logging::log(&format!("Disconnected: {e:#}"));}
                false
            }
        };
        if interrupted {
            let _ = shutdown.send(());
            let _ = tokio::time::timeout(Duration::from_secs(3), run).await;
            break;
        }
        let _ = retry.try_send(());
        if started.elapsed().as_secs() >= 30 {
            backoff = 1;
        }
        tokio::select! {
            _=tokio::signal::ctrl_c()=>break,
            _=term.recv()=>break,
            _=&mut supervisor=>break,
            result=&mut maintain=>{result?;break;}
            _=tokio::time::sleep(Duration::from_secs(backoff))=>{}
        }
        backoff = (backoff * 2).min(30);
    }
    fs::create_dir_all(&dir)?;
    fs::write(state, &node.name)?;
    logging::log("Disconnected");
    Ok(())
}
