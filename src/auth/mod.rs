use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::{IsTerminal, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use szut_link::{
    logging,
    webvpn::{ACTIVATION_PROMPT, CodeSource, Session},
};

pub struct Auth {
    session: Session,
    cache: Option<PathBuf>,
    identity: Option<String>,
    supervised: bool,
}

#[derive(Clone, Copy, PartialEq)]
pub enum Mode {
    Login,
    Auto,
    Supervised,
}

// The GUI owns login. Its EOF watcher is the sole reader of stdin. Even
// IsTerminal on a Windows pipe may block behind an outstanding read.
fn missing_session(invalid: bool) -> anyhow::Error {
    eprintln!("{}", if invalid { "INVALID" } else { "EXPIRED" });
    anyhow::anyhow!("WebVPN login required")
}

fn persist(path: &Path, session: &Session) -> Result<()> {
    fs::create_dir_all(path.parent().context("missing state directory")?)?;
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut options = fs::OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.write(true).create_new(true).open(&temp)?;
    let save = || -> Result<()> {
        (&file).write_all(session.cookie()?.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temp, path)?;
        Ok(())
    };
    let result = save();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

// A full refresh starts with valid(), so it also covers a queued or slow
// reconnect check. Do not let a stalled check push back the refresh deadline.
async fn validate_before_tick(
    timer: &mut tokio::time::Interval,
    reconnect: &mut tokio::sync::mpsc::Receiver<()>,
    validate: impl Future<Output = Result<bool>>,
) -> Option<Result<bool>> {
    tokio::select! {
        biased;
        _ = timer.tick() => {
            let _ = reconnect.try_recv();
            None
        }
        Some(result) = async {
            reconnect.recv().await?;
            Some(validate.await)
        } => Some(result),
    }
}

pub async fn refresh_cached(dir: &Path) -> Result<()> {
    let path = dir.join("webvpn.cookie");
    let cached = match fs::read_to_string(&path) {
        Ok(raw) if Session::valid_header(&raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            println!("EXPIRED");
            return Ok(());
        }
        Err(e) if e.kind() != std::io::ErrorKind::InvalidData => return Err(e.into()),
        _ => {
            println!("INVALID");
            return Ok(());
        }
    };
    let session = Session::new(Some(&cached))?;
    if session.refresh().await? {
        if session.cookie()? != cached {
            persist(&path, &session)?;
        }
        println!("VALID");
    } else {
        println!("EXPIRED");
    }
    Ok(())
}

pub async fn desktop(dir: &Path, source: CodeSource) -> Result<()> {
    fn ask(label: &str) -> Result<String> {
        let step = match label {
            "Email or mobile" => "ACCOUNT",
            ACTIVATION_PROMPT => "PASSWORD",
            "Existing verification code: " => "EXISTING",
            _ => "CODE",
        };
        println!("PROMPT {step}");
        std::io::stdout().flush()?;
        let mut value = String::new();
        ensure!(
            std::io::stdin().read_line(&mut value)? > 0,
            "login cancelled"
        );
        Ok(value.trim_end_matches(['\r', '\n']).to_owned())
    }
    let session = Session::new(None)?;
    session
        .authenticate(&ask("Email or mobile")?, source, ask)
        .await?;
    persist(&dir.join("webvpn.cookie"), &session)
}

pub async fn scan(
    dir: &Path,
    provider: szut_link::webvpn::scan::Provider,
    gui: bool,
) -> Result<()> {
    use szut_link::webvpn::scan::Event;
    let session = Session::new(None)?;
    let (approve, approval) = std::sync::mpsc::sync_channel(1);
    let notify = |event: Event<'_>| {
        match event {
            Event::Image { side, bits } if gui => println!("QR {side} {bits}"),
            Event::Image { side, bits } => {
                let dark = |x: usize, y: usize| bits.as_bytes().get(y * side + x) == Some(&b'1');
                let mut text = String::new();
                for y in (0..side).step_by(2) {
                    text.push_str("\x1b[30;107m");
                    for x in 0..side {
                        text.push(match (dark(x, y), dark(x, y + 1)) {
                            (true, true) => '█',
                            (true, false) => '▀',
                            (false, true) => '▄',
                            _ => ' ',
                        });
                    }
                    text.push_str("\x1b[0m\n");
                }
                println!("{text}请用{}扫码并在手机上确认", provider.label());
            }
            Event::Scanned if gui => println!("SCANNED"),
            Event::Verifying if gui => {
                // Only the currently displayed QR may commit a session. The
                // GUI drops stdin on refresh, cancel, or provider change.
                println!("SCAN_VERIFYING");
                std::io::stdout().flush()?;
                approval
                    .recv_timeout(Duration::from_secs(10))
                    .context("扫码已取消")?;
            }
            Event::Expired if gui => println!("SCAN_WAITING"),
            Event::Scanned => println!("已扫码，请在手机上确认"),
            Event::Verifying => println!("正在验证 WebVPN 会话"),
            Event::Expired => println!("二维码已过期"),
        }
        std::io::stdout().flush()?;
        Ok(())
    };
    if gui {
        let login = session.scan_until_cancelled(provider, notify);
        let (tx, rx) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            if std::io::stdin().read_line(&mut line).is_ok() && line.trim() == "VERIFY" {
                let _ = approve.send(());
                let _ = std::io::stdin().read_line(&mut String::new());
            }
            let _ = tx.send(());
        });
        tokio::select! {result=login=>result?,_=rx=>anyhow::bail!("扫码已取消")}
    } else {
        session.scan(provider, notify).await?;
    }
    persist(&dir.join("webvpn.cookie"), &session)?;
    println!("WebVPN 登录成功");
    Ok(())
}

pub fn read_header() -> Result<Option<String>> {
    if std::io::stdin().is_terminal() {
        return Ok(None);
    }
    let mut header = String::new();
    std::io::stdin().read_line(&mut header)?;
    Ok((!header.trim().is_empty()).then_some(header))
}

impl Auth {
    pub async fn open(
        dir: &Path,
        identity: Option<String>,
        mode: Mode,
        header: Option<String>,
    ) -> Result<Self> {
        let path = dir.join("webvpn.cookie");
        let mut auth = Self {
            session: Session::new(None)?,
            cache: Some(path.clone()),
            identity,
            supervised: mode == Mode::Supervised,
        };
        if let Some(header) = header {
            auth.cache = None;
            auth.session = Session::new(Some(&header))?;
            ensure!(auth.session.valid().await?, "WebVPN ticket expired");
            return Ok(auth);
        }
        if mode != Mode::Login && auth.identity.is_none() {
            match fs::read_to_string(&path) {
                Ok(header) if Session::valid_header(&header) => {
                    let session = Session::new(Some(&header))?;
                    if session.valid().await? {
                        auth.session = session;
                        return Ok(auth);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) if e.kind() != std::io::ErrorKind::InvalidData => return Err(e.into()),
                _ if auth.supervised => return Err(missing_session(true)),
                _ => {}
            }
        }
        auth.login().await?;
        Ok(auth)
    }

    async fn login(&mut self) -> Result<()> {
        if self.supervised {
            return Err(missing_session(false));
        }
        ensure!(
            std::io::stdin().is_terminal(),
            "WebVPN session expired. Run szut-link login in a terminal"
        );
        if self.identity.is_none() {
            eprint!("Email or mobile: ");
            std::io::stderr().flush()?;
            let mut value = String::new();
            std::io::stdin().read_line(&mut value)?;
            self.identity = Some(value.trim().to_owned());
        }
        let session = Session::new(None)?;
        session
            .authenticate(
                self.identity.as_deref().unwrap(),
                CodeSource::Request,
                |label| Ok(rpassword::prompt_password(label)?),
            )
            .await?;
        if let Some(path) = &self.cache {
            persist(path, &session)?;
        }
        self.session = session;
        Ok(())
    }

    pub fn cookie(&self) -> Result<String> {
        self.session.cookie()
    }

    fn publish_ticket(&self, updates: &tokio::sync::watch::Sender<String>) -> Result<()> {
        let cookie = self.cookie()?;
        if *updates.borrow() != cookie {
            if let Some(path) = &self.cache {
                persist(path, &self.session)?;
            }
            updates.send_replace(cookie);
        }
        Ok(())
    }

    pub async fn maintain(
        &mut self,
        interval: Duration,
        updates: tokio::sync::watch::Sender<String>,
        mut reconnect: tokio::sync::mpsc::Receiver<()>,
    ) -> Result<()> {
        // Opening the session can rotate the ticket before the watch channel
        // is created. Only the tunnel (never a short-lived probe) commits it.
        if let Some(path) = &self.cache
            && let Ok(cached) = fs::read_to_string(path)
            && cached != self.cookie()?
        {
            persist(path, &self.session)?;
        }
        let mut timer = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            if let Some(result) =
                validate_before_tick(&mut timer, &mut reconnect, self.session.valid()).await
            {
                match result {
                    Ok(false) => {
                        self.login().await?;
                        updates.send_replace(self.cookie()?);
                    }
                    Ok(true) => self.publish_ticket(&updates)?,
                    Err(e) => logging::log(&format!("WebVPN validation deferred: {e}")),
                }
                continue;
            }
            match self.session.refresh().await {
                Ok(true) => {
                    self.publish_ticket(&updates)?;
                    logging::log("WebVPN session refreshed");
                }
                Ok(false) => {
                    logging::log("WebVPN session expired");
                    self.login().await?;
                    updates.send_replace(self.cookie()?);
                }
                Err(error) => logging::log(&format!("WebVPN refresh deferred: {error}")),
            }
        }
    }
}

pub fn logout(dir: &Path) -> Result<()> {
    match fs::remove_file(dir.join("webvpn.cookie")) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        sync::{mpsc, watch},
        time::{Instant, interval_at, timeout},
    };

    #[tokio::test]
    async fn refresh_deadline_survives_slow_reconnect_during_backoff() {
        let (retry, mut reconnect) = mpsc::channel(1);
        let period = Duration::from_millis(10);
        let mut timer = interval_at(Instant::now() + period, period);
        retry.try_send(()).unwrap();
        let check = validate_before_tick(&mut timer, &mut reconnect, std::future::pending());
        assert!(
            timeout(Duration::from_secs(2), check)
                .await
                .unwrap()
                .is_none()
        );
        assert!(reconnect.is_empty());
    }

    #[test]
    fn publish_only_rotated_ticket() -> Result<()> {
        let dir =
            std::env::temp_dir().join(format!("szut-link-auth-{:x}", getrandom::u64().unwrap()));
        fs::create_dir(&dir)?;
        let path = dir.join("mock.cookie");
        let rotated = "wengine_vpn_ticketwebvpn_szut_edu_cn=rotated";
        let auth = Auth {
            session: Session::new(Some(rotated))?,
            cache: Some(path.clone()),
            identity: None,
            supervised: false,
        };
        let (updates, mut latest) = watch::channel("initial".to_owned());
        auth.publish_ticket(&updates)?;
        assert_eq!(*latest.borrow_and_update(), rotated);
        assert_eq!(fs::read_to_string(&path)?, rotated);
        fs::remove_file(&path)?;
        auth.publish_ticket(&updates)?;
        assert!(!latest.has_changed()?);
        assert!(!path.try_exists()?);
        fs::remove_dir(dir)?;
        Ok(())
    }
}
