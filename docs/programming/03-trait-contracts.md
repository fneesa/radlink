# 03 — Rust Trait Contracts (Design)

Interface sketches for the Device Monitor, Port Manager, Cable Identification, Protocol Adapter, and Radio Core. This is **not production code**; its purpose is to set responsibility boundaries and safety rules before implementation. (Status 2026-12: `radlink-adapters` implements a different, guard-focused subset: `ProbeChannel`, `Guarded`, `WriteToken`, `BackupArtifact`. See that crate for the real contract.)

Principles that apply to every trait:
- Every I/O operation takes a `timeout` and returns a structured error (an `enum`, not a `String`).
- No trait allows writing without a `WriteToken`, which can only be created after user confirmation.
- Detection operations use a transport type restricted to read-only (see §2).

## 1. Base domain (brand-neutral)

```rust
/// USB device identity as reported by the OS.
pub struct UsbDescriptor {
    pub vid: u16,
    pub pid: u16,
    pub manufacturer: Option<String>,
    pub product: Option<String>,
    pub serial: Option<String>,   // masked on export
    pub instance_id: String,      // Windows PnP instance ID
}

/// A serial port connected to the device.
pub struct PortInfo {
    pub name: String,             // e.g. "COMx" (example value, not an assumption)
    pub usb: Option<UsbDescriptor>,
}

/// Confidence level — not a boolean.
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
/// Two-way byte transport. Serial and mock implementations.
pub trait Transport: Send {
    fn write_all(&mut self, data: &[u8], timeout: Duration) -> Result<(), TransportError>;
    fn read_exact(&mut self, buf: &mut [u8], timeout: Duration) -> Result<(), TransportError>;
    fn close(&mut self) -> Result<(), TransportError>;
}

/// A transport opened for the passive detection phase.
/// Only offers read & write without a write payload; the implementation filters
/// out sends of bytes not allowed by the ProbeBudget.
pub trait ProbeTransport: Transport {}
```

Note: the "read-only" restriction in the detection phase must be enforced by **types** (`ProbeTransport` does not expose a free `write`) and tested with a mock that records every outgoing byte.

## 3. Device Monitor

```rust
pub enum DeviceEvent {
    Arrived(DeviceCandidate),
    Removed { instance_id: String },
}

pub trait DeviceMonitor: Send {
    /// Start monitoring. Events are already debounced (FR-09).
    fn start(&mut self) -> Result<EventStream<DeviceEvent>, MonitorError>;
    fn stop(&mut self) -> Result<(), MonitorError>;
}
```

Rules:
- Debounce must be in the implementation, not in the UI.
- One `Arrived` per PnP instance until `Removed` is received.

## 4. USB & Driver Manager

```rust
pub enum DriverStatus {
    Ok { version: Option<String> },
    Missing,
    ErrorCode(u32),                  // Device Manager error code
    AccessDenied,
    Unknown,
}

pub trait UsbInspector: Send + Sync {
    fn describe(&self, instance_id: &str) -> Result<UsbDescriptor, UsbError>;
    fn driver_status(&self, instance_id: &str) -> Result<DriverStatus, UsbError>;
}
```

Rule: `UsbInspector` does not install or download drivers. It only reports the state and provides instructions.

## 5. Port Manager

```rust
pub enum PortResolution {
    Found(PortInfo),
    Ambiguous(Vec<PortInfo>),        // more than one candidate, not picked at random
    NotFound,
}

pub trait PortManager: Send + Sync {
    fn resolve_port(&self, usb: &UsbDescriptor) -> Result<PortResolution, PortError>;
    fn open(&self, port: &PortInfo, settings: PortSettings, mode: OpenMode)
        -> Result<Box<dyn Transport>, PortError>;
}

pub enum OpenMode {
    /// For passive detection.
    Probe,
    /// For reading. Must not be used before the radio is identified.
    Read,
    /// For writing. Only opened after a WriteToken.
    Write(WriteToken),
}

pub enum PortError {
    Busy,
    NotFound,
    AccessDenied,
    Disconnected,
    Timeout,
    Other(String),                   // for logs only, not for flow control
}
```

Rule: `PortError` is an enum; flow control must not depend on `Other(String)`.

## 6. Cable Identification Layer

```rust
pub struct CableMatch {
    pub candidates: Vec<CableCandidate>,
    pub evidence: Vec<EvidenceRef>,
}

pub struct CableCandidate {
    pub cable_id: CableId,
    pub confidence: Confidence,
    pub reasons: Vec<MatchReason>,   // e.g. "chipset VID/PID matches", "characteristic serial"
}

pub trait CableIdentifier: Send + Sync {
    fn identify(&self, usb: &UsbDescriptor, port: &PortResolution) -> CableMatch;
}
```

Rules:
- The output is a **list of candidates**. A single cable is chosen automatically only if its `confidence` is the highest and unambiguous.
- `reasons` must be filled so the UI can explain the basis of the decision (the "User clarity" principle).

## 7. Protocol Adapter

```rust
pub enum ProbeOutcome {
    /// A valid response that matches the candidate.
    Identified { model_hint: ModelHint, confidence: Confidence, raw: Bytes },
    /// No response within the time/budget limit.
    NoResponse,
    /// Response not recognised; probing stops.
    Unrecognized { raw: Bytes },
    /// Circuit breaker open: too many failures.
    Aborted(AbortReason),
}

pub struct ProbeBudget {
    pub max_bytes_sent: usize,
    pub max_attempts: u8,
    pub total_timeout: Duration,
}

pub trait ProtocolAdapter: Send {
    fn family(&self) -> ProtocolFamily;
    fn capabilities(&self) -> AdapterCapabilities; // a declaration, not an assumption

    /// Must be read-only. Does not accept a write type.
    fn probe(&mut self, t: &mut dyn ProbeTransport, budget: ProbeBudget)
        -> Result<ProbeOutcome, ProtocolError>;

    /// Only called if the model is identified and read = PartiallyVerified or higher.
    fn read_image(&mut self, t: &mut dyn Transport, timeout: Duration)
        -> Result<RawImage, ProtocolError>;

    /// Only called with a WriteToken and write = PartiallyVerified or higher.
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

Safety rules:
- `probe` is never called with a write transport.
- If `probe` returns `Unrecognized`, the orchestrator **stops**; it does not try other adapters at random.
- A `WriteToken` is only created by the orchestrator after: the model is identified with adequate confidence, the configuration is validated, a change summary is shown, and the user confirms. A token is valid for one operation and expires.

## 8. Radio Core

```rust
/// Brand-neutral configuration model.
pub struct RadioConfig {
    pub channels: Vec<Channel>,
    pub meta: ConfigMeta,            // model, firmware, source, read time, app_version
}

pub struct Channel {
    pub index: u16,
    pub name: BoundedString<16>,     // character limit from the model profile
    pub rx_hz: u64,
    pub tx_hz: Option<u64>,
    pub mode: Option<Mode>,
    pub tone: ToneSettings,          // from AutoTone, see §9
    // Other fields exist only if the model profile supports them.
}

pub trait RadioValidator {
    fn validate(&self, cfg: &RadioConfig, profile: &CapabilityProfile)
        -> Result<(), Vec<ValidationIssue>>;
}

/// Two-way conversion between the neutral model and the protocol format.
pub trait RadioCodec: Send + Sync {
    fn decode(&self, image: &RawImage) -> Result<RadioConfig, CodecError>;
    fn encode(&self, cfg: &RadioConfig, base: &RawImage) -> Result<RawImage, CodecError>;
}
```

Rules:
- `encode` takes `base` (the original image from the radio) so parts that were not edited are preserved, not silently regenerated.
- Fields not supported by the model profile **must not** be produced or changed.
- `RadioConfig` contains no protocol details.

## 9. AutoTone Sync Mode A (design)

```rust
pub enum Tone {
    None,
    Ctcss { hz_tenths: u16 },
    Dcs { code: u16, polarity: DcsPolarity },
}

pub trait ToneMapper: Send + Sync {
    /// Normalise a protocol representation → neutral Tone.
    fn normalize(&self, raw: &RawToneField) -> Result<Tone, ToneError>;
    /// Neutral Tone → protocol representation. Error if it cannot be mapped.
    fn denormalize(&self, tone: &Tone, target: &ToneFormat) -> Result<RawToneField, ToneError>;
    fn check_pair(&self, enc: &Tone, dec: &Tone) -> ToneCompat;
}
```

Limits that must be kept:
- A tone that cannot be mapped is reported, not silently rounded.
- The data source is the radio's **configuration**. RF tones are not detected through the programming cable. (The gateway line is different: it may detect tones from audio; see `docs/gateway/`.)

## 10. The flow the contracts guard

```
Orchestrator
  ├─ DeviceMonitor.Arrived
  ├─ UsbInspector.describe + driver_status
  ├─ PortManager.resolve_port
  ├─ CableIdentifier.identify
  ├─ (if a read-only protocol exists)  ProtocolAdapter.probe   [ProbeTransport]
  ├─ (if requested & supported)      ProtocolAdapter.read_image  [Transport]
  ├─ RadioCodec.decode → RadioConfig → RadioValidator
  ├─ (user edits, validated, confirmed)  → WriteToken
  └─ RadioCodec.encode(base) → ProtocolAdapter.write_image → verify_image
```

The path from `WriteToken` to the write operation is the only allowed write path.
