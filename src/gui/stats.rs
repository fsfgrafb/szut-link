use super::*;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};
type Samples = [[u64; 2]; 60];

#[derive(Default)]
pub struct Stats {
    history: std::collections::VecDeque<(Instant, u64, u64)>,
    pub since: Option<Instant>,
    pub sampled: bool,
    duration: u64,
    totals: [u64; 2],
    displayed: Option<Samples>,
    timer: Rc<slint::Timer>,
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
fn clock(t: u64) -> slint::SharedString {
    format!("{:02}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60).into()
}
impl Stats {
    pub fn ready(&mut self, now: Instant) {
        self.since.get_or_insert(now);
    }

    fn elapsed(&self, now: Instant) -> u64 {
        self.since.map_or(self.duration, |start| {
            now.saturating_duration_since(start).as_secs()
        })
    }

    // Use the existing UI poll, independent of irregular traffic reports.
    // Only touch the clock row when the displayed second actually changes.
    pub fn tick(&mut self, w: &Desktop, now: Instant) {
        let seconds = self.elapsed(now);
        if self.duration != seconds {
            self.duration = seconds;
            w.get_metrics().set_row_data(0, clock(seconds));
        }
    }

    pub fn disconnected(&mut self) {
        let now = Instant::now();
        self.duration = self.elapsed(now);
        self.since = None;
        if std::mem::take(&mut self.sampled)
            && self
                .history
                .back()
                .is_some_and(|&(_, u, d)| u != 0 || d != 0)
        {
            // Keep the last real sample, including on an immediate reconnect.
            self.record(now, 0, 0);
        }
    }

    fn record(&mut self, now: Instant, up: u64, down: u64) {
        if self.history.len() >= 60 {
            self.history.pop_front();
        }
        self.history.push_back((now, up, down));
    }

    fn points(&mut self, now: Instant) -> [[u64; 2]; 60] {
        let mut points = [[0; 2]; 60];
        self.history
            .retain(|&(at, _, _)| now.saturating_duration_since(at).as_secs() < 60);
        let Some(&(latest, _, _)) = self.history.back() else {
            return points;
        };

        // STATS is nominally 1 Hz, but the GUI polls the pipe every 180 ms.
        // Only the right edge ages on redraw. Allow for a late poll before
        // showing a gap, and never age each sample independently.
        let age = now.saturating_duration_since(latest);
        let mut offset = if self.since.is_some() && age < Duration::from_millis(1500) {
            0
        } else {
            age.as_secs() as usize
        };
        let mut batched = 0;
        for i in (0..self.history.len()).rev() {
            if offset >= points.len() {
                break;
            }
            let (at, up, down) = self.history[i];
            points[59 - offset] = [up, down];
            if i == 0 {
                break;
            }
            // Each report gets one column, including explicit zeroes. A batch
            // drained in one poll fills the end of the preceding pause.
            let gap = at.saturating_duration_since(self.history[i - 1].0);
            let seconds = (gap.as_millis() as usize + 500) / 1000;
            if seconds == 0 {
                batched += 1;
                offset += 1;
            } else {
                offset += seconds.saturating_sub(batched).max(1);
                batched = 0;
            }
        }
        points
    }

    pub fn add(&mut self, v: &[&str]) {
        let n = |i| {
            v.get(i)
                .and_then(|s: &&str| s.parse::<u64>().ok())
                .unwrap_or(0)
        };
        let now = Instant::now();
        // A background report represents an interval average, not a burst
        // preceded by four seconds of no traffic. Count its bytes only once.
        let span = n(6).clamp(1, 60);
        if self.since.is_none() {
            // A first report can also establish readiness if the event was missed.
            self.ready(now.checked_sub(Duration::from_secs(span)).unwrap_or(now));
        }
        self.sampled = true;
        let up = n(0);
        let down = n(1);
        for age in (0..span).rev() {
            if let Some(at) = now.checked_sub(Duration::from_secs(age)) {
                self.record(at, up, down);
            }
        }
        self.totals[0] += n(3);
        self.totals[1] += n(4);
    }
    pub fn rates(&self, w: &Desktop) {
        let (u, d) = match (self.sampled, self.history.back()) {
            (true, Some((_, u, d))) => (*u, *d),
            _ => (0, 0),
        };
        w.set_download_rate(format!("↓ {}/s", amount(d)).into());
        w.set_upload_rate(format!("↑ {}/s", amount(u)).into());
    }
    pub fn pause(&mut self) {
        self.timer.stop();
        self.displayed = None;
    }
    pub fn draw(&mut self, w: &Desktop) {
        self.pause();
        self.refresh(w);
    }
    pub fn refresh(&mut self, w: &Desktop) {
        let now = Instant::now();
        self.duration = self.elapsed(now);
        w.set_metrics(model(vec![
            clock(self.duration),
            amount(self.totals[0]).into(),
            amount(self.totals[1]).into(),
        ]));
        // On restore, keep the last complete background interval at the
        // right edge until the next report covers the pending partial one.
        let end = match self.history.back() {
            Some(&(at, _, _))
                if self.displayed.is_none()
                    && self.sampled
                    && now.duration_since(at) < Duration::from_millis(5500) =>
            {
                at
            }
            _ => now,
        };
        let points = self.points(end);
        self.rates(w);
        let previous = self.displayed.replace(points);
        if previous.as_ref() == Some(&points) {
            return;
        }
        self.timer.stop();
        let transition = Transition::new(previous.unwrap_or(points), points);
        if previous.is_none() || self.history.is_empty() {
            transition.paint(w, 1.);
            return;
        }
        let start = Instant::now();
        let window = w.as_weak();
        let timer = Rc::downgrade(&self.timer);
        self.timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(33),
            move || {
                let Some(w) = window.upgrade() else { return };
                let progress = (start.elapsed().as_secs_f32() / transition.seconds()).min(1.);
                let visible = w.get_page() == 0 && !w.get_login() && !w.window().is_minimized();
                if visible {
                    transition.paint(&w, progress);
                }
                if (progress >= 1. || !visible)
                    && let Some(timer) = timer.upgrade()
                {
                    timer.stop();
                }
            },
        );
    }
    #[cfg(feature = "gui-smoke")]
    pub fn preview(&mut self, w: &Desktop) {
        let now = Instant::now();
        self.history.clear();
        let uploads = [
            0, 4300, 1900, 1220, 2030, 1870, 1610, 440, 1260, 370, 0, 0, 50, 0, 1450, 870, 940,
            1680, 900, 640,
        ];
        let downloads = [
            0, 0, 80, 140, 110, 0, 0, 0, 0, 210, 170, 0, 0, 3900, 2180, 3070, 2840, 4500, 2380,
            1910,
        ];
        for (i, (up, down)) in uploads.into_iter().zip(downloads).enumerate() {
            self.record(
                now - Duration::from_secs((uploads.len() - 1 - i) as u64),
                up,
                down,
            );
        }
        self.draw(w);
    }

    pub fn moving(&self) -> bool {
        !self.history.is_empty()
    }
}

struct Transition {
    old: Samples,
    new: Samples,
    from: ChartScale,
    to: ChartScale,
    scroll: bool,
}

impl Transition {
    fn new(old: Samples, new: Samples) -> Self {
        let scale = |p: &Samples| ChartScale::new(*p.iter().flatten().max().unwrap());
        Self {
            from: scale(&old),
            to: scale(&new),
            scroll: old[1..] == new[..59],
            old,
            new,
        }
    }

    fn seconds(&self) -> f32 {
        match self.from.ceiling.cmp(&self.to.ceiling) {
            std::cmp::Ordering::Greater => 0.72,
            std::cmp::Ordering::Less => 0.42,
            std::cmp::Ordering::Equal => 0.30,
        }
    }

    fn paint(&self, w: &Desktop, progress: f32) {
        let t = progress * progress * (3. - 2. * progress);
        let buffer = chart(
            self,
            t,
            w.window().scale_factor(),
            [w.get_upload_color(), w.get_download_color()],
        );
        if self.from.ceiling != self.to.ceiling || progress == 1. {
            w.set_chart_ticks(model(self.ticks(t)));
        }
        w.set_chart(Image::from_rgba8_premultiplied(buffer));
    }

    fn ticks(&self, t: f32) -> Vec<ChartTick> {
        // Interpolate pixels per byte, just like a retained sample in vertex().
        let t = f64::from(t);
        let pixels = 68. * ((1. - t) / self.from.ceiling as f64 + t / self.to.ceiling as f64);
        // Doubling the step preserves every other grid line in place.
        let mut step = 256u128;
        while pixels * (step as f64) < 15. {
            step *= 2;
        }
        let spacing = (pixels * step as f64) as f32;
        let mut ticks = Vec::with_capacity(5);
        for i in 0..=4 {
            let center = 73.5 - spacing * i as f32;
            let mut alpha = ((center - 1.5) / 4.).clamp(0., 1.);
            if i % 2 == 1 {
                alpha *= ((spacing - 15.) / 3.).clamp(0., 1.);
            }
            if alpha > 0. {
                ticks.push(ChartTick {
                    center,
                    alpha,
                    label: tick_label(step * i).into(),
                });
            }
        }
        ticks
    }

    // Slide matching points horizontally. Interpolate screen heights, so a
    // large change in units cannot compress the whole zoom into the last frame.
    fn vertex(&self, i: usize, channel: usize, t: f32, dpi: f32) -> (f32, f32) {
        let shift = usize::from(self.scroll);
        let j = i.saturating_sub(shift);
        let a = self.from.y(self.old[i.min(59)][channel], dpi);
        let b = self.to.y(self.new[j][channel], dpi);
        (i as f32 - shift as f32 * t, a + (b - a) * t)
    }
}

fn tick_label(bytes: u128) -> String {
    if bytes == 0 {
        return "0".into();
    }
    let mut unit = 1024u128;
    for suffix in ["K", "M", "G", "T", "P", "E"] {
        if bytes < 1024 * unit {
            return format!("{}{suffix}", bytes as f64 / unit as f64);
        }
        unit *= 1024;
    }
    unreachable!("the largest tick fits in EiB/s")
}

// A 16 EiB/s ceiling is one byte beyond u64::MAX, hence the widened product.
struct ChartScale {
    ceiling: u128,
}

impl ChartScale {
    fn new(peak: u64) -> Self {
        // Keep every numeric label at most three characters wide.
        const STEPS: &[u128] = &[
            1, 2, 3, 4, 5, 6, 8, 10, 12, 16, 20, 24, 32, 40, 50, 64, 80, 100, 128, 160, 200, 256,
            320, 400, 512, 640, 800,
        ];
        let mut unit = 1024u128;
        for _ in 0..6 {
            if let Some(&top) = STEPS.iter().find(|&&n| n * unit >= u128::from(peak)) {
                return Self {
                    ceiling: top * unit,
                };
            }
            unit *= 1024;
        }
        unreachable!("16 EiB/s covers every u64 sample")
    }

    fn y(&self, sample: u64, dpi: f32) -> f32 {
        // The plot spans 68 logical pixels above the zero line.
        let ratio = sample as f64 / self.ceiling as f64;
        (73.5 - 68.0 * ratio) as f32 * dpi
    }
}

// Harmonic tangents flatten at extrema and at the edge of a zero plateau.
// The Bezier controls stay inside each pair of samples, even for a single spike.
fn tangent(left: f32, right: f32) -> f32 {
    if left * right > 0. {
        2. * left * right / (left + right)
    } else {
        0.
    }
}

// Match the physical size of the chart in app.slint. The software renderer
// samples scaled images at integer positions, which can erase steep segments.
fn chart(
    transition: &Transition,
    progress: f32,
    dpi: f32,
    colors: [slint::Color; 2],
) -> SharedPixelBuffer<Rgba8Pixel> {
    use tiny_skia::{
        Color, FillRule, GradientStop, LineCap, LineJoin, LinearGradient, Paint, PathBuilder,
        PixmapMut, Point, SpreadMode, Stroke, Transform,
    };
    let width = (308.0 * dpi).round() as u32;
    let height = (78.0 * dpi).round() as u32;
    let mut buffer = SharedPixelBuffer::<Rgba8Pixel>::new(width, height);
    let mut surface = PixmapMut::from_bytes(buffer.make_mut_bytes(), width, height).unwrap();
    let stroke = Stroke {
        width: 1.6 * dpi,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    let baseline = transition.to.y(0, dpi);
    let lines = [0, 1].map(|channel| {
        let mut path = PathBuilder::new();
        let last = 59 + usize::from(transition.scroll);
        let point = |i| {
            let (column, y) = transition.vertex(i, channel, progress, dpi);
            let x = stroke.width / 2.0 + (width as f32 - stroke.width) * column / 59.0;
            (x, y)
        };
        let (first, mut y) = point(0);
        let mut x = first;
        let mut slope = 0.;
        path.move_to(x, y);
        for i in 1..=last {
            let (nx, ny) = point(i);
            let next = tangent(ny - y, point((i + 1).min(last)).1 - ny);
            if y == ny {
                path.line_to(nx, ny);
            } else {
                // Flatten the cubic explicitly. The rasterizer otherwise loses
                // coverage on nearly vertical segments at fractional DPI.
                let dx = nx - x;
                let left = if slope == 0. { 0.5 } else { 1. / 3. };
                let right = if next == 0. { 0.5 } else { 1. / 3. };
                for k in 1..8 {
                    let t = k as f32 / 8.;
                    let u = 1. - t;
                    let a = 3. * t * u * u;
                    let b = 3. * t * t * u;
                    let blend = b + t * t * t;
                    path.line_to(
                        x + dx * (blend + a * left - b * right),
                        y + (ny - y) * blend + (a * slope - b * next) / 3.,
                    );
                }
                path.line_to(nx, ny);
            }
            (x, y, slope) = (nx, ny, next);
        }
        let line = path.clone().finish().unwrap();
        path.line_to(x, baseline);
        path.line_to(first, baseline);
        path.close();
        (line, path.finish().unwrap())
    });

    // Close only the fills. Stroke both original paths last so overlapping
    // series never tint the other line or outline the sides of the chart.
    for ((line, area), color) in lines.iter().zip(colors) {
        let bounds = line.bounds();
        if bounds.top() >= baseline {
            continue;
        }
        let tint = |alpha| Color::from_rgba8(color.red(), color.green(), color.blue(), alpha);
        let Some(shader) = LinearGradient::new(
            Point::from_xy(0.0, bounds.top()),
            Point::from_xy(0.0, baseline),
            vec![
                GradientStop::new(0.0, tint(56)),
                GradientStop::new(1.0, tint(6)),
            ],
            SpreadMode::Pad,
            Transform::identity(),
        ) else {
            continue;
        };
        let fill = Paint {
            shader,
            anti_alias: true,
            ..Default::default()
        };
        surface.fill_path(area, &fill, FillRule::Winding, Transform::identity(), None);
    }
    for ((line, _), color) in lines.iter().zip(colors) {
        let mut paint = Paint {
            anti_alias: true,
            ..Default::default()
        };
        paint.set_color_rgba8(color.red(), color.green(), color.blue(), 255);
        surface.stroke_path(line, &paint, &stroke, Transform::identity(), None);
    }
    buffer
}

pub fn qr(line: &str) -> Result<Image> {
    let (side, data) = line.split_once(' ').context("二维码无效")?;
    let n = side.parse::<usize>()?;
    ensure!(
        (29..=185).contains(&n) && n % 4 == 1 && data.len() == n * n,
        "二维码无效"
    );
    let mut buf = SharedPixelBuffer::<Rgba8Pixel>::new(n as u32, n as u32);
    for (p, b) in buf.make_mut_slice().iter_mut().zip(data.bytes()) {
        let v = match b {
            b'1' => 0,
            b'0' => 255,
            _ => anyhow::bail!("二维码无效"),
        };
        *p = [v, v, v, 255].into();
    }
    Ok(Image::from_rgba8(buf))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn smoothing_keeps_peaks_and_zeroes_exact() {
        assert_eq!(tangent(10., -1.), 0.);
        assert_eq!(tangent(-10., 0.), 0.);
        for delta in [-10., -1., 0., 1., 10.] {
            for neighbour in [-100., -1., 0., 1., 100.] {
                let control = tangent(delta, neighbour) / 3.;
                assert!((delta.min(0.)..=delta.max(0.)).contains(&control));
            }
        }
    }
    #[test]
    fn peak_exit_moves_existing_samples_continuously() {
        let new = [[512, 1024]; 60];
        let mut old = new;
        old[0][1] = 1 << 30;
        let motion = Transition::new(old, new);
        assert!(motion.scroll);
        let mut prev = motion.vertex(20, 1, 0., 1.);
        for frame in 1..=20 {
            let p = motion.vertex(20, 1, frame as f32 / 20., 1.);
            assert!(p.0 < prev.0 && p.1 < prev.1 && prev.1 - p.1 < 4.);
            prev = p;
        }
        assert_eq!(prev, (19., 5.5));
        assert_eq!(motion.vertex(60, 0, 1., 1.), (59., 39.5));
    }

    #[test]
    fn tray_averages_cover_elapsed_seconds_without_multiplying_totals() {
        let mut stats = Stats::default();
        stats.add(&["10", "30", "4", "50", "150", "responding", "5"]);
        assert_eq!(stats.totals, [50, 150]);
        assert_eq!(&stats.points(Instant::now())[55..], &[[10, 30]; 5]);
    }
    #[test]
    fn disconnect_preserves_last_sample_and_adds_only_one_zero() {
        let mut stats = Stats::default();
        stats.add(&["10", "20", "17", "12", "24"]);
        stats.disconnected();
        stats.disconnected();
        assert_eq!(stats.totals, [12, 24]);
        assert!(stats.since.is_none());
        assert_eq!(&stats.points(Instant::now())[58..], &[[10, 20], [0, 0]]);
        stats.add(&["7", "9"]);
        assert_eq!(
            &stats.points(Instant::now())[57..],
            &[[10, 20], [0, 0], [7, 9]]
        );
    }

    #[test]
    fn polling_jitter_does_not_shift_individual_samples_or_invent_zeroes() {
        let start = Instant::now();
        let mut stats = Stats {
            since: Some(start),
            ..Stats::default()
        };
        for (i, ms) in [0, 1080, 1980, 3060, 3960].into_iter().enumerate() {
            stats.record(start + Duration::from_millis(ms), i as u64 + 1, 8);
        }
        let latest = start + Duration::from_millis(3960);
        let points = stats.points(latest);
        assert_eq!(&points[55..], &[[1, 8], [2, 8], [3, 8], [4, 8], [5, 8]]);
        for ms in [40, 99, 840, 1050, 1300] {
            assert_eq!(stats.points(latest + Duration::from_millis(ms)), points);
        }
    }

    #[test]
    fn valleys_survive_scrolling_at_different_poll_phases() {
        let start = Instant::now();
        let mut stats = Stats {
            since: Some(start),
            ..Stats::default()
        };
        let waveform = [4300, 1900, 1200, 2030, 1870, 1610, 440, 1260, 370];
        for second in 1..=50u64 {
            // The next 180 ms UI poll after each 1 Hz report.
            let ms = (second * 1000).div_ceil(180) * 180;
            let now = start + Duration::from_millis(ms);
            let upload = waveform.get(second as usize - 1).copied().unwrap_or(0);
            stats.record(now, upload, 88);
            if second >= waveform.len() as u64 {
                let first = 60 - second as usize;
                for phase in [0, 180, 360, 540, 720] {
                    let columns = stats.points(now + Duration::from_millis(phase));
                    assert_eq!(
                        &columns[first..first + waveform.len()],
                        &waveform.map(|up| [up, 88])
                    );
                }
            }
        }
    }

    #[test]
    fn queued_reports_fill_a_pause_without_erasing_real_gaps_or_zeroes() {
        let start = Instant::now();
        let mut stats = Stats::default();
        stats.record(start, 8, 9);
        let now = start + Duration::from_secs(5);
        for value in [10, 0, 20] {
            stats.record(now, value, value);
        }
        assert_eq!(
            &stats.points(now)[54..],
            &[[8, 9], [0, 0], [0, 0], [10, 10], [0, 0], [20, 20]]
        );
        stats.record(now + Duration::from_secs(1), 2, 3);
        assert_eq!(
            &stats.points(now + Duration::from_secs(1))[53..],
            &[[8, 9], [0, 0], [0, 0], [10, 10], [0, 0], [20, 20], [2, 3]]
        );
    }

    #[test]
    fn expired_samples_leave_the_window_without_piling_up_on_the_left() {
        let start = Instant::now();
        let mut stats = Stats::default();
        stats.record(start, 8, 9);
        let end = start + Duration::from_secs(59);
        let old = stats.points(end);
        assert_eq!(old[0], [8, 9]);
        assert!(old[1..].iter().all(|p| *p == [0, 0]));
        stats.record(end, 12, 34);
        let both = stats.points(end);
        assert_eq!((both[0], both[59]), ([8, 9], [12, 34]));
        assert!(both[1..59].iter().all(|p| *p == [0, 0]));
        assert_eq!(stats.points(end + Duration::from_secs(1))[0], [0, 0]);
        assert_eq!(stats.points(end + Duration::from_secs(60)), [[0, 0]; 60]);
        assert!(!stats.moving());
    }

    #[test]
    fn large_batch_preserves_the_most_recent_sixty_reports_in_order() {
        let mut stats = Stats::default();
        let now = Instant::now();
        for i in 1..=63 {
            stats.record(now, i, 0);
        }
        assert_eq!(stats.history.len(), 60);
        assert_eq!(
            stats.points(now),
            std::array::from_fn(|i| [i as u64 + 4, 0])
        );
    }

    #[test]
    fn axis_uses_short_exact_ticks_and_rounds_up_without_overflow() {
        for (peak, top, half) in [
            (0, "1K", "0.5K"),
            (1024, "1K", "0.5K"),
            (1025, "2K", "1K"),
            (4800, "5K", "2.5K"),
            (900 * 1024, "1M", "512K"),
            (3 << 20, "3M", "1.5M"),
            (116 << 20, "128M", "64M"),
            (1 << 30, "1G", "512M"),
            (u64::MAX, "16E", "8E"),
        ] {
            let scale = ChartScale::new(peak);
            assert!(scale.ceiling >= u128::from(peak));
            assert_eq!(tick_label(scale.ceiling), top);
            assert_eq!(tick_label(scale.ceiling / 2), half);
        }
    }

    #[test]
    fn grid_tracks_samples_and_changes_density_during_zoom() {
        let new = [[2048, 5120]; 60];
        let mut old = new;
        old[0][1] = 8192;
        let motion = Transition::new(old, new);
        assert_ne!(motion.ticks(0.).len(), motion.ticks(1.).len());
        for frame in 0..=20 {
            let t = frame as f32 / 20.;
            let ticks = motion.ticks(t);
            assert_eq!(ticks[0].center, 73.5);
            let tick = ticks.iter().find(|tick| tick.label == "2K").unwrap();
            assert!((tick.center - motion.vertex(10, 0, t, 1.).1).abs() < 0.001);
            assert!(
                ticks
                    .windows(2)
                    .all(|pair| pair[0].center - pair[1].center >= 15.)
            );
        }
    }

    #[test]
    fn samples_align_to_grid_centers_at_fractional_dpi() {
        let scale = ChartScale::new(3073);
        for dpi in [1.0, 1.25, 1.5, 2.0] {
            assert_eq!(scale.y(4096, dpi), 5.5 * dpi);
            assert_eq!(scale.y(2048, dpi), 39.5 * dpi);
            assert_eq!(scale.y(0, dpi), 73.5 * dpi);
        }
    }

    #[test]
    fn chart_fills_fade_to_baseline_and_leave_both_strokes_opaque() {
        let mut points = [[1024, 0]; 60];
        points[20..40].fill([512, 1024]);
        points[40..].fill([0, 1024]);
        let colors = [
            slint::Color::from_rgb_u8(255, 0, 0),
            slint::Color::from_rgb_u8(0, 0, 255),
        ];
        let image = chart(&Transition::new(points, points), 1., 2.0, colors);
        let w = image.width() as usize;
        let at = |x: usize, y: usize| image.as_slice()[y * w + x];
        for x in [w / 6, 5 * w / 6] {
            let high = at(x, 30);
            let low = at(x, 135);
            assert!(0 < low.a && low.a < high.a && high.a < 64);
            assert_eq!(at(x, 0).a, 0);
            assert_eq!(at(x, 152).a, 0);
        }
        // No diagonal from either nonzero endpoint across an idle interval.
        assert_eq!(at(w / 6, 135).b, 0);
        assert_eq!(at(5 * w / 6, 135).r, 0);
        let up = at(w / 6, 30);
        let down = at(5 * w / 6, 30);
        assert!(up.r > 0 && up.b == 0);
        assert!(down.b > 0 && down.r == 0);
        let overlap = at(w / 2, 105);
        assert!(overlap.r > 0 && overlap.b > 0);
        let lower = at(w / 2, 79);
        let upper = at(w / 2, 11);
        assert_eq!((lower.r, lower.b, lower.a), (255, 0, 255));
        assert_eq!((upper.r, upper.b, upper.a), (0, 255, 255));
    }

    #[test]
    fn steep_lines_have_continuous_coverage_at_fractional_scale() {
        let mut points = [[0; 2]; 60];
        points[30][0] = 4096;
        let transition = Transition::new(points, points);
        for (dpi, width, height) in [(1.0, 308, 78), (1.25, 385, 98), (1.5, 462, 117)] {
            let pixels = chart(
                &transition,
                1.,
                dpi,
                [slint::Color::from_rgb_u8(0, 0, 0); 2],
            );
            assert_eq!((pixels.width(), pixels.height()), (width, height));
            let top = (5.5 * dpi).ceil() as usize;
            let count = (73.5 * dpi).floor() as usize - top;
            let mut softened = 0;
            for row in pixels
                .as_slice()
                .chunks_exact(width as usize)
                .skip(top)
                .take(count)
            {
                // Never skip a scanline. At exactly pixel-aligned edges the
                // stroke can be fully opaque even with antialiasing enabled.
                assert!(row.iter().any(|p| p.a >= 180));
                if row.iter().any(|p| p.a > 0 && p.a < 255) {
                    softened += 1;
                }
            }
            assert!(
                softened * 4 >= count * 3,
                "{softened}/{count} rows at {dpi}"
            );
        }
    }

    #[test]
    fn reject_incomplete_qr() {
        assert!(qr("49 011").is_err());
        assert!(qr(&format!("29 {}", "a".repeat(29 * 29))).is_err());
        assert!(qr(&format!("30 {}", "1".repeat(30 * 30))).is_err());
        assert!(qr(&super::super::smoke::qr_fixture()).is_ok());
    }
}
