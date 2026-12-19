use super::{Desktop, LogEntry, LogTone};
use slint::{Model, VecModel};
use std::{fs, io::Write, path::PathBuf, rc::Rc};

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
        if fs::metadata(&self.0).is_ok_and(|file| file.len() >= MAX_BYTES) {
            fs::rename(&self.0, self.0.with_extension("log.1"))?;
        }
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.0)?;
        writeln!(file, "{}  {}", time.format("%F %T"), message)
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
        "过期",
        "警告",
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
