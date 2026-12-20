//! Short-lived CLI probes. Keep thread/process counts independent of the
//! length of the node list and never wait for a slow probe in the UI loop.
use super::*;
use std::{collections::VecDeque, io::Read, process::Output};

const LIMIT: usize = 4;

type Request = (usize, Instant);

struct Running {
    request: Request,
    cancel: Option<mpsc::Sender<()>>,
    worker: thread::JoinHandle<i32>,
}

#[derive(Default)]
pub(super) struct Pool {
    pending: VecDeque<Request>,
    active: Vec<Running>,
}

impl Pool {
    pub fn queue(&mut self, index: usize, started: Instant, current: bool) {
        if current {
            self.pending.push_front((index, started));
        } else {
            self.pending.push_back((index, started));
        }
    }

    pub fn cancel(&mut self, matches: impl Fn(usize) -> bool) -> Vec<Request> {
        let mut cancelled = Vec::new();
        self.pending.retain(|&request| {
            if matches(request.0) {
                cancelled.push(request);
                false
            } else {
                true
            }
        });
        for running in &mut self.active {
            if matches(running.request.0)
                && let Some(cancel) = running.cancel.take()
            {
                let _ = cancel.send(());
                cancelled.push(running.request);
            }
        }
        cancelled
    }

    pub fn idle(&self) -> bool {
        self.active.is_empty() && self.pending.is_empty()
    }

    pub fn poll(&mut self, config: &Config) -> Vec<(usize, Instant, i32)> {
        self.poll_with(|i, stop| {
            let name = config.settings.nodes[i].name.clone();
            let path = config.path.clone();
            thread::Builder::new().spawn(move || {
                cli().map_or(PROBE_FAILED, |mut cmd| {
                    cmd.arg("-c").arg(path).args(["--node", &name, "probe-ui"]);
                    probe_result(capture(cmd, stop))
                })
            })
        })
    }

    fn poll_with(
        &mut self,
        mut spawn: impl FnMut(usize, mpsc::Receiver<()>) -> std::io::Result<thread::JoinHandle<i32>>,
    ) -> Vec<(usize, Instant, i32)> {
        let mut results = Vec::new();
        for i in (0..self.active.len()).rev() {
            if self.active[i].worker.is_finished() {
                let job = self.active.swap_remove(i);
                let (i, started) = job.request;
                let ms = job.worker.join().unwrap_or(PROBE_FAILED);
                if job.cancel.is_some() {
                    results.push((i, started, ms));
                }
            }
        }
        while self.active.len() < LIMIT {
            let Some((i, started)) = self.pending.pop_front() else {
                break;
            };
            let (cancel, stop) = mpsc::channel();
            match spawn(i, stop) {
                Ok(worker) => self.active.push(Running {
                    request: (i, started),
                    cancel: Some(cancel),
                    worker,
                }),
                Err(_) => results.push((i, started, PROBE_FAILED)),
            }
        }
        results
    }
}

fn capture(mut cmd: Command, stop: mpsc::Receiver<()>) -> std::io::Result<Output> {
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    // Consume both pipes while waiting, including potentially long parser errors.
    let status = thread::scope(|s| {
        s.spawn(|| stdout.read_to_end(&mut out));
        s.spawn(|| stderr.read_to_end(&mut err));
        process::wait(&mut child, stop)
    })?;
    Ok(Output {
        status,
        stdout: out,
        stderr: err,
    })
}

#[test]
fn selected_probe_has_priority_and_cancelled_workers_are_reaped() {
    let mut pool = Pool::default();
    for i in 0..100 {
        pool.queue(i, Instant::now(), i == 99);
    }
    let mut created = Vec::new();
    let results = pool.poll_with(|i, stop| {
        created.push(i);
        thread::Builder::new().spawn(move || {
            let _ = stop.recv();
            PROBE_FAILED
        })
    });
    assert!(results.is_empty());
    assert_eq!(created.len(), LIMIT);
    assert_eq!(created[0], 99);
    assert_eq!(pool.cancel(|i| i != 99).len(), 99);
    assert_eq!(pool.cancel(|_| true).len(), 1);
    let start = Instant::now();
    while !pool.idle() {
        assert!(pool.poll_with(|_, _| panic!("cancelled")).is_empty());
        assert!(start.elapsed() < Duration::from_secs(5));
        thread::yield_now();
    }
}
