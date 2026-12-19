use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::{IsTerminal, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use szut_link::{logging, webvpn::Session};

pub struct Auth {
    session: Session,
    cache: Option<PathBuf>,
    identity: Option<String>,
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

pub async fn refresh_cached(dir: &Path) -> Result<()> {
    let path = dir.join("webvpn.cookie");
    if !path.try_exists()? {
        println!("EXPIRED");
        return Ok(());
    }
    let session = Session::new(Some(&fs::read_to_string(&path)?))?;
    if session.refresh().await? {
        persist(&path, &session)?;
        println!("VALID");
    } else {
        println!("EXPIRED");
    }
    Ok(())
}

pub async fn desktop(dir: &Path) -> Result<()> {
    fn ask(label: &str) -> Result<String> {
        println!("PROMPT {}", label.trim());
        std::io::stdout().flush()?;
        let mut value = String::new();
        ensure!(
            std::io::stdin().read_line(&mut value)? > 0,
            "login cancelled"
        );
        Ok(value.trim_end_matches(['\r', '\n']).to_owned())
    }
    let session = Session::new(None)?;
    session.authenticate(&ask("Email or mobile")?, ask).await?;
    persist(&dir.join("webvpn.cookie"), &session)
}

pub async fn scan(dir: &Path, gui: bool) -> Result<()> {
    use szut_link::webvpn::wechat::Event;
    let session = Session::new(None)?;
    let login = session.wechat(|event| {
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
                println!("{text}请用微信扫码并在手机上确认");
            }
            Event::Status(status) => println!("{status}"),
        }
        std::io::stdout().flush()?;
        Ok(())
    });
    if gui {
        let (tx, rx) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let _ = std::io::stdin().read_line(&mut String::new());
            let _ = tx.send(());
        });
        tokio::select! {result=login=>result?,_=rx=>anyhow::bail!("扫码已取消")}
    } else {
        login.await?;
    }
    persist(&dir.join("webvpn.cookie"), &session)?;
    println!("WebVPN 登录成功");
    Ok(())
}

impl Auth {
    pub async fn open(dir: &Path, identity: Option<String>, force: bool) -> Result<Self> {
        let path = dir.join("webvpn.cookie");
        let interactive = std::io::stdin().is_terminal();
        let mut auth = Self {
            session: Session::new(None)?,
            cache: Some(path.clone()),
            identity,
        };
        if !interactive && auth.identity.is_none() && !force {
            let mut header = String::new();
            std::io::stdin().read_line(&mut header)?;
            if !header.trim().is_empty() {
                auth.cache = None;
                auth.session = Session::new(Some(&header))?;
                ensure!(auth.session.valid().await?, "WebVPN ticket expired");
                return Ok(auth);
            }
        }
        if !force
            && auth.identity.is_none()
            && let Ok(header) = fs::read_to_string(&path)
            && let Ok(session) = Session::new(Some(&header))
            && session.valid().await?
        {
            auth.session = session;
            return Ok(auth);
        }
        auth.login().await?;
        Ok(auth)
    }

    async fn login(&mut self) -> Result<()> {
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
            .authenticate(self.identity.as_deref().unwrap(), |label| {
                Ok(rpassword::prompt_password(label)?)
            })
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

    pub async fn maintain(
        &mut self,
        interval: Duration,
        updates: tokio::sync::watch::Sender<String>,
        mut reconnect: tokio::sync::mpsc::Receiver<()>,
    ) -> Result<()> {
        let mut timer = tokio::time::interval_at(tokio::time::Instant::now() + interval, interval);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _=timer.tick()=>{},
                Some(())=reconnect.recv()=>{
                    match self.session.valid().await {
                        Ok(false)=>{self.login().await?;updates.send_replace(self.cookie()?);}
                        Ok(true)=>{},
                        Err(e)=>logging::log(&format!("WebVPN validation deferred: {e}")),
                    }
                    continue;
                }
            }
            match self.session.refresh().await {
                Ok(true) => {
                    if let Some(path) = &self.cache {
                        persist(path, &self.session)?;
                    }
                    updates.send_replace(self.cookie()?);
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
