use super::*;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
#[derive(Default)]
pub struct Stats {
    history: std::collections::VecDeque<(Instant, u64, u64)>,
    pub since: Option<Instant>,
    duration: u64,
    totals: [u64; 2],
    count: u64,
}
pub fn model<T: Clone + 'static>(v: Vec<T>) -> slint::ModelRc<T> {
    std::rc::Rc::new(slint::VecModel::from(v)).into()
}
fn amount(bytes: u64) -> String {
    if bytes >= 1048576 {
        format!("{:.1} MiB", bytes as f64 / 1048576.)
    } else {
        format!("{:.1} KiB", bytes as f64 / 1024.)
    }
}
impl Stats {
    pub fn disconnected(&mut self) {
        self.since = None;
        self.count = 0
    }
    pub fn add(&mut self, v: &[&str]) {
        let n = |i| {
            v.get(i)
                .and_then(|s: &&str| s.parse::<u64>().ok())
                .unwrap_or(0)
        };
        let now = Instant::now();
        self.duration = self.since.get_or_insert(now).elapsed().as_secs();
        if self.history.len() >= 60 {
            self.history.pop_front();
        }
        self.history.push_back((now, n(0), n(1)));
        self.count = n(3);
        self.totals[0] += n(4);
        self.totals[1] += n(5);
    }
    pub fn rates(&self, w: &Desktop) {
        let (u, d) = match (self.since, self.history.back()) {
            (Some(_), Some((_, u, d))) => (*u, *d),
            _ => (0, 0),
        };
        w.set_rates(format!("↓ {}/s    ↑ {}/s", amount(d), amount(u)).into());
    }
    pub fn draw(&mut self, w: &Desktop) {
        self.history.retain(|x| x.0.elapsed().as_secs() < 60);
        let t = self.duration;
        w.set_metrics(model(vec![
            format!("{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60).into(),
            self.count.to_string().into(),
            amount(self.totals[0]).into(),
            amount(self.totals[1]).into(),
        ]));
        let mut points = [[0u64; 2]; 60];
        for &(at, x, y) in &self.history {
            points[59usize.saturating_sub(at.elapsed().as_secs() as usize)] = [x, y];
        }
        if self.since.is_none() {
            points[59] = [0, 0]
        }
        self.rates(w);
        let scale = (*points.iter().flatten().max().unwrap()).max(1024) as f64;
        let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(680, 156);
        let pixels = buffer.make_mut_slice();
        for (i, c) in [[14, 182, 155, 255], [50, 131, 253, 255]]
            .into_iter()
            .enumerate()
        {
            let mut prev = 151;
            for x in 0..680 {
                let f = x as f64 * 59. / 679.;
                let j = (f as usize).min(58);
                let y = 151
                    - ((points[j][i] as f64 * (1. - (f - j as f64))
                        + points[j + 1][i] as f64 * (f - j as f64))
                        * 143.
                        / scale) as usize;
                if x == 0 {
                    prev = y
                }
                for row in prev.min(y) - 1..=prev.max(y) + 2 {
                    pixels[row * 680 + x] = c.into();
                }
                prev = y;
            }
        }
        w.set_chart(Image::from_rgba8(buffer));
    }
    pub fn moving(&self) -> bool {
        !self.history.is_empty()
    }
}
pub fn qr(line: &str) -> Result<Image> {
    let (side, data) = line.split_once(' ').context("二维码无效")?;
    let n = side.parse::<usize>()?;
    ensure!((21..=256).contains(&n) && data.len() == n * n, "二维码无效");
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(n as u32, n as u32);
    for (p, b) in buf.make_mut_slice().iter_mut().zip(data.bytes()) {
        let v = if b == b'1' { 0 } else { 255 };
        *p = [v, v, v, 255].into();
    }
    Ok(Image::from_rgba8(buf))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retaining_history_does_not_collect_after_stop() {
        let mut stats = Stats::default();
        stats.add(&["10", "20", "17", "4", "12", "24"]);
        stats.disconnected();
        assert_eq!(stats.totals, [12, 24]);
        assert_eq!(stats.count, 0);
        assert_eq!(stats.history.len(), 1);
        assert!(stats.since.is_none());
    }
    #[test]
    fn reject_incomplete_qr() {
        assert!(qr("49 011").is_err());
    }
}
