use chrono::Local;
use std::{
    fs,
    io::{IsTerminal, Write},
    path::PathBuf,
    sync::OnceLock,
};
static DIRECTORY: OnceLock<PathBuf> = OnceLock::new();
const LIMIT: u64 = 16 * 1024 * 1024;

pub fn state_dir(app: &str) -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(
                std::env::var_os("HOME")
                    .or_else(|| std::env::var_os("USERPROFILE"))
                    .unwrap_or_else(|| ".".into()),
            )
            .join(".local/state")
        });
    base.join(app)
}
pub fn init(app: &str) {
    let dir = std::env::var_os("LOGS_DIRECTORY")
        .map(PathBuf::from)
        .unwrap_or_else(|| state_dir(app).join("logs"));
    if fs::create_dir_all(&dir).is_ok() {
        let _ = DIRECTORY.set(dir);
    } else {
        eprintln!("Cannot create log directory {}", dir.display());
    }
}
fn append(dir: &std::path::Path, line: &str) -> std::io::Result<()> {
    let path = dir.join("current.log");
    if let Ok(m) = path.metadata()
        && (m.len() >= LIMIT
            || chrono::DateTime::<Local>::from(m.modified()?).date_naive()
                != Local::now().date_naive())
    {
        fs::rename(
            &path,
            dir.join(format!("link-{}.log", Local::now().timestamp_millis())),
        )?;
    }
    let mut file = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(&path)?;
    writeln!(file, "{line}")?;
    let mut logs: Vec<_> = fs::read_dir(dir)?
        .flatten()
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.starts_with("link-") && name.ends_with(".log")
        })
        .collect();
    logs.sort_by_key(|e| std::cmp::Reverse(e.file_name()));
    let mut total = file.metadata()?.len();
    for entry in logs {
        let m = entry.metadata()?;
        if total + m.len() > 8 * LIMIT
            || m.modified()?.elapsed().unwrap_or_default().as_secs() > 604800
        {
            fs::remove_file(entry.path())?;
        } else {
            total += m.len();
        }
    }
    Ok(())
}
#[cfg(feature = "client")]
pub(crate) fn flow_batch(batch: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr().lock(), "{batch}");
    if let Some(dir) = DIRECTORY.get()
        && let Err(e) = append(dir, batch)
    {
        eprintln!("log: {e}");
    }
}
pub fn log(message: &str) {
    let stamp = Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false);
    if std::io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none() {
        eprintln!("\x1b[36m{stamp}\x1b[0m {message}");
    } else {
        eprintln!("{stamp} {message}");
    }
    if let Some(dir) = DIRECTORY.get()
        && let Err(e) = append(dir, &format!("{stamp} INFO {message}"))
    {
        eprintln!("log: {e}");
    }
}
