use super::*;
fn sibling(name: &str) -> Result<PathBuf> {
    Ok(env::current_exe()?.with_file_name(format!("{name}{}", env::consts::EXE_SUFFIX)))
}
pub(super) fn cli() -> Result<Command> {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new(sibling("szut-link")?);
    cmd.creation_flags(0x08000000);
    Ok(cmd)
}
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Mode {
    Tunnel,
    Refresh,
    Login,
    Scan,
}
pub(super) enum Msg {
    Line(String),
    Done(bool),
}
pub(super) struct Task {
    pub mode: Mode,
    pub input: Option<ChildStdin>,
    pub rx: mpsc::Receiver<Msg>,
    pub cancel: mpsc::Sender<()>,
}
impl Task {
    pub fn start(mut cmd: Command, mode: Mode) -> Result<Self> {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let input = child.stdin.take();
        let stdout = child.stdout.take().unwrap();
        let stderr = child.stderr.take().unwrap();
        let (tx, rx) = mpsc::channel();
        let (cancel, stop) = mpsc::channel();
        thread::spawn(move || {
            let ok = thread::scope(|scope| {
                scope.spawn(|| {
                    for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                        let _ = tx.send(Msg::Line(line));
                    }
                });
                scope.spawn(|| {
                    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                        let _ = tx.send(Msg::Line(line));
                    }
                });
                loop {
                    match child.try_wait() {
                        Ok(Some(s)) => break s.success(),
                        Err(_) => break false,
                        _ => {}
                    }
                    if stop.recv_timeout(Duration::from_millis(120))
                        != Err(mpsc::RecvTimeoutError::Timeout)
                    {
                        let _ = child.kill();
                        let _ = child.wait();
                        break false;
                    }
                }
            });
            let _ = tx.send(Msg::Done(ok));
        });
        Ok(Self {
            mode,
            input,
            rx,
            cancel,
        })
    }
    pub fn send(&mut self, text: &str) -> Result<()> {
        let pipe = self.input.as_mut().context("输入通道已关闭")?;
        writeln!(pipe, "{text}")?;
        pipe.flush()?;
        Ok(())
    }
}
