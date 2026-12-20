//! Reuse one CLI process while the home page is visible. Each measurement
//! gets a separate connection, independent of the forwarding stream.
use super::*;
use std::collections::VecDeque;
use szut_link::config::client::PROBE_LIMIT;

// NodeRow only animates while an initial measurement is outstanding.
const NO_DIRECT_PROBE: i32 = -5;
const PROBE_FAILED: i32 = -4;
pub(super) const UNMEASURED: i32 = -3;
pub(super) const TIMED_OUT: i32 = -2;
pub(super) const MEASURING: i32 = -1;

#[derive(Default, Clone)]
pub(super) struct ProbeState {
    pub(super) started: Option<Instant>,
    pub(super) next: Option<Instant>,
}

impl ProbeState {
    fn begin(&mut self, selected: bool, opening: bool, now: Instant) -> bool {
        if self.started.is_some()
            || (!selected && !opening)
            || (selected && self.next.is_some_and(|due| now < due))
        {
            return false;
        }
        self.started = Some(now);
        self.next = None;
        true
    }

    pub(super) fn measured(&mut self, now: Instant, interval_secs: u64) {
        self.next = now.checked_add(Duration::from_secs(interval_secs));
    }

    fn finish(&mut self, started: Instant, now: Instant, interval_secs: u64) -> bool {
        // Discard a reply from a previous login or a superseded tunnel.
        if self.started != Some(started) {
            return false;
        }
        self.started = None;
        // Ignore a superseded result within the current refresh period.
        if self.next.is_some_and(|due| now < due) {
            return false;
        }
        self.measured(now, interval_secs);
        true
    }
}

fn probe_result(value: &str) -> i32 {
    match value {
        "route" => NO_DIRECT_PROBE,
        "timeout" => TIMED_OUT,
        _ => value
            .parse()
            .ok()
            .filter(|&ms| ms >= 0)
            .unwrap_or(PROBE_FAILED),
    }
}

type Request = (usize, Instant);

// Keep process startup and both pipes off the UI thread. While idle the two
// threads block on their channels, with no timer or extra network activity.
struct Worker {
    tx: mpsc::Sender<String>,
    rx: mpsc::Receiver<(u64, i32)>,
    thread: thread::JoinHandle<()>,
}

impl Worker {
    fn start(config: &Config) -> Result<Self> {
        let mut cmd = cli()?;
        cmd.arg("-c")
            .arg(&config.path)
            .arg("probe-worker")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let (tx, requests) = mpsc::channel::<String>();
        let (replies, rx) = mpsc::channel();
        let thread = thread::Builder::new().spawn(move || {
            let Ok(mut child) = cmd.spawn() else { return };
            let mut input = child.stdin.take().unwrap();
            let output = child.stdout.take().unwrap();
            thread::scope(|scope| {
                scope.spawn(move || {
                    for line in BufReader::new(output).lines().map_while(Result::ok) {
                        let Some((id, value)) = line.split_once(' ') else {
                            break;
                        };
                        let Ok(id) = id.parse() else { break };
                        if replies.send((id, probe_result(value))).is_err() {
                            break;
                        }
                    }
                });
                for request in requests {
                    if writeln!(input, "{request}").is_err() {
                        break;
                    }
                }
                drop(input);
                let _ = child.kill();
                let _ = child.wait();
            });
        })?;
        Ok(Self { tx, rx, thread })
    }
}

#[derive(Default)]
pub(super) struct Pool {
    pending: VecDeque<Request>,
    active: Vec<(u64, Request)>,
    next_id: u64,
    worker: Option<Worker>,
    retiring: Vec<thread::JoinHandle<()>>,
}

impl Pool {
    fn queue(&mut self, index: usize, started: Instant, current: bool) {
        if current {
            self.pending.push_front((index, started));
        } else {
            self.pending.push_back((index, started));
        }
    }

    fn stop(&mut self) {
        if let Some(worker) = self.worker.take() {
            self.retiring.push(worker.thread);
        }
    }

    pub fn cancel(&mut self, keep: Option<usize>) -> Vec<Request> {
        let mut cancelled = Vec::new();
        self.pending.retain(|&request| {
            if keep == Some(request.0) {
                return true;
            }
            cancelled.push(request);
            false
        });
        if keep.is_none() {
            self.stop();
        }
        self.active.retain(|&(id, request)| {
            if keep == Some(request.0) {
                return true;
            }
            if let Some(worker) = &self.worker {
                let _ = worker.tx.send(format!("cancel {id}"));
            }
            cancelled.push(request);
            false
        });
        cancelled
    }

    pub fn idle(&self) -> bool {
        self.active.is_empty() && self.pending.is_empty() && self.retiring.is_empty()
    }

    fn poll(&mut self, config: &Config) -> Vec<(usize, Instant, i32)> {
        self.poll_with(|| Worker::start(config))
    }

    fn poll_with(&mut self, spawn: impl FnOnce() -> Result<Worker>) -> Vec<(usize, Instant, i32)> {
        self.retiring.retain(|t| !t.is_finished());
        let mut results = Vec::new();
        while let Some(worker) = &self.worker {
            match worker.rx.try_recv() {
                Ok((id, ms)) => {
                    // A cancelled request can finish while its cancellation is in flight.
                    if let Some(slot) = self.active.iter().position(|r| r.0 == id) {
                        let (_, (i, started)) = self.active.swap_remove(slot);
                        results.push((i, started, ms));
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.stop();
                    results.extend(
                        self.active
                            .drain(..)
                            .map(|(_, (i, t))| (i, t, PROBE_FAILED)),
                    );
                }
            }
        }
        if self.worker.is_none() && !self.pending.is_empty() {
            self.worker = spawn().ok();
        }
        while self.active.len() < PROBE_LIMIT {
            let Some((i, started)) = self.pending.pop_front() else {
                break;
            };
            self.next_id = self.next_id.wrapping_add(1);
            let id = self.next_id;
            if self
                .worker
                .as_ref()
                .is_some_and(|w| w.tx.send(format!("{id} {i}")).is_ok())
            {
                self.active.push((id, (i, started)));
            } else {
                results.push((i, started, PROBE_FAILED));
            }
        }
        results
    }
}

impl App {
    fn probe_view_visible(&self, w: &Desktop) -> bool {
        self.visible && w.get_page() == 0 && !w.window().is_minimized()
    }

    pub(super) fn probe(&mut self, w: &Desktop, opening: bool) {
        if self.exit
            || self.signing_out.is_some()
            || self.probe_config_stale
            || !self.probe_view_visible(w)
            || (!opening && w.get_login())
        {
            return;
        }
        let mut checked = false;
        let range = if opening {
            0..self.peers.len()
        } else {
            self.index..(self.index + 1).min(self.peers.len())
        };
        for i in range {
            if self.cfg.settings.nodes[i].via == config::Access::Webvpn && !self.session {
                continue;
            }
            let selected = i == self.index;
            let started = Instant::now();
            if !self.probes[i].begin(selected, opening, started) {
                continue;
            }
            if !checked {
                if let Err(err) = self.cfg.check_current() {
                    self.probe_config_stale = true;
                    self.probe_pool.cancel(None);
                    self.probes.fill(ProbeState::default());
                    for j in 0..self.peers.len() {
                        if self.peers[j].latency == MEASURING || j == i {
                            self.latency(w, j, PROBE_FAILED);
                        }
                    }
                    self.log(w, &err.to_string());
                    return;
                }
                checked = true;
            }
            if !selected || self.peers[i].latency < 0 {
                self.latency(w, i, MEASURING);
            }
            self.probe_pool.queue(i, started, selected);
        }
    }
    pub(super) fn cancel_probes(&mut self, w: &Desktop, all: bool) {
        for (i, started) in self.probe_pool.cancel((!all).then_some(self.index)) {
            if self.probes[i].started == Some(started) {
                self.probes[i].started = None;
                if self.peers[i].latency == MEASURING {
                    self.latency(w, i, UNMEASURED);
                }
            }
        }
    }
    pub(super) fn poll_probes(&mut self, w: &Desktop) {
        if self.probe_pool.idle() && self.probe_pool.worker.is_none() {
            return;
        }
        let hidden = !self.probe_view_visible(w);
        if hidden || !w.get_expanded() {
            self.cancel_probes(w, hidden || w.get_login());
        }
        if self.probe_pool.idle() {
            return;
        }
        for (i, started, ms) in self.probe_pool.poll(&self.cfg) {
            if self.probes[i].finish(
                started,
                Instant::now(),
                self.cfg.settings.probe_interval_secs,
            ) && (!w.get_login() || self.cfg.settings.nodes[i].via == config::Access::Direct)
            {
                self.latency(w, i, ms);
            }
        }
    }
    pub(super) fn latency(&mut self, w: &Desktop, i: usize, ms: i32) {
        if self.peers[i].latency == ms {
            return;
        }
        self.peers[i].latency = ms;
        w.get_peers().set_row_data(i, self.peers[i].clone());
        if i == self.index {
            w.set_current(self.peers[i].clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_worker_reuses_the_process_and_rejects_cancelled_replies() {
        let mut pool = Pool::default();
        let now = Instant::now();
        for i in 0..100 {
            pool.queue(i, now, i == 99);
        }
        let (tx, requests) = mpsc::channel();
        let (replies, rx) = mpsc::channel();
        assert!(
            pool.poll_with(|| Ok(Worker {
                tx,
                rx,
                thread: thread::spawn(|| {})
            }))
            .is_empty()
        );
        assert_eq!(
            requests.try_iter().collect::<Vec<_>>(),
            ["1 99", "2 0", "3 1", "4 2"]
        );
        assert_eq!(pool.cancel(Some(99)).len(), 99);
        assert_eq!(requests.try_iter().count(), PROBE_LIMIT - 1);
        replies.send((2, 888)).unwrap();
        replies.send((1, 22)).unwrap();
        assert_eq!(pool.poll_with(|| panic!("respawned")), [(99, now, 22)]);
        assert!(pool.idle());
        pool.queue(0, now, true);
        assert!(pool.poll_with(|| panic!("respawned")).is_empty());
        assert_eq!(requests.try_recv().unwrap(), "5 0");
        replies.send((2, 999)).unwrap();
        replies.send((5, 17)).unwrap();
        assert_eq!(pool.poll_with(|| panic!("respawned")), [(0, now, 17)]);
        pool.cancel(None);
        assert!(requests.recv().is_err());
        assert!(pool.worker.is_none());
    }

    #[test]
    fn only_real_timeouts_are_displayed_as_such() {
        assert_eq!(probe_result("3"), 3);
        assert_eq!(probe_result("timeout"), TIMED_OUT);
        assert_eq!(probe_result("route"), NO_DIRECT_PROBE);
        for invalid in ["failed", "-2", "", "unexpected"] {
            assert_eq!(probe_result(invalid), PROBE_FAILED);
        }
    }

    #[test]
    fn selected_refreshes_without_opening_and_does_not_overlap() {
        let mut state = ProbeState::default();
        let now = Instant::now();
        assert!(state.begin(true, false, now));
        assert!(!state.begin(true, true, now));
        assert!(state.finish(now, now, 5));
        assert!(!state.begin(true, true, now));
        assert!(state.begin(true, false, now + Duration::from_secs(5)));
    }

    #[test]
    fn old_probe_cannot_finish_a_new_measurement_after_login() {
        let mut state = ProbeState::default();
        let previous = Instant::now();
        let current = previous + Duration::from_secs(1);
        assert!(state.begin(true, false, current));
        assert!(!state.finish(previous, current, 5));
        assert!(!state.begin(true, false, current));
        assert!(state.finish(current, current, 5));
    }

    #[test]
    fn other_nodes_only_probe_on_open_and_ignore_superseded_results() {
        let mut state = ProbeState::default();
        let now = Instant::now();
        assert!(!state.begin(false, false, now));
        assert!(state.begin(false, true, now));
        assert!(!state.begin(true, false, now));
        state.measured(now, 5);
        assert!(!state.finish(now, now, 5));
        assert!(!state.begin(false, false, now + Duration::from_secs(10)));
    }
}
