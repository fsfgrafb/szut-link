//! Proxy Pongs cover the WebSocket hop. Only node protocol frames prove
//! that the forwarding loop on the other side is still making progress.
use super::{Config, Duration, Result, Stamp, ensure};
use std::time::Instant;

pub(super) struct Health {
    last_ping: Stamp,
    waiting_pong: bool,
    last_probe: Stamp,
    probe: Option<u32>,
    misses: u32,
    saw_node: bool,
}

impl Health {
    pub fn new(now: Instant) -> Self {
        Self {
            last_ping: Stamp::new(now.into()),
            waiting_pong: false,
            last_probe: Stamp::new(now.into()),
            probe: None,
            misses: 0,
            saw_node: false,
        }
    }

    pub fn ping_due(&mut self, cfg: &Config, now: Instant) -> Result<Option<Stamp>> {
        let Some(&sent) = self.last_ping.get() else {
            return Ok(None);
        };
        let elapsed = now.duration_since(sent).as_secs();
        if self.waiting_pong {
            ensure!(elapsed < cfg.pong_timeout_secs, "Pong timeout");
            return Ok(None);
        }
        if elapsed < cfg.ping_interval_secs {
            return Ok(None);
        }
        self.waiting_pong = true;
        self.last_ping = Stamp::default();
        Ok(Some(self.last_ping.clone()))
    }

    pub fn pong(&mut self) {
        self.waiting_pong = false;
    }

    pub fn responding(&self) -> bool {
        self.misses == 0
    }

    pub fn due(&self, cfg: &Config, now: Instant) -> bool {
        self.probe.is_none()
            && self
                .last_probe
                .get()
                .is_some_and(|&sent| now.duration_since(sent).as_secs() >= cfg.probe_interval_secs)
    }

    pub fn begin(&mut self, id: u32) -> Stamp {
        self.last_probe = Stamp::default();
        self.probe = Some(id);
        self.saw_node = false;
        self.last_probe.clone()
    }

    // Even a rejected flow (CLOSE) is a response from the node. Do not tear
    // down healthy TCP sessions if only the UDP measurement failed.
    pub fn node_frame(&mut self, id: u32) -> Option<Duration> {
        self.misses = 0;
        self.saw_node = self.last_probe.get().is_some();
        if self.probe == Some(id) {
            self.probe = None;
            // A reply on a different thread may beat the writer notification.
            Some(self.last_probe.get_or_init(Instant::now).elapsed())
        } else {
            None
        }
    }

    pub fn expire(&mut self, cfg: &Config, now: Instant) -> Result<Option<u32>> {
        if self.probe.is_none()
            || self
                .last_probe
                .get()
                .is_none_or(|&sent| now.duration_since(sent).as_secs() < cfg.probe_timeout_secs)
        {
            return Ok(None);
        }
        if !self.saw_node {
            self.misses = self.misses.saturating_add(1);
            ensure!(self.misses < cfg.probe_misses, "node unresponsive");
        }
        Ok(self.probe.take())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pongs_do_not_hide_a_stalled_node() -> Result<()> {
        let cfg = Config::default();
        let t = Instant::now();
        let mut h = Health::new(t);
        for n in 1..=3 {
            let start = t + Duration::from_secs(n * 5);
            assert!(h.ping_due(&cfg, start)?.is_none());
            assert!(h.due(&cfg, start));
            h.begin(n as u32).set(start).unwrap();
            h.pong();
            let result = h.expire(&cfg, start + Duration::from_secs(5));
            if n < 3 {
                assert_eq!(result?, Some(n as u32));
            } else {
                assert!(
                    result
                        .unwrap_err()
                        .to_string()
                        .contains("node unresponsive")
                );
            }
        }
        Ok(())
    }

    #[test]
    fn application_activity_resets_misses_and_ping_obeys_config() -> Result<()> {
        let cfg = Config::default();
        let t = Instant::now();
        let mut h = Health::new(t);
        for n in 1..=6 {
            let start = t + Duration::from_secs(n * 5);
            h.begin(n as u32).set(start).unwrap();
            if n % 2 == 0 {
                assert_eq!(h.node_frame(99), None);
            }
            assert_eq!(
                h.expire(&cfg, start + Duration::from_secs(5))?,
                Some(n as u32)
            );
        }
        let ping = t + Duration::from_secs(60);
        h.ping_due(&cfg, ping)?.unwrap().set(ping).unwrap();
        assert!(h.ping_due(&cfg, t + Duration::from_secs(119))?.is_none());
        assert!(h.ping_due(&cfg, t + Duration::from_secs(120)).is_err());
        Ok(())
    }

    #[test]
    fn congested_writer_does_not_start_ping_or_probe_deadlines() -> Result<()> {
        let cfg = Config::default();
        let t = Instant::now();
        let mut h = Health::new(t);
        let ping = h.ping_due(&cfg, t + Duration::from_secs(60))?.unwrap();
        let probe = h.begin(5);
        let sent = t + Duration::from_secs(120);
        assert_eq!(h.expire(&cfg, sent)?, None);
        assert!(h.ping_due(&cfg, sent)?.is_none());
        assert!(!h.due(&cfg, sent));
        probe.set(sent).unwrap();
        ping.set(sent).unwrap();
        assert_eq!(h.expire(&cfg, sent + Duration::from_secs(5))?, Some(5));
        assert!(h.ping_due(&cfg, sent + Duration::from_secs(59))?.is_none());
        assert!(h.ping_due(&cfg, sent + Duration::from_secs(60)).is_err());
        Ok(())
    }
}
