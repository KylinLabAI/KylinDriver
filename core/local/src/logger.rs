//! Redacting core logger (tech_design.md §6.6).

use crate::error::Result;
use crate::model::now_ms;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(i32)]
pub enum Level {
    Error = 0,
    Warn = 1,
    Info = 2,
    Debug = 3,
    Trace = 4,
}

impl Level {
    pub fn from_i32(value: i32) -> Level {
        match value {
            0 => Level::Error,
            1 => Level::Warn,
            2 => Level::Info,
            3 => Level::Debug,
            _ => Level::Trace,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Level::Error => "ERROR",
            Level::Warn => "WARN",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
            Level::Trace => "TRACE",
        }
    }
}

/// Logger contract: callers pass structured, already-redacted messages.
/// Content bytes, tokens, and account identifiers must never reach this API.
pub trait Logger: Send + Sync {
    fn log(&self, level: Level, trace_id: &str, message: &str);
}

pub struct NullLogger;

impl Logger for NullLogger {
    fn log(&self, _level: Level, _trace_id: &str, _message: &str) {}
}

/// Minimal local-file sink. The file lives under the client data directory.
pub struct FileLogger {
    file: Mutex<File>,
    level: Level,
}

impl FileLogger {
    pub fn new(path: &Path, level: Level) -> Result<FileLogger> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        Ok(FileLogger {
            file: Mutex::new(file),
            level,
        })
    }
}

impl Logger for FileLogger {
    fn log(&self, level: Level, trace_id: &str, message: &str) {
        if level > self.level {
            return;
        }
        if let Ok(mut file) = self.file.lock() {
            let _ = writeln!(
                file,
                "{} {} trace={} {}",
                now_ms(),
                level.as_str(),
                trace_id,
                redact_message(message)
            );
        }
    }
}

/// Defense in depth: strip the most common secret shapes from a log line.
pub fn redact_message(message: &str) -> String {
    let mut out = message.replace('\n', " ");
    for marker in ["Bearer ", "Basic "] {
        let mut search_from = 0usize;
        while let Some(relative) = out[search_from..].find(marker) {
            let start = search_from + relative + marker.len();
            let end = out[start..]
                .find(|c: char| c.is_whitespace())
                .map(|n| start + n)
                .unwrap_or(out.len());
            if out[start..end].starts_with('<') {
                search_from = end;
                continue;
            }
            out.replace_range(start..end, "<redacted>");
            search_from = start + "<redacted>".len();
        }
    }
    out
}

/// Redact a value while keeping enough prefix to correlate records.
pub fn redact(value: &str) -> String {
    let prefix: String = value.chars().take(2).collect();
    if value.chars().count() <= 2 {
        "<redacted>".to_string()
    } else {
        format!("{prefix}***")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearer_tokens_are_redacted() {
        let out = redact_message("request failed Authorization: Bearer abc.def.ghi status=401");
        assert!(!out.contains("abc.def.ghi"));
        assert!(out.contains("Bearer <redacted>"));
    }

    #[test]
    fn short_values_are_fully_redacted() {
        assert_eq!(redact("ab"), "<redacted>");
        assert_eq!(redact("abcdef"), "ab***");
    }

    #[test]
    fn file_logger_respects_level_and_redacts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kylindriver.log");
        let logger = FileLogger::new(&path, Level::Info).unwrap();
        logger.log(Level::Info, "t1", "connected with Bearer secret-token");
        logger.log(Level::Trace, "t1", "trace-detail");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("connected with Bearer <redacted>"));
        assert!(!text.contains("secret-token"));
        assert!(!text.contains("trace-detail"));
        assert!(text.contains("trace=t1"));
    }

    #[test]
    fn null_logger_is_a_noop() {
        NullLogger.log(Level::Error, "t", "nothing");
    }
}
