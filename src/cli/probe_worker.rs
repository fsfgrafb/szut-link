//! The GUI owns stdin. Each "id index" starts a fresh, independent WebSocket,
//! "cancel id" drops one measurement, and EOF drops the whole batch.
use anyhow::{Context, Result, ensure};
use futures_util::{StreamExt, future::abortable, stream::FuturesUnordered};
use std::{
    collections::HashMap,
    io::{BufRead, Write},
    path::Path,
    time::Duration,
};
use szut_link::{client, config::client::PROBE_LIMIT};

async fn measure(node: &client::Node, _dir: &Path) -> Result<Duration> {
    // Never refresh or retain a session. The tunnel/GUI may renew it between probes.
    #[cfg(feature = "webvpn")]
    let cookie = if node.via == client::Access::Webvpn {
        let cached = std::fs::read_to_string(_dir.join("webvpn.cookie"))?;
        szut_link::webvpn::ticket(&cached)?
    } else {
        String::new()
    };
    #[cfg(not(feature = "webvpn"))]
    let cookie = String::new();
    client::probe(node, &cookie).await
}

fn status(error: &anyhow::Error) -> &'static str {
    if error.is::<tokio::time::error::Elapsed>()
        || error.chain().any(|cause| {
            cause
                .downcast_ref::<std::io::Error>()
                .is_some_and(|e| e.kind() == std::io::ErrorKind::TimedOut)
        })
    {
        "timeout"
    } else if error.to_string() == "direct probe would use active tunnel" {
        "route"
    } else {
        "failed"
    }
}

pub(super) async fn run(cfg: &client::Config, dir: &Path) -> Result<()> {
    let (tx, mut input) = tokio::sync::mpsc::channel(PROBE_LIMIT * 2);
    std::thread::Builder::new().spawn(move || {
        for line in std::io::stdin().lock().lines().map_while(Result::ok) {
            if tx.blocking_send(line).is_err() {
                break;
            }
        }
    })?;
    let mut pending = HashMap::<u64, futures_util::future::AbortHandle>::new();
    let mut tasks = FuturesUnordered::new();
    let limit = Duration::from_secs(cfg.probe_timeout_secs);
    loop {
        tokio::select! {
            biased;
            Some(result) = tasks.next(), if !tasks.is_empty() => {
                // Poll aborted futures before accepting replacement work.
                if let Ok((id, value)) = result {
                    pending.remove(&id);
                    writeln!(std::io::stdout().lock(), "{id} {value}")?;
                }
            }
            line = input.recv() => {
                let Some(line) = line else {return Ok(())};
                let (op, arg) = line.split_once(' ').context("expected probe request")?;
                if op == "cancel" {
                    if let Some(abort) = pending.remove(&arg.parse::<u64>()?) {
                        abort.abort();
                    }
                    continue;
                }
                let id = op.parse::<u64>()?;
                let node = cfg.nodes.get(arg.parse::<usize>()?).context("unknown node")?;
                ensure!(pending.len() < PROBE_LIMIT && !pending.contains_key(&id), "unexpected probe");
                let (probe, abort) = abortable(async move {
                    let value = match tokio::time::timeout(limit, measure(node, dir)).await {
                        Ok(Ok(rtt)) => (rtt.as_secs_f64() * 1000.).round().to_string(),
                        Ok(Err(e)) => status(&e).into(),
                        Err(_) => "timeout".into(),
                    };
                    (id, value)
                });
                pending.insert(id, abort);
                tasks.push(probe);
            }
        }
    }
}
