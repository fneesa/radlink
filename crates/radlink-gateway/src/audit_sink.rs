//! Durable audit storage. Append-only JSON lines; one record per line.
//!
//! The in-memory fleet audit stays the source of truth for the API. A sink only persists it.
//! If persisting fails the gateway refuses new TX (it keeps releasing PTT regardless).

use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde_json::json;

pub struct AuditRecord {
    /// UTC timestamp `YYYY-MM-DDTHH:MM:SSZ`.
    pub ts: String,
    pub radio: Option<u8>,
    pub event: String,
}

pub trait AuditSink: Send {
    /// Persists all records or fails; a failed call may be retried with the same records.
    fn write(&mut self, records: &[AuditRecord]) -> io::Result<()>;
}

/// Append-only JSONL file. Never truncates or rewrites existing content.
pub struct JsonlFileSink {
    path: PathBuf,
}

impl JsonlFileSink {
    pub fn open(path: &Path) -> io::Result<Self> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::create_dir_all(dir)?;
        }
        // Fail at startup, not at the first TX, if the file is not writable.
        OpenOptions::new().create(true).append(true).open(path)?;
        Ok(Self { path: path.to_path_buf() })
    }
}

impl AuditSink for JsonlFileSink {
    fn write(&mut self, records: &[AuditRecord]) -> io::Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let mut buf = String::new();
        for r in records {
            buf.push_str(&json!({ "ts": r.ts, "radio": r.radio, "event": r.event }).to_string());
            buf.push('\n');
        }
        let mut f = OpenOptions::new().create(true).append(true).open(&self.path)?;
        f.write_all(buf.as_bytes())?;
        f.sync_data()
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// In-memory sink for tests; `fail` makes every write error.
    #[derive(Clone, Default)]
    pub struct MemSink {
        pub rows: Arc<Mutex<Vec<String>>>,
        pub fail: Arc<Mutex<bool>>,
    }
    impl AuditSink for MemSink {
        fn write(&mut self, records: &[AuditRecord]) -> io::Result<()> {
            if *self.fail.lock().unwrap() {
                return Err(io::Error::other("disk full"));
            }
            self.rows.lock().unwrap().extend(records.iter().map(|r| r.event.clone()));
            Ok(())
        }
    }

    #[test]
    fn file_sink_appends_and_never_overwrites() {
        let dir = std::env::temp_dir().join(format!("radlink-audit-test-{}", std::process::id()));
        let path = dir.join("nested").join("a.jsonl");
        let rec = |e: &str| AuditRecord { ts: "2026-12-07T00:00:00Z".into(), radio: Some(1), event: e.into() };
        JsonlFileSink::open(&path).unwrap().write(&[rec("first\nline")]).unwrap();
        // Reopening must keep earlier content.
        JsonlFileSink::open(&path).unwrap().write(&[rec("second")]).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 2, "newline in an event must stay inside one JSON line");
        assert!(lines[0].contains("first\\nline"));
        assert!(lines[1].contains("\"radio\":1"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unwritable_path_fails_at_open() {
        // A regular file used as a directory component cannot be created on any OS.
        let file = std::env::temp_dir().join(format!("radlink-audit-notdir-{}", std::process::id()));
        fs::write(&file, b"x").unwrap();
        assert!(JsonlFileSink::open(&file.join("a.jsonl")).is_err());
        let _ = fs::remove_file(&file);
    }
}
