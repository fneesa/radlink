//! Helpers for tests, also those of other crates.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use std::{fs, io};

use crate::audit_sink::{AuditRecord, AuditSink};

/// In-memory sink for tests; `fail` makes every write error, `delay` makes it slow.
#[derive(Clone, Default)]
pub struct MemSink {
    pub rows: Arc<Mutex<Vec<String>>>,
    pub fail: Arc<Mutex<bool>>,
    pub delay: Arc<Mutex<Duration>>,
}
impl AuditSink for MemSink {
    fn write(&mut self, records: &[AuditRecord]) -> io::Result<()> {
        let d = *self.delay.lock().unwrap();
        std::thread::sleep(d);
        if *self.fail.lock().unwrap() {
            return Err(io::Error::other("disk full"));
        }
        self.rows.lock().unwrap().extend(records.iter().map(|r| r.event.clone()));
        Ok(())
    }
}

pub struct TempDir(pub PathBuf);
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
/// A new directory with every call: tests that share a helper run at the same time.
pub fn tmp(name: &str) -> TempDir {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let d = std::env::temp_dir().join(format!("radlink-gw-{name}-{}-{n}", std::process::id()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    TempDir(d)
}

/// Writes a token file that is not writable by others, whatever the umask.
pub fn write_file(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}
