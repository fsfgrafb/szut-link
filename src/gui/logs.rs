use super::{Desktop, LogEntry, LogTone};
use slint::{Model, VecModel};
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
        w.set_log_revision(w.get_log_revision().wrapping_add(1));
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
        logs
    }

    pub fn push(&self, timestamp: &str, message: &str) {
        if self.0.row_count() >= LIMIT {
            self.0.remove(0);
        }
        self.0.push(LogEntry {
            timestamp: timestamp.into(),
            message: message.into(),
            tone: tone(message),
        });
    }

    // Flatten only on copy; the view consumes incremental row notifications.
    pub fn text(&self) -> String {
        let mut text = String::new();
        for entry in self.0.iter() {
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
    } else if contains(&["成功", "已连接", "已续期", "已验证", "已是最新版本"]) {
        LogTone::Success
    } else {
        LogTone::Normal
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            tone("自动更新：GitHub 请求过于频繁（HTTP 429）"),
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
