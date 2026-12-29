//! Dual logging, per project convention.
//!
//! Every failure is reported in two variations, produced together at the point
//! of failure:
//!
//!   1. Frontend (summarised): short, friendly, actionable, ending with a pointer
//!      to the log file. Returned by [`summarise_error`] and shown as a toast.
//!   2. Backend (maximally detailed): every underlying cause, the exact command
//!      run (secrets redacted), exit codes, complete tool output. Written to
//!      `CONFIG_DIR/logs/ravenous.log` and, for failed work,
//!      `CONFIG_DIR/logs/failed_downloads.log`.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Mutex,
};

use log::{Level, LevelFilter, Log, Metadata, Record};

const MAX_BYTES: u64 = 5_000_000;
const BACKUPS: u32 = 5;
const FAILED: &str = "ravenous::failed_downloads";

/// A log file that moves aside to `.1` ... `.5` as it fills up.
struct Rotating {
    path: PathBuf,
    file: File,
    size: u64,
}

impl Rotating {
    fn open(path: PathBuf) -> io::Result<Self> {
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let size = file.metadata()?.len();
        Ok(Self { path, file, size })
    }

    fn write(&mut self, line: &str) -> io::Result<()> {
        if self.size > 0 && self.size + line.len() as u64 > MAX_BYTES {
            let numbered = |n: u32| PathBuf::from(format!("{}.{n}", self.path.display()));
            for n in (1..BACKUPS).rev() {
                let _ = fs::rename(numbered(n), numbered(n + 1));
            }
            fs::rename(&self.path, numbered(1))?;
            *self = Self::open(self.path.clone())?;
        }
        self.size += line.len() as u64;
        self.file.write_all(line.as_bytes())
    }
}

struct Logger {
    detailed: Mutex<Rotating>,
    failed: Mutex<Rotating>,
}

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        let ours = metadata.target().starts_with("ravenous");
        metadata.level() <= if ours { Level::Debug } else { Level::Warn }
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let level = match record.level() {
            Level::Warn => "WARNING",
            other => other.as_str(),
        };
        let line = format!(
            "{} {level:<8} {}: {}\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S,%3f"),
            record.target().replace("::", "."),
            record.args(),
        );
        if record.level() <= Level::Info {
            eprint!("{line}");
        }
        // A full disk must not take the app down with it
        let _ = self.detailed.lock().unwrap().write(&line);
        if record.target() == FAILED {
            let _ = self.failed.lock().unwrap().write(&line);
        }
    }

    fn flush(&self) {}
}

pub fn setup(logs_dir: &Path) -> anyhow::Result<()> {
    let logger = Logger {
        detailed: Mutex::new(Rotating::open(logs_dir.join("ravenous.log"))?),
        failed: Mutex::new(Rotating::open(logs_dir.join("failed_downloads.log"))?),
    };
    log::set_boxed_logger(Box::new(logger))?;
    log::set_max_level(LevelFilter::Debug);
    Ok(())
}

/// One short line saying what went wrong.
pub fn error_reason(error: &str) -> String {
    let line = error.trim().lines().next().unwrap_or("unknown error");
    if line.chars().count() > 120 {
        format!("{}...", line.chars().take(117).collect::<String>())
    } else {
        line.to_owned()
    }
}

/// A long text without its middle: the start names the command, the end says
/// what went wrong.
pub fn excerpt(text: &str, limit: usize) -> String {
    let length = text.chars().count();
    if length <= limit {
        return text.to_owned();
    }
    let start: String = text.chars().take(limit / 4).collect();
    let end: String = text.chars().skip(length - (limit - limit / 4)).collect();
    format!("{start}\n  [...] the log file has the rest\n{end}")
}

/// The frontend variation: short, friendly, no internals.
pub fn summarise_error(action: &str, error: &str) -> String {
    format!("{action} failed: {} — see the log file for full details.", error_reason(error))
}

/// The backend variation: everything we know, to both log files.
#[derive(Default)]
pub struct FailureDetail<'a> {
    pub action: &'a str,
    pub tweet_url: &'a str,
    pub media_url: &'a str,
    pub account: &'a str,
}

impl FailureDetail<'_> {
    /// Returns what it wrote.
    pub fn write(&self, error: &anyhow::Error) -> String {
        let mut lines = vec![format!("FAILED: {}", self.action)];
        for (label, value) in [
            ("tweet:    ", self.tweet_url),
            ("media:    ", self.media_url),
            ("account:  ", self.account),
        ] {
            if !value.is_empty() {
                lines.push(format!("  {label} {value}"));
            }
        }
        if let Some(tool) = error.downcast_ref::<crate::tools::ToolError>() {
            lines.push(format!("  command:   {}", tool.command));
            if let Some(code) = tool.exit_code {
                lines.push(format!("  exit code: {code}"));
            }
            lines.push(format!("  output:\n{}", tool.output));
        }
        lines.push(format!("  error:     {error:?}"));
        let text = lines.join("\n");
        log::error!(target: FAILED, "{text}");
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_reasons_are_cut_to_one_short_line() {
        assert_eq!(error_reason("boom\ndetails"), "boom");
        assert_eq!(error_reason(&"é".repeat(300)).chars().count(), 120);
        assert_eq!(error_reason(" "), "unknown error");
    }

    #[test]
    fn excerpts_keep_both_ends() {
        assert_eq!(excerpt("short", 8), "short");
        let cut = excerpt("éé middle, long gone, the end", 8);
        assert!(cut.starts_with("éé\n") && cut.ends_with("\nhe end"), "{cut}");
    }

    #[test]
    fn a_full_log_moves_aside() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("x.log");
        let mut log = Rotating::open(path.clone()).unwrap();
        log.write("old\n").unwrap();
        log.size = MAX_BYTES;
        log.write("new\n").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "new\n");
        assert_eq!(fs::read_to_string(dir.path().join("x.log.1")).unwrap(), "old\n");
    }
}
