# 03 — Kontrak Trait Rust (Rancangan)

Sketsa antarmuka untuk Device Monitor, Port Manager, Cable Identification, Protocol Adapter, dan Radio Core. Ini **bukan kode produksi**; tujuannya menetapkan batas tanggung jawab dan aturan keamanan sebelum implementasi.

Prinsip yang berlaku untuk semua trait:
- Setiap operasi I/O menerima `timeout` dan mengembalikan error terstruktur (`enum`, bukan `String`).
- Tidak ada trait yang mengizinkan tulis tanpa `WriteToken` yang hanya bisa dibuat setelah konfirmasi pengguna.
- Operasi deteksi memakai tipe transport yang dibatasi read-only (lihat §2).

## 1. Domain dasar (netral merek)

```rust
/// Identitas perangkat USB sebagaimana dilaporkan OS.
pub struct UsbDescriptor {
    pub vid: u16,
    pub pid: u16,
    pub manufacturer: Option<String>,
    pub product: Option<String>,
    pub serial: Option<String>,   // disamarkan saat diekspor
    pub instance_id: String,      // ID instans PnP Windows
}

/// Port serial yang terhubung ke perangkat.
pub struct PortInfo {
    pub name: String,             // mis. "COMx" (nilai contoh, bukan asumsi)
    pub usb: Option<UsbDescriptor>,
}

/// Tingkat keyakinan — bukan boolean.
pub enum Confidence { Low, Medium, High, Certain }

pub enum CapabilityStatus {
    Unknown,
    Experimental,
    PartiallyVerified,
    Verified,
    Unsupported,
}
```

## 2. Transport

```rust
/// Transport byte dua arah. Implementasi serial dan mock.
pub trait Transport: Send {
    fn write_all(&mut self, data: &[u8], timeout: Duration) -> Result<(), TransportError>;
    fn read_exact(&mut self, buf: &mut [u8], timeout: Duration) -> Result<(), TransportError>;
    fn close(&mut self) -> Result<(), TransportError>;
}

/// Transport yang dibuka untuk fase deteksi pasif.
/// Hanya menyediakan read & write tanpa payload tulis; implementasi memfilter
/// kirim byte yang tidak diizinkan oleh ProbeBudget.
pub trait ProbeTransport: Transport {}
```

Catatan: pembatasan "read-only" pada fase deteksi harus ditegakkan oleh **tipe** (`ProbeTransport` tidak mengekspos `write` bebas) dan diuji dengan mock yang mencatat setiap byte keluar.

## 3. Device Monitor

```rust
pub enum DeviceEvent {
    Arrived(DeviceCandidate),
    Removed { instance_id: String },
}

pub trait DeviceMonitor: Send {
    /// Mulai memantau. Event sudah di-debounce (FR-09).
    fn start(&mut self) -> Result<EventStream<DeviceEvent>, MonitorError>;
    fn stop(&mut self) -> Result<(), MonitorError>;
}
```

Aturan:
- Debounce wajib di implementasi, bukan di UI.
- Satu `Arrived` untuk satu instans PnP sampai `Removed` diterima.

## 4. USB & Driver Manager

```rust
pub enum DriverStatus {
    Ok { version: Option<String> },
    Missing,
    ErrorCode(u32),                  // kode error Device Manager
    AccessDenied,
    Unknown,
}

pub trait UsbInspector: Send + Sync {
    fn describe(&self, instance_id: &str) -> Result<UsbDescriptor, UsbError>;
    fn driver_status(&self, instance_id: &str) -> Result<DriverStatus, UsbError>;
}
```

Aturan: `UsbInspector` tidak menginstal atau mengunduh driver. Ia hanya melaporkan keadaan dan menyediakan petunjuk.

## 5. Port Manager

```rust
pub enum PortResolution {
    Found(PortInfo),
    Ambiguous(Vec<PortInfo>),        // lebih dari satu kandidat, tidak dipilih acak
    NotFound,
}

pub trait PortManager: Send + Sync {
    fn resolve_port(&self, usb: &UsbDescriptor) -> Result<PortResolution, PortError>;
    fn open(&self, port: &PortInfo, settings: PortSettings, mode: OpenMode)
        -> Result<Box<dyn Transport>, PortError>;
}

pub enum OpenMode {
    /// Untuk deteksi pasif.
    Probe,
    /// Untuk baca. Tidak boleh dipakai sebelum radio teridentifikasi.
    Read,
    /// Untuk tulis. Hanya dibuka setelah WriteToken.
    Write(WriteToken),
}

pub enum PortError {
    Busy,
    NotFound,
    AccessDenied,
    Disconnected,
    Timeout,
    Other(String),                   // hanya untuk log, bukan kontrol alur
}
```

Aturan: `PortError` adalah enum; kontrol alur tidak boleh bergantung pada `Other(String)`.

## 6. Cable Identification Layer

```rust
pub struct CableMatch {
    pub candidates: Vec<CableCandidate>,
    pub evidence: Vec<EvidenceRef>,
}

pub struct CableCandidate {
    pub cable_id: CableId,
    pub confidence: Confidence,
    pub reasons: Vec<MatchReason>,   // mis. "VID/PID chipset cocok", "serial khas"
}

pub trait CableIdentifier: Send + Sync {
    fn identify(&self, usb: &UsbDescriptor, port: &PortResolution) -> CableMatch;
}
```

Aturan:
- Output adalah **daftar kandidat**. Memilih satu kabel secara otomatis hanya jika `confidence` tertinggi dan tidak ambigu.
- `reasons` wajib diisi agar UI dapat menjelaskan dasar keputusan (prinsip "User clarity").

## 7. Protocol Adapter

```rust
pub enum ProbeOutcome {
    /// Respons valid dan cocok dengan kandidat.
    Identified { model_hint: ModelHint, confidence: Confidence, raw: Bytes },
    /// Tidak ada respons dalam batas waktu/anggaran.
    NoResponse,
    /// Respons tidak dikenali; probing dihentikan.
    Unrecognized { raw: Bytes },
    /// Circuit breaker terbuka: terlalu banyak kegagalan.
    Aborted(AbortReason),
}

pub struct ProbeBudget {
    pub max_bytes_sent: usize,
    pub max_attempts: u8,
    pub total_timeout: Duration,
}

pub trait ProtocolAdapter: Send {
    fn family(&self) -> ProtocolFamily;
    fn capabilities(&self) -> AdapterCapabilities; // deklarasi, bukan asumsi

    /// Wajib read-only. Tidak menerima tipe tulis.
    fn probe(&mut self, t: &mut dyn ProbeTransport, budget: ProbeBudget)
        -> Result<ProbeOutcome, ProtocolError>;

    /// Hanya dipanggil jika model teridentifikasi dan read = PartiallyVerified ke atas.
    fn read_image(&mut self, t: &mut dyn Transport, timeout: Duration)
        -> Result<RawImage, ProtocolError>;

    /// Hanya dipanggil dengan WriteToken dan write = PartiallyVerified ke atas.
    fn write_image(&mut self, t: &mut dyn Transport, image: &RawImage, token: WriteToken,
                   timeout: Duration) -> Result<(), ProtocolError>;

    fn verify_image(&mut self, t: &mut dyn Transport, expected: &RawImage, timeout: Duration)
        -> Result<VerifyReport, ProtocolError>;
}

pub struct AdapterCapabilities {
    pub detect: CapabilityStatus,
    pub identify: CapabilityStatus,
    pub read: CapabilityStatus,
    pub write: CapabilityStatus,
    pub verify: CapabilityStatus,
}
```

Aturan keamanan:
- `probe` tidak pernah dipanggil dengan transport tulis.
- Jika `probe` mengembalikan `Unrecognized`, orchestrator **berhenti**; tidak mencoba adapter lain secara acak.
- `WriteToken` hanya dibuat oleh orchestrator setelah: model teridentifikasi dengan keyakinan memadai, konfigurasi tervalidasi, ringkasan perubahan ditampilkan, dan pengguna mengkonfirmasi. Token berlaku untuk satu operasi dan kedaluwarsa.

## 8. Radio Core

```rust
/// Model konfigurasi netral merek.
pub struct RadioConfig {
    pub channels: Vec<Channel>,
    pub meta: ConfigMeta,            // model, firmware, sumber, waktu baca, app_version
}

pub struct Channel {
    pub index: u16,
    pub name: BoundedString<16>,     // batas karakter dari profil model
    pub rx_hz: u64,
    pub tx_hz: Option<u64>,
    pub mode: Option<Mode>,
    pub tone: ToneSettings,          // dari AutoTone, lihat §9
    // Field lain hanya ada jika profil model mendukungnya.
}

pub trait RadioValidator {
    fn validate(&self, cfg: &RadioConfig, profile: &CapabilityProfile)
        -> Result<(), Vec<ValidationIssue>>;
}

/// Konversi dua arah antara model netral dan format protokol.
pub trait RadioCodec: Send + Sync {
    fn decode(&self, image: &RawImage) -> Result<RadioConfig, CodecError>;
    fn encode(&self, cfg: &RadioConfig, base: &RawImage) -> Result<RawImage, CodecError>;
}
```

Aturan:
- `encode` menerima `base` (citra asli dari radio) agar bagian yang tidak diedit dipertahankan, bukan dibuat ulang diam-diam.
- Field yang tidak didukung profil model **tidak boleh** dihasilkan atau diubah.
- `RadioConfig` tidak mengandung detail protokol.

## 9. AutoTone Sync Mode A (rancangan)

```rust
pub enum Tone {
    None,
    Ctcss { hz_tenths: u16 },
    Dcs { code: u16, polarity: DcsPolarity },
}

pub trait ToneMapper: Send + Sync {
    /// Normalisasi representasi protokol → Tone netral.
    fn normalize(&self, raw: &RawToneField) -> Result<Tone, ToneError>;
    /// Tone netral → representasi protokol. Error jika tidak dapat dipetakan.
    fn denormalize(&self, tone: &Tone, target: &ToneFormat) -> Result<RawToneField, ToneError>;
    fn check_pair(&self, enc: &Tone, dec: &Tone) -> ToneCompat;
}
```

Batas yang harus tetap dipegang:
- Tone yang tidak dapat dipetakan dilaporkan, tidak dibulatkan diam-diam.
- Sumber data adalah **konfigurasi** radio. Tone RF tidak dideteksi dari kabel programming.

## 10. Alur yang dijaga kontrak

```
Orchestrator
  ├─ DeviceMonitor.Arrived
  ├─ UsbInspector.describe + driver_status
  ├─ PortManager.resolve_port
  ├─ CableIdentifier.identify
  ├─ (jika ada protokol read-only)  ProtocolAdapter.probe   [ProbeTransport]
  ├─ (jika diminta & didukung)      ProtocolAdapter.read_image  [Transport]
  ├─ RadioCodec.decode → RadioConfig → RadioValidator
  ├─ (pengguna mengedit, tervalidasi, dikonfirmasi)  → WriteToken
  └─ RadioCodec.encode(base) → ProtocolAdapter.write_image → verify_image
```

Setiap panah ke kiri dari `WriteToken` ke operasi tulis adalah satu-satunya jalur tulis yang diizinkan.
