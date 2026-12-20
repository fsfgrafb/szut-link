//! Local observations only. No extra probes or per-packet clocks.
use super::flow_log::Writer;
use std::{
    cell::Cell,
    fmt,
    time::{Duration, Instant},
};

const REPORT_INTERVAL: Duration = Duration::from_secs(10);
const LATE: Duration = Duration::from_millis(100);

// All three forwarding futures are polled on the same task.
#[derive(Default)]
pub(super) struct Drops {
    udp: Cell<u32>,
    icmp: Cell<u32>,
    wintun: Cell<u32>,
}

impl Drops {
    pub fn udp(&self) {
        self.udp.set(self.udp.get().saturating_add(1));
    }
    pub fn icmp(&self) {
        self.icmp.set(self.icmp.get().saturating_add(1));
    }
    #[cfg(windows)]
    pub fn wintun(&self) {
        self.wintun.set(self.wintun.get().saturating_add(1));
    }
    #[cfg(all(windows, test))]
    pub fn wintun_count(&self) -> u32 {
        self.wintun.get()
    }
}

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Report {
    udp: u32,
    icmp: u32,
    wintun: u32,
    outgoing: bool,
    incoming: bool,
    late: Duration,
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "警告：")?;
        if self.udp > 0 {
            write!(f, "本地发送队列丢弃了 {} 个 UDP 包。", self.udp)?;
        }
        if self.icmp > 0 {
            write!(f, "本地请求数达到上限，丢弃了 {} 个 ICMP 请求。", self.icmp)?;
        }
        if self.wintun > 0 {
            write!(
                f,
                "Wintun 写入缓冲区已满，丢弃了 {} 个 IP 包。",
                self.wintun
            )?;
        }
        if self.outgoing {
            write!(f, "连续两次采样时，本地发送队列都已满。")?;
        }
        if self.incoming {
            write!(f, "连续两次采样时，本地接收队列都已满。")?;
        }
        if !self.late.is_zero() {
            write!(f, "本地转发调度最多推迟了 {} 毫秒。", self.late.as_millis())?;
        }
        Ok(())
    }
}

pub(super) struct Diagnostics<'a> {
    writer: &'a Writer,
    drops: &'a Drops,
    report: Report,
    previous: (bool, bool),
    next: Option<Instant>,
}

impl<'a> Diagnostics<'a> {
    pub fn new(writer: &'a Writer, drops: &'a Drops) -> Self {
        Self {
            writer,
            drops,
            report: Report::default(),
            previous: (false, false),
            next: None,
        }
    }

    pub fn sample(&mut self, now: Instant, scheduled: Instant, outgoing: bool, incoming: bool) {
        // One full snapshot can be an ordinary burst or a reserved slot.
        self.report.outgoing |= outgoing && self.previous.0;
        self.report.incoming |= incoming && self.previous.1;
        self.previous = (outgoing, incoming);
        let late = now.saturating_duration_since(scheduled);
        if late >= LATE {
            self.report.late = self.report.late.max(late);
        }
        if self.next.is_none_or(|next| now >= next) && self.flush(false) {
            self.next = Some(now + REPORT_INTERVAL);
        }
    }

    fn flush(&mut self, exiting: bool) -> bool {
        self.report.udp = self.drops.udp.get();
        self.report.icmp = self.drops.icmp.get();
        self.report.wintun = self.drops.wintun.get();
        if self.report == Report::default() || !self.writer.diagnostic(self.report, exiting) {
            return false;
        }
        self.report = Report::default();
        self.drops.udp.set(0);
        self.drops.icmp.set(0);
        self.drops.wintun.set(0);
        true
    }
}

impl Drop for Diagnostics<'_> {
    fn drop(&mut self) {
        self.flush(true);
    }
}
