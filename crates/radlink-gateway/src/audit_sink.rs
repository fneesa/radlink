//! Durable audit storage: JSON lines, one record per line, size-limited and hash-chained.
//!
//! Every record holds the hash of the previous one, so [`verify`] detects edited, reordered or
//! removed records. The chain has no secret key: someone who can write the file can also rebuild
//! the whole chain, and records cut off the END are not detectable. Copy the log elsewhere if you
//! need protection against that.
//!
//! If persisting fails the gateway refuses new TX (it keeps releasing PTT regardless).

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

#[derive(Debug, Clone, Default)]
pub struct AuditRecord {
    /// Increases by one per record within a process. Lets a retried batch be recognised.
    pub id: u64,
    /// UTC timestamp `YYYY-MM-DDTHH:MM:SSZ`.
    pub ts: String,
    pub radio: Option<u8>,
    pub kind: &'static str,
    pub operator: Option<String>,
    /// ID of the HTTP request that caused the event, if any.
    pub correlation: Option<String>,
    pub event: String,
}

pub trait AuditSink: Send {
    /// Persists all records or fails; a failed call is retried with the same records first.
    fn write(&mut self, records: &[AuditRecord]) -> io::Result<()>;
}

/// Written to every record.
#[derive(Debug, Clone)]
pub struct SinkMeta {
    pub gateway: String,
    /// Identifies one run of the process.
    pub boot: String,
}

#[derive(Debug, Clone, Copy)]
pub struct Rotation {
    pub max_bytes: u64,
    /// Number of rotated files (`.1` is the newest) kept next to the current one.
    pub keep: u32,
}

impl Default for Rotation {
    fn default() -> Self {
        Self { max_bytes: 10 * 1024 * 1024, keep: 10 }
    }
}

const GENESIS: &str = "0000000000000000000000000000000000000000000000000000000000000000";

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data).iter().map(|b| format!("{b:02x}")).collect()
}

/// `{...body}` becomes `{...body,"hash":"<hex>"}`. The hash covers the exact bytes of the body.
fn seal(body: &str) -> (String, String) {
    let hash = sha256_hex(body.as_bytes());
    (format!("{},\"hash\":\"{hash}\"}}\n", &body[..body.len() - 1]), hash)
}

/// Splits a sealed line into its body and hash; `None` if it carries no hash at the end.
fn unseal(line: &str) -> Option<(String, &str)> {
    let rest = line.strip_suffix("\"}")?;
    let at = rest.len().checked_sub(64)?;
    let (head, hash) = (rest.get(..at)?, rest.get(at..)?);
    let body = head.strip_suffix(",\"hash\":\"")?;
    Some((format!("{body}}}"), hash))
}

fn rotated(path: &Path, n: u32) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{n}"));
    PathBuf::from(name)
}

/// Append-only JSONL file with rotation. Existing records are never rewritten.
pub struct JsonlFileSink {
    path: PathBuf,
    meta: SinkMeta,
    rotation: Rotation,
    prev: String,
    /// Held while the sink lives: two writers would fork the chain.
    _lock: File,
}

impl JsonlFileSink {
    pub fn open(path: &Path, meta: SinkMeta, rotation: Rotation) -> io::Result<Self> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            fs::create_dir_all(dir)?;
        }
        let mut lock_name = path.as_os_str().to_owned();
        lock_name.push(".lock");
        let lock = OpenOptions::new().create(true).truncate(false).write(true).open(lock_name)?;
        lock.try_lock().map_err(|e| io::Error::other(format!("already used by another gateway: {e}")))?;
        // Fail at startup, not at the first TX, if the file is not writable.
        let mut f = OpenOptions::new().create(true).append(true).read(true).open(path)?;
        if ends_mid_line(&mut f)? {
            f.write_all(b"\n")?;
        }
        let prev = match last_hash(path)? {
            Some(h) => h,
            None if rotated(path, 1).exists() => last_hash(&rotated(path, 1))?.unwrap_or_else(|| GENESIS.into()),
            None => GENESIS.into(),
        };
        Ok(Self { path: path.to_path_buf(), meta, rotation, prev, _lock: lock })
    }

    fn rotate(&self) -> io::Result<()> {
        let keep = self.rotation.keep.max(1);
        for n in (1..keep).rev() {
            if rotated(&self.path, n).exists() {
                fs::rename(rotated(&self.path, n), rotated(&self.path, n + 1))?;
            }
        }
        fs::rename(&self.path, rotated(&self.path, 1))
    }
}

fn ends_mid_line(f: &mut File) -> io::Result<bool> {
    if f.metadata()?.len() == 0 {
        return Ok(false);
    }
    let mut last = [0];
    f.seek(SeekFrom::End(-1))?;
    f.read_exact(&mut last)?;
    Ok(last[0] != b'\n')
}

/// Hash of the last sealed record, looking only at the end of the file.
fn last_hash(path: &Path) -> io::Result<Option<String>> {
    const TAIL: u64 = 256 * 1024;
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(TAIL)))?;
    let mut buf = Vec::new();
    f.read_to_end(&mut buf)?;
    let text = String::from_utf8_lossy(&buf);
    Ok(text.lines().rev().find_map(|l| unseal(l).map(|(_, h)| h.to_string())))
}

impl AuditSink for JsonlFileSink {
    fn write(&mut self, records: &[AuditRecord]) -> io::Result<()> {
        if records.is_empty() {
            return Ok(());
        }
        let mut buf = String::new();
        let mut prev = self.prev.clone();
        for r in records {
            let body = json!({
                "seq": r.id, "ts": r.ts, "radio": r.radio, "kind": r.kind, "operator": r.operator,
                "correlation_id": r.correlation, "event": r.event, "gateway": self.meta.gateway,
                "boot": self.meta.boot, "version": env!("CARGO_PKG_VERSION"), "prev": prev,
            });
            let (line, hash) = seal(&body.to_string());
            buf.push_str(&line);
            prev = hash;
        }
        let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        if size > 0 && size + buf.len() as u64 > self.rotation.max_bytes {
            // Not being able to rotate must not stop the audit itself.
            if let Err(e) = self.rotate() {
                eprintln!("audit rotation failed: {e}; still appending to the current file");
            }
        }
        let mut f = OpenOptions::new().create(true).append(true).open(&self.path)?;
        let before = f.metadata()?.len();
        if let Err(e) = f.write_all(buf.as_bytes()).and_then(|()| f.sync_data()) {
            // Remove only what this call added; the whole batch is retried later.
            let _ = f.set_len(before);
            return Err(e);
        }
        self.prev = prev;
        Ok(())
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub records: usize,
    /// Records from before the hash chain existed. They are not protected.
    pub legacy: usize,
    /// Lines cut short by a crash or power loss.
    pub torn: usize,
}

/// The rotated files and the current one, oldest first.
fn files(path: &Path) -> Result<Vec<PathBuf>, String> {
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let name = path.file_name().and_then(|n| n.to_str()).ok_or("bad audit file name")?;
    let mut numbers: Vec<u32> = fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| e.ok()?.file_name().to_str()?.strip_prefix(name)?.strip_prefix('.')?.parse().ok())
        .collect();
    numbers.sort_unstable_by(|a, b| b.cmp(a));
    let mut files: Vec<PathBuf> = numbers.into_iter().map(|n| rotated(path, n)).collect();
    files.push(path.to_path_buf());
    Ok(files)
}

/// A stored record and its hash.
#[derive(Debug, Clone, PartialEq)]
pub struct Sealed {
    pub line: String,
    pub hash: String,
}

#[derive(Debug, Default, PartialEq)]
pub struct Tail {
    pub records: Vec<Sealed>,
    /// `after` was given but is not in the log any more, so records in between may be missing.
    pub gap: bool,
}

/// The records after the one with the hash `after`, or all of them. Records from before the hash
/// chain and torn lines are left out; a modified record is an error.
pub fn read_after(path: &Path, after: Option<&str>) -> Result<Tail, String> {
    if after.is_some() && last_hash(path).map_err(|e| e.to_string())?.as_deref() == after {
        return Ok(Tail::default());
    }
    // Newest file first, so a gateway that is almost up to date reads only one.
    let mut parts: Vec<Vec<Sealed>> = Vec::new();
    let mut found = false;
    for file in files(path)?.iter().rev() {
        let text = match fs::read_to_string(file) {
            // Renamed by a rotation just now; the next call sees it again.
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Err("the audit log was just rotated".into()),
            r => r.map_err(|e| format!("{}: {e}", file.display()))?,
        };
        let mut part = Vec::new();
        // The writer may be in the middle of the last line.
        for line in text.split_inclusive('\n').filter_map(|l| l.strip_suffix('\n')) {
            let Some((body, hash)) = unseal(line) else { continue };
            if sha256_hex(body.as_bytes()) != hash {
                return Err(format!("{}: a record was modified", file.display()));
            }
            if after == Some(hash) {
                found = true;
                part.clear();
            } else {
                part.push(Sealed { line: line.to_string(), hash: hash.to_string() });
            }
        }
        parts.push(part);
        if found {
            break;
        }
    }
    Ok(Tail { records: parts.into_iter().rev().flatten().collect(), gap: after.is_some() && !found })
}

/// Checks the hash chain over all rotated files and the current one, oldest first.
pub fn verify(path: &Path) -> Result<Report, String> {
    let files = files(path)?;
    let mut report = Report::default();
    let mut prev: Option<String> = None;
    for file in files {
        let text = fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        for (i, line) in text.lines().enumerate().filter(|(_, l)| !l.is_empty()) {
            let at = || format!("{}:{}", file.display(), i + 1);
            let Ok(value) = serde_json::from_str::<Value>(line) else {
                report.torn += 1;
                continue;
            };
            let Some((body, hash)) = unseal(line) else {
                if prev.is_some() {
                    return Err(format!("{}: record without a hash inside the chain", at()));
                }
                report.legacy += 1;
                continue;
            };
            if sha256_hex(body.as_bytes()) != hash {
                return Err(format!("{}: record was modified", at()));
            }
            // The oldest remaining record may follow files that were already deleted by rotation.
            if prev.as_deref().is_some_and(|p| value["prev"] != p) {
                return Err(format!("{}: records before this one are missing or reordered", at()));
            }
            prev = Some(hash.to_string());
            report.records += 1;
        }
    }
    Ok(report)
}

/// Runs a sink on its own thread and waits only a limited time for it. A hung disk therefore
/// counts as a failed write instead of blocking the PTT watchdog.
pub struct ThreadedSink {
    jobs: mpsc::Sender<Vec<AuditRecord>>,
    done: mpsc::Receiver<io::Result<()>>,
    timeout: Duration,
    /// Highest record ID handed to the thread whose result is still unknown.
    pending: Option<u64>,
    /// Highest record ID known to be stored.
    stored: u64,
}

impl ThreadedSink {
    pub fn new(mut inner: Box<dyn AuditSink>, timeout: Duration) -> Self {
        let (jobs, job_rx) = mpsc::channel::<Vec<AuditRecord>>();
        let (done_tx, done) = mpsc::channel();
        std::thread::spawn(move || {
            for batch in job_rx {
                if done_tx.send(inner.write(&batch)).is_err() {
                    return;
                }
            }
        });
        Self { jobs, done, timeout, pending: None, stored: 0 }
    }

    fn wait(&mut self, timeout: Duration) -> io::Result<()> {
        let Some(last) = self.pending else { return Ok(()) };
        match self.done.recv_timeout(timeout) {
            Ok(result) => {
                self.pending = None;
                if result.is_ok() {
                    self.stored = last;
                }
                result
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                Err(io::Error::new(io::ErrorKind::TimedOut, "audit storage is not responding"))
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(io::Error::other("audit thread stopped")),
        }
    }
}

impl AuditSink for ThreadedSink {
    fn write(&mut self, records: &[AuditRecord]) -> io::Result<()> {
        if let Err(e) = self.wait(Duration::ZERO) {
            // Still unknown: do not queue anything on top of a hung write, and do not wait again.
            if self.pending.is_some() {
                return Err(e);
            }
        }
        let new: Vec<_> = records.iter().filter(|r| r.id > self.stored).cloned().collect();
        let Some(last) = new.last().map(|r| r.id) else { return Ok(()) };
        self.jobs.send(new).map_err(|_| io::Error::other("audit thread stopped"))?;
        self.pending = Some(last);
        self.wait(self.timeout)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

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
    pub fn tmp(name: &str) -> TempDir {
        let d = std::env::temp_dir().join(format!("radlink-gw-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        TempDir(d)
    }

    fn rec(e: &str) -> AuditRecord {
        AuditRecord { id: 0, ts: "2026-12-07T00:00:00Z".into(), radio: Some(1), event: e.into(), ..Default::default() }
    }
    fn meta() -> SinkMeta {
        SinkMeta { gateway: "gw-1".into(), boot: "b1".into() }
    }
    fn open(p: &Path) -> JsonlFileSink {
        JsonlFileSink::open(p, meta(), Rotation::default()).unwrap()
    }

    #[test]
    fn file_sink_appends_and_never_overwrites() {
        let d = tmp("append");
        let path = d.0.join("nested").join("a.jsonl");
        open(&path).write(&[rec("first\nline")]).unwrap();
        open(&path).write(&[rec("second")]).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 2, "newline in an event must stay inside one JSON line");
        assert!(lines[0].contains("first\\nline"));
        assert!(lines[1].contains("\"radio\":1"));
        assert!(lines[1].contains("\"gateway\":\"gw-1\"") && lines[1].contains("\"version\":"));
    }

    #[test]
    fn unwritable_path_fails_at_open() {
        // A regular file used as a directory component cannot be created on any OS.
        let d = tmp("notdir");
        let file = d.0.join("f");
        fs::write(&file, b"x").unwrap();
        assert!(JsonlFileSink::open(&file.join("a.jsonl"), meta(), Rotation::default()).is_err());
    }

    #[test]
    fn chain_continues_after_reopen_and_detects_edits_and_deletions() {
        let d = tmp("chain");
        let path = d.0.join("a.jsonl");
        open(&path).write(&[rec("one"), rec("two")]).unwrap();
        open(&path).write(&[rec("three"), rec("four")]).unwrap();
        let good = fs::read_to_string(&path).unwrap();
        assert_eq!(verify(&path).unwrap(), Report { records: 4, legacy: 0, torn: 0 });

        fs::write(&path, good.replace("two", "TWO")).unwrap();
        assert!(verify(&path).unwrap_err().contains("a.jsonl:2"));
        let without_second: String =
            good.lines().enumerate().filter(|(i, _)| *i != 1).map(|(_, l)| format!("{l}\n")).collect();
        fs::write(&path, without_second).unwrap();
        assert!(verify(&path).is_err());
    }

    #[test]
    fn rotation_bounds_disk_use_and_keeps_the_chain() {
        let d = tmp("rotate");
        let path = d.0.join("a.jsonl");
        let mut s = JsonlFileSink::open(&path, meta(), Rotation { max_bytes: 1000, keep: 2 }).unwrap();
        for i in 0..40 {
            s.write(&[rec(&format!("event {i}"))]).unwrap();
        }
        drop(s);
        let mut names: Vec<_> =
            fs::read_dir(&d.0).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names, ["a.jsonl", "a.jsonl.1", "a.jsonl.2", "a.jsonl.lock"]);
        assert!(fs::metadata(&path).unwrap().len() <= 1000);
        verify(&path).unwrap();
        // A restart right after a rotation continues from the rotated file.
        fs::rename(d.0.join("a.jsonl.1"), d.0.join("a.jsonl.2")).unwrap();
        fs::rename(&path, d.0.join("a.jsonl.1")).unwrap();
        open(&path).write(&[rec("after restart")]).unwrap();
        verify(&path).unwrap();
        // Removing a file from the middle is detected.
        fs::remove_file(d.0.join("a.jsonl.1")).unwrap();
        assert!(verify(&path).is_err());
    }

    #[test]
    fn records_written_before_the_chain_existed_are_accepted_only_at_the_start() {
        let d = tmp("legacy");
        let path = d.0.join("a.jsonl");
        let old = "{\"event\":\"old\",\"radio\":1,\"ts\":\"x\"}\n";
        fs::write(&path, old).unwrap();
        open(&path).write(&[rec("new")]).unwrap();
        assert_eq!(verify(&path).unwrap(), Report { records: 1, legacy: 1, torn: 0 });
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, format!("{text}{old}")).unwrap();
        assert!(verify(&path).is_err());
    }

    #[test]
    fn a_line_torn_by_a_crash_does_not_swallow_the_next_record() {
        let d = tmp("torn");
        let path = d.0.join("a.jsonl");
        open(&path).write(&[rec("one"), rec("two")]).unwrap();
        let mut text = fs::read_to_string(&path).unwrap();
        text.push_str("{\"event\":\"cut o");
        fs::write(&path, text).unwrap();
        open(&path).write(&[rec("three")]).unwrap();
        assert_eq!(verify(&path).unwrap(), Report { records: 3, legacy: 0, torn: 1 });
    }

    #[test]
    fn two_gateways_cannot_share_one_audit_file() {
        let d = tmp("lock");
        let path = d.0.join("a.jsonl");
        let first = open(&path);
        assert!(JsonlFileSink::open(&path, meta(), Rotation::default()).is_err());
        drop(first);
        open(&path);
    }

    #[test]
    fn a_hung_disk_does_not_block_the_caller_and_nothing_is_written_twice() {
        let mem = MemSink::default();
        *mem.delay.lock().unwrap() = Duration::from_millis(300);
        let mut s = ThreadedSink::new(Box::new(mem.clone()), Duration::from_millis(50));
        let with_id = |id, e: &str| AuditRecord { id, ..rec(e) };
        let t = Instant::now();
        assert!(s.write(&[with_id(1, "one")]).is_err());
        assert!(s.write(&[with_id(1, "one"), with_id(2, "two")]).is_err(), "the first batch is still pending");
        assert!(t.elapsed() < Duration::from_millis(250));
        *mem.delay.lock().unwrap() = Duration::ZERO;
        std::thread::sleep(Duration::from_millis(400));
        s.write(&[with_id(1, "one"), with_id(2, "two")]).unwrap();
        assert_eq!(*mem.rows.lock().unwrap(), ["one", "two"]);
    }

    #[test]
    fn reading_after_a_record_crosses_rotated_files_and_reports_a_gap() {
        let d = tmp("after");
        let p = d.0.join("a.jsonl");
        let mut s = JsonlFileSink::open(&p, meta(), Rotation { max_bytes: 700, keep: 2 }).unwrap();
        let write = |s: &mut JsonlFileSink, from: u32, to: u32| {
            for i in from..to {
                s.write(&[rec(&format!("e{i}"))]).unwrap();
            }
        };
        write(&mut s, 0, 4);
        assert!(rotated(&p, 1).exists(), "the test needs a rotation");
        let all = read_after(&p, None).unwrap();
        assert_eq!((all.records.len(), all.gap), (4, false));
        let cursor = all.records[0].hash.clone();
        let rest = read_after(&p, Some(&cursor)).unwrap();
        assert_eq!((rest.records, rest.gap), (all.records[1..].to_vec(), false));
        assert_eq!(read_after(&p, Some(&all.records[3].hash)).unwrap(), Tail::default());
        // Half a line, as if the writer were busy.
        fs::OpenOptions::new().append(true).open(&p).unwrap().write_all(b"{\"seq\":9").unwrap();
        assert_eq!(read_after(&p, Some(&cursor)).unwrap().records.len(), 3);
        drop(s);
        let mut s = JsonlFileSink::open(&p, meta(), Rotation { max_bytes: 700, keep: 2 }).unwrap();
        write(&mut s, 4, 20);
        assert!(read_after(&p, Some(&cursor)).unwrap().gap, "rotated away before it was read");
        let text = fs::read_to_string(&p).unwrap().replace("e19", "eXX");
        fs::write(&p, text).unwrap();
        assert!(read_after(&p, None).unwrap_err().contains("modified"));
    }
}
