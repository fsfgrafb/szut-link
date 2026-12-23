use super::{Desktop, LogEntry, LogSlice, LogTone};
use slint::{ComponentHandle, Model, VecModel};
use std::{
    collections::VecDeque,
    fs,
    io::Write,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex},
};

const LIMIT: usize = 1000;
const MAX_BYTES: u64 = 2 * 1024 * 1024;

// One previous file is retained across sessions. Hiding a window leaves the
// session open, so check size on every append, including during long runs.
pub(super) struct SessionLog(pub PathBuf);

impl SessionLog {
    pub fn append(
        &self,
        time: &chrono::DateTime<chrono::Local>,
        message: &str,
    ) -> std::io::Result<()> {
        Self::write(&self.0, &format!("{}  {message}", time.format("%F %T")))
    }

    fn write(path: &Path, batch: &str) -> std::io::Result<()> {
        // Serialize rotation with the tunnel's separate stdout reader.
        static WRITE: Mutex<()> = Mutex::new(());
        let _guard = WRITE.lock().unwrap_or_else(|e| e.into_inner());
        if fs::metadata(path).is_ok_and(|file| file.len() >= MAX_BYTES) {
            fs::rename(path, path.with_extension("log.1"))?;
        }
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        writeln!(file, "{batch}")
    }
}

// Never queue more than one screen history while the UI is busy. File output
// happens on the pipe reader and still receives every batch.
#[derive(Clone, Default)]
pub(super) struct FlowBuffer(Arc<Mutex<VecDeque<String>>>);

impl FlowBuffer {
    pub fn receive(&self, path: &Path, line: &str) {
        let batch = line.replace('\t', "\n");
        let error = SessionLog::write(path, &batch).err();
        let mut pending = self.0.lock().unwrap_or_else(|e| e.into_inner());
        for row in batch.lines() {
            if pending.len() == LIMIT {
                pending.pop_front();
            }
            pending.push_back(row.to_owned());
        }
        if let Some(e) = error {
            if pending.len() == LIMIT {
                pending.pop_front();
            }
            pending.push_back(format!(
                "{}  写入日志失败：{e}",
                chrono::Local::now().format("%F %T")
            ));
        }
    }

    pub fn drain(&self, logs: &RecentLogs, w: &Desktop) {
        let batch = std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()));
        if batch.is_empty() {
            return;
        }
        let entries: Vec<_> = batch
            .iter()
            .filter_map(|row| {
                let message = row.get(21..)?;
                Some(LogEntry {
                    timestamp: row.get(11..19)?.into(),
                    message: message.into(),
                    tone: tone(message),
                })
            })
            .collect();
        let excess = (logs.0.row_count() + entries.len()).saturating_sub(LIMIT);
        if excess > 32 {
            logs.0.set_vec(
                logs.0
                    .iter()
                    .skip(excess)
                    .chain(entries)
                    .collect::<Vec<_>>(),
            );
        } else {
            for _ in 0..excess {
                logs.0.remove(0);
            }
            logs.0.extend(entries);
        }
        w.invoke_logs_changed(excess as i32);
    }
}

impl Drop for SessionLog {
    fn drop(&mut self) {
        let _ = self.append(&chrono::Local::now(), "客户端已退出");
    }
}

#[derive(Default)]
pub(super) struct RecentLogs(Rc<VecModel<LogEntry>>);

impl RecentLogs {
    pub fn bind(w: &Desktop) -> Self {
        let logs = Self::default();
        w.set_logs(logs.0.clone().into());
        let rows = logs.0.clone();
        let weak = w.as_weak();
        w.on_log_slice(move |row, x, y| {
            let (Some(w), Some(entry)) = (weak.upgrade(), rows.row_data(row as usize)) else {
                return LogSlice::default();
            };
            // Use the actual font and DPI, and only measure during a single-line drag.
            slice(&entry, x, y, w.get_stamp_x(), w.get_body_x(), |prefix| {
                w.set_log_ruler(prefix.into());
                w.get_log_ruler_width()
            })
        });
        logs
    }

    pub fn push(&self, timestamp: &str, message: &str) -> i32 {
        let full = self.0.row_count() >= LIMIT;
        if full {
            self.0.remove(0);
        }
        self.0.push(LogEntry {
            timestamp: timestamp.into(),
            message: message.into(),
            tone: tone(message),
        });
        i32::from(full)
    }

    // Flatten only on copy; the view consumes incremental row notifications.
    pub fn text(&self) -> String {
        self.range(0, self.0.row_count())
    }

    pub fn selection(&self, w: &Desktop) -> String {
        let part = w.get_log_part();
        if !part.text.is_empty() {
            return part.text.to_string();
        }
        self.range(w.get_log_first() as usize, (w.get_log_last() + 1) as usize)
    }

    fn range(&self, start: usize, end: usize) -> String {
        let mut text = String::new();
        for entry in self.0.iter().take(end).skip(start) {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&entry.timestamp);
            text.push_str("  ");
            text.push_str(&entry.message);
        }
        text
    }
}

// Find the two closest glyph boundaries. The timestamp and message have
// separate origins in the view, but two spaces between them on the clipboard.
fn slice(
    entry: &LogEntry,
    from: f32,
    to: f32,
    stamp_x: f32,
    body_x: f32,
    width: impl Fn(&str) -> f32,
) -> LogSlice {
    let line = format!("{}  {}", entry.timestamp, entry.message);
    let stamp_end = entry.timestamp.len();
    let body = stamp_end + 2;
    let edges: Vec<_> = line
        .char_indices()
        .map(|(i, _)| i)
        .filter(|&i| i != stamp_end + 1)
        .chain([line.len()])
        .collect();
    let position = |i| match i {
        0 => stamp_x,
        i if i <= stamp_end => stamp_x + width(&line[..i]),
        i if i == body => body_x,
        i => body_x + width(&line[body..i]),
    };
    let nearest = |x| {
        let next = edges
            .partition_point(|&i| position(i) < x)
            .min(edges.len() - 1);
        let a = edges[next.saturating_sub(1)];
        let b = edges[next];
        let (left, right) = (position(a), position(b));
        if x - left < right - x {
            (a, left)
        } else {
            (b, right)
        }
    };
    let (a, left) = nearest(from.min(to));
    let (b, right) = nearest(from.max(to));
    LogSlice {
        text: line[a..b].into(),
        left,
        right,
    }
}

fn tone(message: &str) -> LogTone {
    let contains = |labels: &[&str]| labels.iter().any(|label| message.contains(label));
    if contains(&[
        "重试",
        "中断",
        "异常断开",
        "过期",
        "警告",
        "偏高",
        "未安装",
        "不可用",
        "未完成",
        "超时",
        "请求过于频繁",
    ]) {
        LogTone::Warning
    } else if contains(&[
        "失败",
        "无法",
        "错误",
        "请检查",
        "拒绝",
        "无效",
        "未获得管理员权限",
    ]) {
        LogTone::Error
    } else if contains(&[
        "成功",
        "已连接",
        "已续期",
        "已验证",
        "已更新至",
        "已是最新版本",
    ]) {
        LogTone::Success
    } else {
        LogTone::Normal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slice_tracks_utf8_and_the_gap_after_the_timestamp() {
        let entry = LogEntry {
            timestamp: "12:00:00".into(),
            message: "测试 192.0.2.1".into(),
            tone: LogTone::Normal,
        };
        let part = |a, b| slice(&entry, a, b, 14., 78., |s| s.chars().count() as f32 * 6.);
        assert_eq!(part(90., 78.).text, "测试");
        assert_eq!(part(96., 200.).text, "192.0.2.1");
        assert_eq!(part(25., 89.).text, ":00:00  测试");
        assert_eq!(part(-1., 200.).text, "12:00:00  测试 192.0.2.1");
        assert!(part(240., 170.).text.is_empty());
    }

    #[test]
    fn keeps_only_the_latest_rotated_log() -> std::io::Result<()> {
        let path = std::env::temp_dir().join(format!(
            "szut-rotate-{}-{}.log",
            std::process::id(),
            chrono::Local::now().timestamp_micros()
        ));
        let previous = path.with_extension("log.1");
        let log = SessionLog(path.clone());
        for marker in ["first", "second"] {
            fs::write(&path, marker)?;
            fs::OpenOptions::new()
                .write(true)
                .open(&path)?
                .set_len(MAX_BYTES)?;
            log.append(&chrono::Local::now(), "new")?;
            assert!(fs::read(&previous)?.starts_with(marker.as_bytes()));
            assert!(fs::read_to_string(&path)?.ends_with("new\n"));
        }
        drop(log);
        fs::remove_file(path)?;
        fs::remove_file(previous)
    }

    #[test]
    fn retries_take_precedence_over_failure_words() {
        assert_eq!(tone("客户端已启动"), LogTone::Normal);
        assert_eq!(tone("登录成功"), LogTone::Success);
        assert_eq!(tone("已是最新版本"), LogTone::Success);
        assert_eq!(tone("暂时无法续期，将重试"), LogTone::Warning);
        assert_eq!(tone("无法创建 Wintun 网卡"), LogTone::Error);
        assert_eq!(
            tone("自动更新：GitHub 请求过于频繁，HTTP 429"),
            LogTone::Warning
        );
    }

    #[test]
    fn only_the_last_thousand_entries_are_copied_in_order() {
        let logs = RecentLogs::default();
        for i in 0..1005 {
            logs.push("12:00:00", &format!("测试 {i}"));
        }
        assert!(
            logs.text()
                .lines()
                .eq((5..1005).map(|i| format!("12:00:00  测试 {i}")))
        );
    }
}
