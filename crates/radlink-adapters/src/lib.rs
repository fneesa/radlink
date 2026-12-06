//! Kerangka adapter protokol radio (Tahap 2) dengan penjaga keamanan.
//!
//! Crate ini TIDAK berisi protokol radio nyata. Protokol hanya boleh ditambahkan dari
//! dokumentasi resmi dan diuji pada radio uji. Yang ada di sini adalah aturan yang harus
//! ditaati semua adapter:
//! - probe hanya lewat [`ProbeChannel`] yang dibatasi anggaran (byte, percobaan, waktu);
//! - baca/tulis ditolak bila status kapabilitas adapter belum `PartiallyVerified`;
//! - tulis wajib [`WriteToken`] (konfirmasi pengguna + cadangan tersimpan) dan selalu
//!   diikuti verifikasi; gangguan atau selisih menghasilkan `NeedsManualCheck`, bukan sukses.

use std::time::{Duration, Instant};

use radlink_domain::Confidence;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    Timeout,
    Disconnected,
    Busy,
    Io(String),
}

/// Transport byte dua arah (serial nyata atau mock).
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

/// Saluran probe: satu-satunya akses transport bagi `probe`. Setiap kirim dicek terhadap anggaran
/// SEBELUM byte keluar, sehingga adapter tidak dapat mengirim lebih dari yang diizinkan.
pub struct ProbeChannel<'a> {
    transport: &'a mut dyn Transport,
    budget: ProbeBudget,
    started: Instant,
    bytes_sent: usize,
    attempts: u8,
}

impl<'a> ProbeChannel<'a> {
    pub fn new(transport: &'a mut dyn Transport, budget: ProbeBudget) -> Self {
        Self { transport, budget, started: Instant::now(), bytes_sent: 0, attempts: 0 }
    }

    fn remaining(&self) -> Option<Duration> {
        self.budget.total_timeout.checked_sub(self.started.elapsed())
    }

    pub fn send(&mut self, data: &[u8]) -> Result<(), ProtocolError> {
        let remaining = self.remaining().ok_or(ProtocolError::BudgetExceeded("waktu"))?;
        if self.attempts >= self.budget.max_attempts {
            return Err(ProtocolError::BudgetExceeded("percobaan"));
        }
        if self.bytes_sent + data.len() > self.budget.max_bytes_sent {
            return Err(ProtocolError::BudgetExceeded("byte"));
        }
        self.attempts += 1;
        self.bytes_sent += data.len();
        self.transport.write_all(data, remaining)?;
        Ok(())
    }

    pub fn receive(&mut self, buf: &mut [u8]) -> Result<usize, ProtocolError> {
        let remaining = self.remaining().ok_or(ProtocolError::BudgetExceeded("waktu"))?;
        Ok(self.transport.read(buf, remaining)?)
    }

    pub fn bytes_sent(&self) -> usize {
        self.bytes_sent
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

/// Bukti konfirmasi pengguna untuk menulis. Dibuat oleh UI setelah dialog konfirmasi.
#[derive(Debug, Clone)]
pub struct UserConfirmation {
    pub device_label: String,
    pub backup_saved: bool,
}

/// Token tulis. Tidak dapat dibuat tanpa konfirmasi yang valid; tidak dapat disalin.
#[derive(Debug)]
pub struct WriteToken(());

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenError {
    NoBackup,
    NoDevice,
}

impl WriteToken {
    pub fn from_confirmation(c: &UserConfirmation) -> Result<Self, TokenError> {
        if c.device_label.trim().is_empty() {
            return Err(TokenError::NoDevice);
        }
        if !c.backup_saved {
            return Err(TokenError::NoBackup);
        }
        Ok(Self(()))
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
    NotTrusted { operation: &'static str, status: CapabilityStatus },
    Protocol(ProtocolError),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WriteOutcome {
    Verified,
    /// Tulis terganggu atau hasil baca ulang berbeda: pengguna harus memeriksa radio manual.
    NeedsManualCheck(String),
}

/// Menjalankan operasi adapter dengan semua penjaga. Antarmuka inilah yang dipakai UI.
pub struct Guarded<'a> {
    adapter: &'a mut dyn ProtocolAdapter,
}

impl<'a> Guarded<'a> {
    pub fn new(adapter: &'a mut dyn ProtocolAdapter) -> Self {
        Self { adapter }
    }

    pub fn identify(&mut self, t: &mut dyn Transport, budget: ProbeBudget) -> Result<ProbeOutcome, GateError> {
        let status = self.adapter.capabilities().identify;
        // Probe hanya boleh pada adapter yang tidak ditandai tidak didukung.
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
        self.adapter.read_image(t, timeout).map_err(GateError::Protocol)
    }

    /// Tulis lalu baca ulang dan bandingkan.
    pub fn write_and_verify(
        &mut self,
        t: &mut dyn Transport,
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
        if let Err(e) = self.adapter.write_image(t, image, &token, timeout) {
            return Ok(WriteOutcome::NeedsManualCheck(format!("tulis terganggu: {e:?}")));
        }
        match self.adapter.read_image(t, timeout) {
            Ok(back) if back == *image => Ok(WriteOutcome::Verified),
            Ok(_) => Ok(WriteOutcome::NeedsManualCheck("hasil baca ulang berbeda dari yang ditulis".into())),
            Err(e) => Ok(WriteOutcome::NeedsManualCheck(format!("baca ulang gagal: {e:?}"))),
        }
    }
}

/// Transport tiruan untuk uji. Semua data dari sini bersifat `synthetic`, bukan bukti hardware.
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

    /// Adapter sintetis; bukan protokol radio nyata.
    struct Fake {
        caps: AdapterCapabilities,
        image: Vec<u8>,
        corrupt_on_write: bool,
        probe_payload: Vec<u8>,
    }

    impl Fake {
        fn new(read: CapabilityStatus, write: CapabilityStatus) -> Self {
            Self {
                caps: AdapterCapabilities { identify: CapabilityStatus::Experimental, read, write },
                image: vec![1, 2, 3],
                corrupt_on_write: false,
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
            Ok(())
        }
    }

    fn token() -> WriteToken {
        WriteToken::from_confirmation(&UserConfirmation { device_label: "HT uji".into(), backup_saved: true }).unwrap()
    }

    #[test]
    fn probe_budget_blocks_bytes_before_they_leave() {
        let mut t = MockTransport::default();
        let mut fake = Fake::new(CapabilityStatus::Unknown, CapabilityStatus::Unknown);
        let budget = ProbeBudget { max_bytes_sent: 1, max_attempts: 5, total_timeout: T };
        let r = Guarded::new(&mut fake).identify(&mut t, budget);
        assert_eq!(r, Err(GateError::Protocol(ProtocolError::BudgetExceeded("byte"))));
        assert_eq!(t.sent, vec![0xAA], "hanya byte pertama yang boleh keluar");
    }

    #[test]
    fn probe_attempt_limit_is_enforced() {
        let mut t = MockTransport::default();
        let mut fake = Fake::new(CapabilityStatus::Unknown, CapabilityStatus::Unknown);
        let budget = ProbeBudget { max_bytes_sent: 100, max_attempts: 1, total_timeout: T };
        let r = Guarded::new(&mut fake).identify(&mut t, budget);
        assert_eq!(r, Err(GateError::Protocol(ProtocolError::BudgetExceeded("percobaan"))));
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
        let r = Guarded::new(&mut fake).write_and_verify(&mut t, &RawImage(vec![1]), token(), T);
        assert!(matches!(r, Err(GateError::NotTrusted { operation: "write", .. })));
        assert!(t.sent.is_empty());
    }

    #[test]
    fn token_requires_backup_and_device() {
        let no_backup = UserConfirmation { device_label: "x".into(), backup_saved: false };
        assert_eq!(WriteToken::from_confirmation(&no_backup).unwrap_err(), TokenError::NoBackup);
        let no_dev = UserConfirmation { device_label: " ".into(), backup_saved: true };
        assert_eq!(WriteToken::from_confirmation(&no_dev).unwrap_err(), TokenError::NoDevice);
    }

    #[test]
    fn verified_write_roundtrip() {
        let mut t = MockTransport::default();
        let mut fake = Fake::new(CapabilityStatus::PartiallyVerified, CapabilityStatus::PartiallyVerified);
        let r = Guarded::new(&mut fake).write_and_verify(&mut t, &RawImage(vec![7, 8]), token(), T);
        assert_eq!(r, Ok(WriteOutcome::Verified));
    }

    #[test]
    fn interrupted_write_needs_manual_check() {
        let mut t = MockTransport { fail_writes: true, ..Default::default() };
        let mut fake = Fake::new(CapabilityStatus::Verified, CapabilityStatus::Verified);
        let r = Guarded::new(&mut fake).write_and_verify(&mut t, &RawImage(vec![7]), token(), T);
        assert!(matches!(r, Ok(WriteOutcome::NeedsManualCheck(_))));
    }

    #[test]
    fn readback_mismatch_needs_manual_check() {
        let mut t = MockTransport::default();
        let mut fake = Fake::new(CapabilityStatus::Verified, CapabilityStatus::Verified);
        fake.corrupt_on_write = true;
        let r = Guarded::new(&mut fake).write_and_verify(&mut t, &RawImage(vec![7]), token(), T);
        assert!(matches!(r, Ok(WriteOutcome::NeedsManualCheck(_))));
    }
}
