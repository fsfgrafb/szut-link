//! Only lifecycle changes reach the writer. Never format or wait for I/O on
//! the forwarding worker, even if the desktop or its log directory stalls.
use super::{HashMap, SocketAddr, TCP, UDP};
use std::{
    fmt::Write as _,
    io::Write as _,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

struct Flow {
    protocol: u8,
    target: SocketAddr,
    pending: Option<Instant>,
}

#[derive(Debug, PartialEq)]
enum Change {
    Open,
    Closed,
    Failed,
    Aborted,
}

struct Event(SystemTime, u8, SocketAddr, Change);

pub(super) struct Writer {
    tx: Option<mpsc::SyncSender<Event>>,
    dropped: Arc<AtomicUsize>,
    finished: mpsc::Receiver<()>,
}

impl Writer {
    pub fn new(desktop: bool) -> Self {
        let (tx, rx) = mpsc::sync_channel(8192);
        let dropped = Arc::new(AtomicUsize::new(0));
        let counter = dropped.clone();
        let (done, finished) = mpsc::channel();
        if thread::Builder::new()
            .name("flow-log".into())
            .spawn(move || {
                write_batches(rx, &counter, |batch| {
                    if desktop {
                        // One line per batch on stdout, separate from the control pipe.
                        let _ = writeln!(std::io::stdout().lock(), "{}", batch.replace('\n', "\t"));
                    } else {
                        crate::logging::flow_batch(batch);
                    }
                });
                let _ = done.send(());
            })
            .is_err()
        {
            crate::logging::log("Cannot start flow log writer");
        }
        Self {
            tx: Some(tx),
            dropped,
            finished,
        }
    }

    pub fn session(&self) -> Journal {
        Journal {
            flows: HashMap::new(),
            tx: self.tx.as_ref().unwrap().clone(),
            dropped: self.dropped.clone(),
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        // A blocked output pipe cannot hold up a reconnect. Only wait at exit.
        self.tx.take();
        let _ = self.finished.recv_timeout(Duration::from_millis(500));
    }
}

pub(super) struct Journal {
    flows: HashMap<u32, Flow>,
    tx: mpsc::SyncSender<Event>,
    dropped: Arc<AtomicUsize>,
}

impl Journal {
    pub fn pending(&mut self, id: u32, protocol: u8, target: SocketAddr) {
        self.flows.insert(
            id,
            Flow {
                protocol,
                target,
                pending: Some(Instant::now()),
            },
        );
    }

    pub fn timed_out(&self, id: u32, timeout: Duration) -> bool {
        self.flows
            .get(&id)
            .and_then(|f| f.pending)
            .is_some_and(|at| at.elapsed() >= timeout)
    }

    pub fn ready(&mut self, id: u32) {
        if let Some(f) = self.flows.get_mut(&id)
            && f.pending.take().is_some()
        {
            let event = Event(SystemTime::now(), f.protocol, f.target, Change::Open);
            self.emit(event);
        }
    }

    pub fn end(&mut self, id: u32, aborted: bool) {
        if let Some(f) = self.flows.remove(&id) {
            self.finish(f, aborted);
        }
    }

    fn finish(&self, f: Flow, aborted: bool) {
        let state = if f.pending.is_some() {
            Change::Failed
        } else if aborted {
            Change::Aborted
        } else {
            Change::Closed
        };
        self.emit(Event(SystemTime::now(), f.protocol, f.target, state));
    }

    fn emit(&self, event: Event) {
        if self.tx.try_send(event).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl Drop for Journal {
    fn drop(&mut self) {
        for f in std::mem::take(&mut self.flows).into_values() {
            self.finish(f, false);
        }
    }
}

fn write_batches(rx: mpsc::Receiver<Event>, dropped: &AtomicUsize, mut output: impl FnMut(&str)) {
    let mut batch = String::new();
    while let Ok(first) = rx.recv() {
        let deadline = Instant::now() + Duration::from_millis(40);
        batch.clear();
        let mut next = Some(first);
        while let Some(Event(at, proto, target, state)) = next {
            let stamp = chrono::DateTime::<chrono::Local>::from(at);
            let protocol = match proto {
                TCP => "TCP",
                UDP => "UDP",
                _ => unreachable!("only TCP and UDP flows are tracked"),
            };
            let change = match state {
                Change::Open => "建立",
                Change::Closed => "断开",
                Change::Failed => "连接失败",
                Change::Aborted => "异常断开",
            };
            let _ = writeln!(
                batch,
                "{}  {protocol} {change} {target}",
                stamp.format("%F %T")
            );
            if batch.len() >= 16384 || Instant::now() >= deadline {
                break;
            }
            next = rx
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .ok();
        }
        let missed = dropped.swap(0, Ordering::Relaxed);
        if missed > 0 {
            let _ = writeln!(
                batch,
                "{}  警告：日志队列已满，省略 {missed} 条记录",
                chrono::Local::now().format("%F %T")
            );
        }
        output(batch.trim_end());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capture(limit: usize) -> (Journal, mpsc::Receiver<Event>) {
        let (tx, rx) = mpsc::sync_channel(limit);
        (
            Journal {
                flows: HashMap::new(),
                tx,
                dropped: Arc::default(),
            },
            rx,
        )
    }

    #[test]
    fn only_confirmed_flows_open_and_each_ends_once() {
        let (mut log, rx) = capture(32);
        let target = "192.0.2.5:22".parse().unwrap();
        for proto in [TCP, UDP] {
            log.ready(999); // tunnel health probe
            log.pending(1, proto, target);
            assert!(log.timed_out(1, Duration::ZERO));
            log.end(1, true);
            log.ready(1);
            log.pending(2, proto, target);
            log.ready(2);
            log.ready(2);
            assert!(!log.timed_out(2, Duration::ZERO));
            log.end(2, false);
            log.end(2, false);
            log.pending(3, proto, target);
            log.ready(3);
            log.end(3, true);
            for change in [
                Change::Failed,
                Change::Open,
                Change::Closed,
                Change::Open,
                Change::Aborted,
            ] {
                let Event(_, kind, addr, state) = rx.try_recv().unwrap();
                assert_eq!((kind, addr, state), (proto, target, change));
            }
            assert!(rx.try_recv().is_err());
        }
        log.pending(4, TCP, target);
        log.ready(4);
        log.pending(5, UDP, target);
        drop(log);
        let mut output = String::new();
        write_batches(rx, &AtomicUsize::new(0), |s| output.push_str(s));
        assert!(output.contains("TCP 建立 192.0.2.5:22"));
        assert!(output.contains("TCP 断开 192.0.2.5:22"));
        assert!(output.contains("UDP 连接失败 192.0.2.5:22"));
    }

    #[test]
    fn stalled_writer_does_not_block_a_burst() {
        let (mut log, rx) = capture(8);
        let dropped = log.dropped.clone();
        let dest = "192.0.2.2:53".parse().unwrap();
        for id in 1..=10_000 {
            log.pending(id, UDP, dest);
            log.ready(id);
            log.end(id, false);
        }
        assert!(log.flows.is_empty());
        assert_eq!(dropped.load(Ordering::Relaxed), 19_992);
        drop(log);
        let mut output = String::new();
        write_batches(rx, &dropped, |s| output.push_str(s));
        assert!(output.contains("省略 19992 条记录"));
    }
}
