//! Radio protocol adapter framework (stage 2) with safety guards.
//!
//! This crate contains NO real radio protocol. A protocol may only be added from
//! official documentation and tested on a test radio. What lives here are the rules that every
//! adapter must obey:
//! - probing only goes through [`ProbeChannel`], which is limited by a budget (bytes, attempts, time);
//! - read/write is refused unless the adapter's capability status is at least `PartiallyVerified`;
//! - every read and write runs under one deadline for the whole operation;
//! - writing requires a [`WriteToken`] (user confirmation + a backup re-checked on disk, bound to one
//!   device) and is always followed by verification; an interruption or mismatch yields `NeedsManualCheck`, never success.

use std::time::{Duration, Instant};

use radlink_domain::Confidence;

mod backup;
pub use backup::{BackupArtifact, BackupError, DeviceIdentity};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    Timeout,
    Disconnected,
    Busy,
    Io(String),
}

/// Two-way byte transport (real serial or mock).
pub trait Transport: Send {
    fn write_all(&mut self, data: &[u8], timeout: Duration) -> Result<(), TransportError>;
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize, TransportError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CapabilityStatus {
    Unsupported,
    Unknown,
    Experimental,
    PartiallyVerified,
    Verified,
}

impl CapabilityStatus {
    pub fn is_trusted(self) -> bool {
        self >= Self::PartiallyVerified
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdapterCapabilities {
    pub identify: CapabilityStatus,
    pub read: CapabilityStatus,
    pub write: CapabilityStatus,
}

#[derive(Debug, Clone, Copy)]
pub struct ProbeBudget {
    pub max_bytes_sent: usize,
    pub max_attempts: u8,
    pub max_reads: u32,
    pub total_timeout: Duration,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProtocolError {
    BudgetExceeded(&'static str),
    Transport(TransportError),
    Malformed(String),
}

impl From<TransportError> for ProtocolError {
    fn from(e: TransportError) -> Self {
        Self::Transport(e)
    }
}

/// Probe channel: the only transport access for `probe`. Every send is checked against the budget
/// BEFORE bytes leave, so an adapter cannot send more than allowed.
pub struct ProbeChannel<'a> {
    transport: &'a mut dyn Transport,
    budget: ProbeBudget,
    started: Instant,
    bytes_sent: usize,
    attempts: u8,
    reads: u32,
}

impl<'a> ProbeChannel<'a> {
    pub fn new(transport: &'a mut dyn Transport, budget: ProbeBudget) -> Self {
        Self { transport, budget, started: Instant::now(), bytes_sent: 0, attempts: 0, reads: 0 }
    }

    fn remaining(&self) -> Option<Duration> {
        self.budget.total_timeout.checked_sub(self.started.elapsed())
    }

    pub fn send(&mut self, data: &[u8]) -> Result<(), ProtocolError> {
        let remaining = self.remaining().ok_or(ProtocolError::BudgetExceeded("time"))?;
        if self.attempts >= self.budget.max_attempts {
            return Err(ProtocolError::BudgetExceeded("attempts"));
        }
        if self.bytes_sent + data.len() > self.budget.max_bytes_sent {
            return Err(ProtocolError::BudgetExceeded("bytes"));
        }
        self.attempts += 1;
        self.bytes_sent += data.len();
        self.transport.write_all(data, remaining)?;
        Ok(())
    }

    pub fn receive(&mut self, buf: &mut [u8]) -> Result<usize, ProtocolError> {
        let remaining = self.remaining().ok_or(ProtocolError::BudgetExceeded("time"))?;
        if self.reads >= self.budget.max_reads {
            return Err(ProtocolError::BudgetExceeded("reads"));
        }
        self.reads += 1;
        Ok(self.transport.read(buf, remaining)?)
    }

    pub fn bytes_sent(&self) -> usize {
        self.bytes_sent
    }
}

/// Applies one deadline to a whole operation, however many transfers the adapter makes and
/// whatever timeout it passes to each.
struct DeadlineTransport<'a> {
    inner: &'a mut dyn Transport,
    deadline: Instant,
}

impl<'a> DeadlineTransport<'a> {
    fn new(inner: &'a mut dyn Transport, total: Duration) -> Self {
        Self { inner, deadline: Instant::now() + total }
    }
    fn clamp(&self, timeout: Duration) -> Result<Duration, TransportError> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            Err(TransportError::Timeout)
        } else {
            Ok(timeout.min(left))
        }
    }
}

impl Transport for DeadlineTransport<'_> {
    fn write_all(&mut self, data: &[u8], timeout: Duration) -> Result<(), TransportError> {
        let t = self.clamp(timeout)?;
        self.inner.write_all(data, t)
    }
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> Result<usize, TransportError> {
        let t = self.clamp(timeout)?;
        self.inner.read(buf, t)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeOutcome {
    Identified { model_hint: String, confidence: Confidence, raw: Vec<u8> },
    NoResponse,
    Unrecognized { raw: Vec<u8> },
    Aborted(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawImage(pub Vec<u8>);

/// What the user confirmed in the UI: write to this device, which has this backup.
#[derive(Debug, Clone)]
pub struct UserConfirmation {
    pub device: DeviceIdentity,
    pub backup: BackupArtifact,
}

/// Write token for one device. It cannot be created without a backup that verifies, and cannot be copied.
#[derive(Debug)]
pub struct WriteToken {
    device: DeviceIdentity,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenError {
    Backup(BackupError),
}

impl WriteToken {
    /// Re-reads the backup from disk; a missing, damaged or foreign backup yields no token.
    pub fn from_confirmation(c: &UserConfirmation) -> Result<Self, TokenError> {
        c.backup.load(&c.device).map_err(TokenError::Backup)?;
        Ok(Self { device: c.device.clone() })
    }
}

pub trait ProtocolAdapter: Send {
    fn family(&self) -> &'static str;
    fn capabilities(&self) -> AdapterCapabilities;
    fn probe(&mut self, ch: &mut ProbeChannel<'_>) -> Result<ProbeOutcome, ProtocolError>;
    fn read_image(&mut self, t: &mut dyn Transport, timeout: Duration) -> Result<RawImage, ProtocolError>;
    fn write_image(
        &mut self,
        t: &mut dyn Transport,
        image: &RawImage,
        token: &WriteToken,
        timeout: Duration,
    ) -> Result<(), ProtocolError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateError {
    NotTrusted {
        operation: &'static str,
        status: CapabilityStatus,
    },
    /// The token was issued for another device.
    WrongDevice,
    Protocol(ProtocolError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteOutcome {
    Verified,
    /// The write was interrupted or the read-back differs: the user must check the radio manually.
    NeedsManualCheck(String),
}

/// Runs adapter operations with every guard. This is the interface the UI uses.
pub struct Guarded<'a> {
    adapter: &'a mut dyn ProtocolAdapter,
}

impl<'a> Guarded<'a> {
    pub fn new(adapter: &'a mut dyn ProtocolAdapter) -> Self {
        Self { adapter }
    }

    pub fn identify(&mut self, t: &mut dyn Transport, budget: ProbeBudget) -> Result<ProbeOutcome, GateError> {
        let status = self.adapter.capabilities().identify;
        // Probing is only allowed on adapters that are not marked unsupported.
        if status == CapabilityStatus::Unsupported {
            return Err(GateError::NotTrusted { operation: "identify", status });
        }
        let mut ch = ProbeChannel::new(t, budget);
        self.adapter.probe(&mut ch).map_err(GateError::Protocol)
    }

    pub fn read(&mut self, t: &mut dyn Transport, timeout: Duration) -> Result<RawImage, GateError> {
        let status = self.adapter.capabilities().read;
        if !status.is_trusted() {
            return Err(GateError::NotTrusted { operation: "read", status });
        }
        self.adapter.read_image(&mut DeadlineTransport::new(t, timeout), timeout).map_err(GateError::Protocol)
    }

    /// Write, then read back and compare. `target` is the device identified just before writing;
    /// `timeout` covers the write and the read-back together.
    pub fn write_and_verify(
        &mut self,
        t: &mut dyn Transport,
        target: &DeviceIdentity,
        image: &RawImage,
        token: WriteToken,
        timeout: Duration,
    ) -> Result<WriteOutcome, GateError> {
        let caps = self.adapter.capabilities();
        if !caps.write.is_trusted() {
            return Err(GateError::NotTrusted { operation: "write", status: caps.write });
        }
        if !caps.read.is_trusted() {
            return Err(GateError::NotTrusted { operation: "read-back", status: caps.read });
        }
        if token.device != *target {
            return Err(GateError::WrongDevice);
        }
        let t = &mut DeadlineTransport::new(t, timeout);
        if let Err(e) = self.adapter.write_image(t, image, &token, timeout) {
            return Ok(WriteOutcome::NeedsManualCheck(format!("write interrupted: {e:?}")));
        }
        match self.adapter.read_image(t, timeout) {
            Ok(back) if back == *image => Ok(WriteOutcome::Verified),
            Ok(_) => Ok(WriteOutcome::NeedsManualCheck("read-back differs from what was written".into())),
            Err(e) => Ok(WriteOutcome::NeedsManualCheck(format!("read-back failed: {e:?}"))),
        }
    }
}

/// Mock transport for tests. All data from here is `synthetic`, not hardware evidence.
pub mod mock {
    use super::*;

    #[derive(Default)]
    pub struct MockTransport {
        pub sent: Vec<u8>,
        pub replies: Vec<Vec<u8>>,
        pub fail_writes: bool,
    }

    impl Transport for MockTransport {
        fn write_all(&mut self, data: &[u8], _t: Duration) -> Result<(), TransportError> {
            if self.fail_writes {
                return Err(TransportError::Disconnected);
            }
            self.sent.extend_from_slice(data);
            Ok(())
        }
        fn read(&mut self, buf: &mut [u8], _t: Duration) -> Result<usize, TransportError> {
            if self.replies.is_empty() {
                return Err(TransportError::Timeout);
            }
            let r = self.replies.remove(0);
            let n = r.len().min(buf.len());
            buf[..n].copy_from_slice(&r[..n]);
            Ok(n)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mock::MockTransport;
    use super::*;

    const T: Duration = Duration::from_secs(1);

    /// Synthetic adapter; not a real radio protocol.
    struct Fake {
        caps: AdapterCapabilities,
        image: Vec<u8>,
        corrupt_on_write: bool,
        truncate_on_write: bool,
        probe_payload: Vec<u8>,
    }

    impl Fake {
        fn new(read: CapabilityStatus, write: CapabilityStatus) -> Self {
            Self {
                caps: AdapterCapabilities { identify: CapabilityStatus::Experimental, read, write },
                image: vec![1, 2, 3],
                corrupt_on_write: false,
                truncate_on_write: false,
                probe_payload: vec![0xAA],
            }
        }
    }

    impl ProtocolAdapter for Fake {
        fn family(&self) -> &'static str {
            "synthetic"
        }
        fn capabilities(&self) -> AdapterCapabilities {
            self.caps
        }
        fn probe(&mut self, ch: &mut ProbeChannel<'_>) -> Result<ProbeOutcome, ProtocolError> {
            ch.send(&self.probe_payload.clone())?;
            ch.send(&self.probe_payload.clone())?;
            Ok(ProbeOutcome::NoResponse)
        }
        fn read_image(&mut self, _t: &mut dyn Transport, _: Duration) -> Result<RawImage, ProtocolError> {
            Ok(RawImage(self.image.clone()))
        }
        fn write_image(
            &mut self,
            t: &mut dyn Transport,
            image: &RawImage,
            _token: &WriteToken,
            timeout: Duration,
        ) -> Result<(), ProtocolError> {
            t.write_all(&image.0, timeout)?;
            self.image = if self.corrupt_on_write { vec![9] } else { image.0.clone() };
            if self.truncate_on_write {
                self.image.pop();
            }
            Ok(())
        }
    }

    struct TempDir(std::path::PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn tmp() -> TempDir {
        use std::sync::atomic::{AtomicU32, Ordering};
        static N: AtomicU32 = AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        TempDir(std::env::temp_dir().join(format!("radlink-backup-{}-{n}", std::process::id())))
    }

    fn device() -> DeviceIdentity {
        DeviceIdentity::new("synthetic", "test radio", "SN-1").unwrap()
    }

    fn confirm(device: DeviceIdentity, backup: &BackupArtifact) -> UserConfirmation {
        UserConfirmation { device, backup: backup.clone() }
    }

    fn token() -> WriteToken {
        let d = tmp();
        let b = BackupArtifact::save(&d.0, &device(), &RawImage(vec![1, 2, 3])).unwrap();
        WriteToken::from_confirmation(&confirm(device(), &b)).unwrap()
    }

    #[test]
    fn probe_budget_blocks_bytes_before_they_leave() {
        let mut t = MockTransport::default();
        let mut fake = Fake::new(CapabilityStatus::Unknown, CapabilityStatus::Unknown);
        let budget = ProbeBudget { max_bytes_sent: 1, max_attempts: 5, max_reads: 5, total_timeout: T };
        let r = Guarded::new(&mut fake).identify(&mut t, budget);
        assert_eq!(r, Err(GateError::Protocol(ProtocolError::BudgetExceeded("bytes"))));
        assert_eq!(t.sent, vec![0xAA], "only the first byte may leave");
    }

    #[test]
    fn probe_attempt_limit_is_enforced() {
        let mut t = MockTransport::default();
        let mut fake = Fake::new(CapabilityStatus::Unknown, CapabilityStatus::Unknown);
        let budget = ProbeBudget { max_bytes_sent: 100, max_attempts: 1, max_reads: 5, total_timeout: T };
        let r = Guarded::new(&mut fake).identify(&mut t, budget);
        assert_eq!(r, Err(GateError::Protocol(ProtocolError::BudgetExceeded("attempts"))));
        assert_eq!(t.sent.len(), 1);
    }

    #[test]
    fn read_is_refused_for_experimental_adapter() {
        let mut t = MockTransport::default();
        let mut fake = Fake::new(CapabilityStatus::Experimental, CapabilityStatus::Unknown);
        let r = Guarded::new(&mut fake).read(&mut t, T);
        assert!(matches!(r, Err(GateError::NotTrusted { operation: "read", .. })));
        assert!(t.sent.is_empty());
    }

    #[test]
    fn write_is_refused_unless_trusted_and_sends_nothing() {
        let mut t = MockTransport::default();
        let mut fake = Fake::new(CapabilityStatus::Verified, CapabilityStatus::Experimental);
        let r = Guarded::new(&mut fake).write_and_verify(&mut t, &device(), &RawImage(vec![1]), token(), T);
        assert!(matches!(r, Err(GateError::NotTrusted { operation: "write", .. })));
        assert!(t.sent.is_empty());
    }

    #[test]
    fn device_identity_needs_every_part() {
        assert!(DeviceIdentity::new("synthetic", " ", "SN-1").is_none());
        assert!(DeviceIdentity::new("synthetic", "test radio", "").is_none());
    }

    #[test]
    fn token_needs_a_backup_that_is_still_on_disk_and_unchanged() {
        let d = tmp();
        let b = BackupArtifact::save(&d.0, &device(), &RawImage(vec![1, 2, 3])).unwrap();
        assert!(WriteToken::from_confirmation(&confirm(device(), &b)).is_ok());
        std::fs::write(b.image_path(), [1, 2, 4]).unwrap();
        assert_eq!(
            WriteToken::from_confirmation(&confirm(device(), &b)).unwrap_err(),
            TokenError::Backup(BackupError::Corrupt)
        );
        std::fs::remove_file(b.image_path()).unwrap();
        assert!(matches!(
            WriteToken::from_confirmation(&confirm(device(), &b)).unwrap_err(),
            TokenError::Backup(BackupError::Io(_))
        ));
    }

    #[test]
    fn token_refuses_a_backup_of_another_device() {
        let d = tmp();
        let other = DeviceIdentity::new("synthetic", "test radio", "SN-2").unwrap();
        let b = BackupArtifact::save(&d.0, &other, &RawImage(vec![1])).unwrap();
        assert_eq!(
            WriteToken::from_confirmation(&confirm(device(), &b)).unwrap_err(),
            TokenError::Backup(BackupError::WrongDevice)
        );
    }

    #[test]
    fn empty_backup_is_refused() {
        let d = tmp();
        assert_eq!(BackupArtifact::save(&d.0, &device(), &RawImage(vec![])).unwrap_err(), BackupError::Empty);
    }

    #[test]
    fn backup_can_be_reopened_from_its_metadata_and_never_overwrites_another() {
        let d = tmp();
        let a = BackupArtifact::save(&d.0, &device(), &RawImage(vec![1, 2])).unwrap();
        let b = BackupArtifact::save(&d.0, &device(), &RawImage(vec![3, 4])).unwrap();
        assert_ne!(a.image_path(), b.image_path());
        let again = BackupArtifact::open(a.metadata_path()).unwrap();
        assert_eq!(again, a);
        assert_eq!(again.load(&device()).unwrap(), RawImage(vec![1, 2]));
    }

    #[test]
    fn token_is_bound_to_the_device_it_was_issued_for() {
        let mut t = MockTransport::default();
        let mut fake = Fake::new(CapabilityStatus::Verified, CapabilityStatus::Verified);
        let other = DeviceIdentity::new("synthetic", "test radio", "SN-2").unwrap();
        let r = Guarded::new(&mut fake).write_and_verify(&mut t, &other, &RawImage(vec![7]), token(), T);
        assert_eq!(r, Err(GateError::WrongDevice));
        assert!(t.sent.is_empty());
    }

    #[test]
    fn probe_read_limit_is_enforced() {
        let mut t = MockTransport { replies: vec![vec![1]; 10], ..Default::default() };
        let mut ch = ProbeChannel::new(
            &mut t,
            ProbeBudget { max_bytes_sent: 1, max_attempts: 1, max_reads: 2, total_timeout: T },
        );
        let mut buf = [0; 4];
        ch.receive(&mut buf).unwrap();
        ch.receive(&mut buf).unwrap();
        assert_eq!(ch.receive(&mut buf), Err(ProtocolError::BudgetExceeded("reads")));
    }

    /// Reads one byte at a time forever, passing the full timeout each time like a naive adapter.
    struct Dribble;
    impl ProtocolAdapter for Dribble {
        fn family(&self) -> &'static str {
            "synthetic"
        }
        fn capabilities(&self) -> AdapterCapabilities {
            let v = CapabilityStatus::Verified;
            AdapterCapabilities { identify: v, read: v, write: v }
        }
        fn probe(&mut self, _: &mut ProbeChannel<'_>) -> Result<ProbeOutcome, ProtocolError> {
            Ok(ProbeOutcome::NoResponse)
        }
        fn read_image(&mut self, t: &mut dyn Transport, timeout: Duration) -> Result<RawImage, ProtocolError> {
            loop {
                t.read(&mut [0; 1], timeout)?;
            }
        }
        fn write_image(
            &mut self,
            t: &mut dyn Transport,
            _: &RawImage,
            _: &WriteToken,
            timeout: Duration,
        ) -> Result<(), ProtocolError> {
            self.read_image(t, timeout).map(|_| ())
        }
    }
    struct Endless;
    impl Transport for Endless {
        fn write_all(&mut self, _: &[u8], _: Duration) -> Result<(), TransportError> {
            Ok(())
        }
        fn read(&mut self, _: &mut [u8], _: Duration) -> Result<usize, TransportError> {
            std::thread::sleep(Duration::from_millis(1));
            Ok(1)
        }
    }

    #[test]
    fn the_timeout_covers_the_whole_operation() {
        let limit = Duration::from_millis(50);
        let r = Guarded::new(&mut Dribble).read(&mut Endless, limit);
        assert_eq!(r, Err(GateError::Protocol(ProtocolError::Transport(TransportError::Timeout))));
        let r =
            Guarded::new(&mut Dribble).write_and_verify(&mut Endless, &device(), &RawImage(vec![1]), token(), limit);
        assert!(matches!(r, Ok(WriteOutcome::NeedsManualCheck(_))));
    }

    #[test]
    fn partial_readback_needs_manual_check() {
        let mut t = MockTransport::default();
        let mut fake = Fake::new(CapabilityStatus::Verified, CapabilityStatus::Verified);
        fake.truncate_on_write = true;
        let r = Guarded::new(&mut fake).write_and_verify(&mut t, &device(), &RawImage(vec![7, 8]), token(), T);
        assert!(matches!(r, Ok(WriteOutcome::NeedsManualCheck(_))));
    }

    #[test]
    fn verified_write_roundtrip() {
        let mut t = MockTransport::default();
        let mut fake = Fake::new(CapabilityStatus::PartiallyVerified, CapabilityStatus::PartiallyVerified);
        let r = Guarded::new(&mut fake).write_and_verify(&mut t, &device(), &RawImage(vec![7, 8]), token(), T);
        assert_eq!(r, Ok(WriteOutcome::Verified));
    }

    #[test]
    fn interrupted_write_needs_manual_check() {
        let mut t = MockTransport { fail_writes: true, ..Default::default() };
        let mut fake = Fake::new(CapabilityStatus::Verified, CapabilityStatus::Verified);
        let r = Guarded::new(&mut fake).write_and_verify(&mut t, &device(), &RawImage(vec![7]), token(), T);
        assert!(matches!(r, Ok(WriteOutcome::NeedsManualCheck(_))));
    }

    #[test]
    fn readback_mismatch_needs_manual_check() {
        let mut t = MockTransport::default();
        let mut fake = Fake::new(CapabilityStatus::Verified, CapabilityStatus::Verified);
        fake.corrupt_on_write = true;
        let r = Guarded::new(&mut fake).write_and_verify(&mut t, &device(), &RawImage(vec![7]), token(), T);
        assert!(matches!(r, Ok(WriteOutcome::NeedsManualCheck(_))));
    }
}
