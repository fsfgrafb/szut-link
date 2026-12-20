use super::*;
pub(super) fn cli() -> Result<Command> {
    use std::os::windows::process::CommandExt;
    let exe = env::current_exe()?;
    #[cfg(feature = "portable")]
    let mut cmd = {
        let mut child = Command::new(exe);
        child.arg("--worker");
        child
    };
    #[cfg(not(feature = "portable"))]
    let mut cmd = Command::new(exe.with_file_name("szut-link.exe"));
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
    pub flows: logs::FlowBuffer,
    pub mode: Mode,
    pub input: Option<ChildStdin>,
    pub rx: mpsc::Receiver<Msg>,
    pub cancel: mpsc::Sender<()>,
}
impl Task {
    pub fn start(cmd: Command, mode: Mode) -> Result<Self> {
        Self::launch(cmd, mode, None)
    }
    pub fn tunnel(cmd: Command, log: PathBuf) -> Result<Self> {
        Self::launch(cmd, Mode::Tunnel, Some(log))
    }
    fn launch(mut cmd: Command, mode: Mode, log: Option<PathBuf>) -> Result<Self> {
        // Tunnel control events and STATS share one ordered pipe. Reading
        // two streams here would allow stale statistics after a disconnect.
        let flows = logs::FlowBuffer::default();
        let sink = flows.clone();
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        let input = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take().unwrap();
        let (tx, rx) = mpsc::channel();
        let (cancel, stop) = mpsc::channel();
        thread::spawn(move || {
            let ok = thread::scope(|scope| {
                if let Some(stdout) = stdout {
                    scope.spawn(|| {
                        for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                            if let Some(path) = &log {
                                sink.receive(path, &line);
                            } else {
                                let _ = tx.send(Msg::Line(line));
                            }
                        }
                    });
                }
                scope.spawn(|| {
                    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                        let _ = tx.send(Msg::Line(line));
                    }
                });
                wait(&mut child, stop).is_ok_and(|status| status.success())
            });
            let _ = tx.send(Msg::Done(ok));
        });
        Ok(Self {
            flows,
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

// Dropping the sender cancels the process too. Return only after child
// termination so callers can safely replace a login or delete its ticket.
pub(super) fn wait(
    child: &mut std::process::Child,
    stop: mpsc::Receiver<()>,
) -> std::io::Result<std::process::ExitStatus> {
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Err(_) => break,
            Ok(None) => {}
        }
        if stop.recv_timeout(Duration::from_millis(100)) != Err(mpsc::RecvTimeoutError::Timeout) {
            break;
        }
    }
    let _ = child.kill();
    child.wait()
}
