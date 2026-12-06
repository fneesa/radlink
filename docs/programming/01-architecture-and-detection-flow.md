# 01 — Architecture, Detection Flow, and State Machine

## 1. Component diagram

```mermaid
flowchart LR
    subgraph UI[Desktop UI]
        DASH[Dashboard]
        DEVP[Device page]
        EDIT[Configuration editor]
        LOG[History & diagnostics]
    end

    subgraph CORE[Core (Rust)]
        ORCH[Orchestrator / State Machine]
        DM[Device Monitor]
        UD[USB & Driver Manager]
        PM[Port Manager]
        CID[Cable Identification Layer]
        RPD[Radio Protocol Detector]
        RCL[Radio Compatibility Layer]
        RC[Radio Core<br/>brand-neutral model data]
        AT[AutoTone Sync Mode A]
        DB[(Compatibility DB)]
        DIAG[Diagnostics & Logging]
    end

    subgraph OS[OS / Hardware]
        WIN[Windows PnP / WM_DEVICECHANGE]
        USB[USB stack & serial driver]
        COM[COM port]
    end

    DASH --> ORCH
    DEVP --> ORCH
    EDIT --> RC
    LOG --> DIAG
    WIN --> DM --> ORCH
    ORCH --> UD --> USB
    ORCH --> PM --> COM
    ORCH --> CID --> DB
    ORCH --> RPD
    RPD --> RCL
    RCL --> RC
    RC --> AT
    RCL --> DB
    ORCH --> DIAG
```

### Dependency principles
- The UI only talks to the Orchestrator and Radio Core via DTOs; it contains no protocol logic.
- The Compatibility DB is read through a repository; there is no `if model == ...` in the core.
- Transports (USB/serial) sit behind a trait; protocol logic does not know whether it is a COM port or a mock.

## 2. Sequence diagram — One-Plug Auto Detection

```mermaid
sequenceDiagram
    autonumber
    actor U as User
    participant OS as Windows PnP
    participant DM as Device Monitor
    participant UD as USB & Driver
    participant PM as Port Manager
    participant CID as Cable ID
    participant ORC as Orchestrator
    participant UI as UI

    U->>OS: Plug in the USB cable
    OS-->>DM: Arrival event (WM_DEVICECHANGE / PnP)
    DM->>DM: Debounce (wait for a stable event)
    DM->>ORC: DeviceArrived(candidate)
    ORC->>UI: Status "USB detected"
    ORC->>UD: Read descriptor (VID/PID, strings, interface)
    UD-->>ORC: UsbDescriptor
    ORC->>UI: Status "Checking driver"
    ORC->>UD: Check driver & access
    alt Driver problem
        UD-->>ORC: DriverProblem(code)
        ORC->>UI: Fix instructions (no silent install)
    else Driver OK
        ORC->>PM: Find COM port for the device
        PM-->>ORC: PortInfo (or ambiguous / none)
        ORC->>CID: Identify cable(UsbDescriptor, PortInfo)
        CID-->>ORC: CableMatch(candidates, confidence, evidence)
        ORC->>UI: Status "Cable identified" / "Cable not recognised"
        opt Cable known & protocol available
            ORC->>ORC: PASSIVE probe / documented identification (read-only)
            Note over ORC: No write bytes.<br/>Timeout + circuit breaker.
            ORC->>UI: Status "Radio identified" or "Radio could not be identified yet"
        end
    end
    U->>OS: Unplug the cable
    OS-->>DM: Removal event
    DM->>ORC: DeviceRemoved
    ORC->>UI: Status "Connection lost"; cancel safe operations
```

### Notes
- The "PASSIVE probe" step only exists if the candidate model's protocol is documented as read-only. For a cable without a documented protocol, this step is skipped.
- Every step has a timeout. If there is no response, the status falls to "Radio could not be identified yet" rather than blind retries.

## 3. Device status state machine

Status is split per **stage**, not a single "Connected" indicator.

```mermaid
stateDiagram-v2
    [*] --> WaitingForDevice
    WaitingForDevice --> UsbDetected: DeviceArrived (debounced)
    UsbDetected --> CheckingDriver: descriptor read
    UsbDetected --> DeviceUnsupported: unknown descriptor (info only)
    CheckingDriver --> DriverProblem: driver/access failed
    CheckingDriver --> PortFound: driver OK
    PortFound --> PortBusy: port used by another process
    PortFound --> CableIdentified: CableMatch confidence >= threshold
    PortFound --> CableUnknown: no match
    CableIdentified --> TryingRadioIdentification: protocol documented
    CableIdentified --> ReadyWithoutRadio: no read-only protocol
    TryingRadioIdentification --> RadioIdentified: valid response, adequate confidence
    TryingRadioIdentification --> RadioNotIdentified: timeout / invalid response
    RadioIdentified --> ReadyToRead: read capability = verified/partially_verified
    ReadyToRead --> ReadyToEdit: configuration read & valid
    ReadyToEdit --> ReadyToWrite: change validated
    ReadyToWrite --> Writing: explicit confirmation
    Writing --> Verified: read-back matches
    Writing --> WriteFailed: error / timeout / disconnect
    WriteFailed --> NeedsManualCheck: data uncertain

    DriverProblem --> WaitingForDevice: device unplugged
    PortBusy --> WaitingForDevice: device unplugged
    CableUnknown --> WaitingForDevice: device unplugged
    ReadyWithoutRadio --> WaitingForDevice: device unplugged
    RadioNotIdentified --> WaitingForDevice: device unplugged
    ReadyToRead --> WaitingForDevice: device unplugged
    ReadyToEdit --> WaitingForDevice: device unplugged
    Verified --> WaitingForDevice: device unplugged
    Writing --> NeedsManualCheck: disconnect during write
```

Transition rules:
- **Disconnect from any state** → back to `WaitingForDevice` (after cancelling safe operations and writing a log entry).
- **Disconnect during `Writing`** → enters `NeedsManualCheck`; it is not treated as a success or a silent failure.
- `Writing` can only be entered from `ReadyToWrite`, which can only be reached with confirmation.

## 4. Mapping states to UI labels

| Internal state | UI label |
|---|---|
| WaitingForDevice | Waiting for device |
| UsbDetected | USB detected |
| CheckingDriver | Checking driver |
| DriverProblem | Driver problem — see instructions |
| PortFound | Port found |
| PortBusy | Port in use by another application |
| CableIdentified | Cable identified (confidence: …) |
| CableUnknown | Cable not recognised |
| TryingRadioIdentification | Trying radio identification |
| RadioIdentified | Radio identified (confidence: …) |
| RadioNotIdentified | Device detected, radio could not be identified yet |
| ReadyToRead / ReadyToEdit / ReadyToWrite | Ready to read / edit / write after confirmation |
| DeviceUnsupported | Device not supported yet |
| Writing / Verified / WriteFailed | Writing… / Verified / Write failed |
| NeedsManualCheck | Manual check required |

## 5. Capabilities are separate from status

Every model/firmware pair has independent capabilities:

| Capability | Value |
|---|---|
| detect | unknown / experimental / partially_verified / verified / unsupported |
| identify | same |
| read | same |
| edit | same (can only be `verified` if the parser & validation are tested) |
| write | same (read-back is mandatory if the protocol supports it) |
| verify | same |

The UI only shows a "Write" button if `write` ≥ `partially_verified` **and** confirmation has been given.

## 6. Workspace structure

The original proposal is below. **Update (2026-12):** the repo is now one workspace with two product lines (Programming and Gateway); see `docs/README.md`. The crates that exist today are `radlink-domain`, `radlink-monitor`, `radlink-compat`, `radlink-diag`, `radlink-core`, `radlink-web`, `radlink-desktop`, `radlink-adapters`, `radlink-tone` (Programming) and `radlink-ptt`, `radlink-bridge`, `radlink-config`, `radlink-audio`, `radlink-gateway` (Gateway). The separate `usb`/`ports`/`cable`/`transport` crates have not been split out yet.

```
RADLINK/
├── Cargo.toml                 # workspace
├── docs/                      # design documents (this folder)
├── data/
│   └── compatibility/         # compatibility database (separate version)
│       ├── manifest.toml      # version, sources, changelog
│       ├── cables/
│       ├── chipsets/
│       └── radios/
├── crates/
│   ├── radlink-domain/        # brand-neutral domain model, validation
│   ├── radlink-transport/     # Transport trait + serial & mock implementations
│   ├── radlink-usb/           # USB descriptors, enumeration, driver check (Windows)
│   ├── radlink-ports/         # Port Manager
│   ├── radlink-monitor/       # Device Monitor + debounce
│   ├── radlink-cable/         # Cable Identification Layer
│   ├── radlink-protocol/      # ProtocolAdapter trait + registry
│   ├── radlink-adapters/      # adapters per protocol family (stage 2)
│   ├── radlink-compat/        # Compatibility DB repository
│   ├── radlink-tone/          # AutoTone Sync Mode A (stage 2)
│   ├── radlink-diag/          # logging, report export, serial masking
│   └── radlink-app/           # orchestrator + IPC to the UI
├── ui/                        # depends on the framework decision (see §7)
├── tests/
│   ├── fixtures/              # recorded USB descriptors & protocol responses
│   ├── integration/
│   └── hil/                   # hardware-in-the-loop scripts (manual/scheduled)
└── tools/                     # database validation tools, report generation
```

Note: crate names are proposals and may change during implementation. The main dependency rule: `domain` depends on no other crate; `protocol` and `cable` do not depend on `ui`.

## 7. Rust desktop framework evaluation (Windows)

**Decision (2026-12): GPUI** was chosen by the owner for the Windows desktop app, replacing the provisional Tauri recommendation below. The evaluation is kept for the record.

This evaluation is based on general knowledge and **must be tested with a spike before the final decision**. No performance claims have been measured.

| Criterion | Tauri 2 (Rust + WebView) | egui / eframe | Slint | Iced |
|---|---|---|---|---|
| Maturity of a "modern" dashboard UI | High (HTML/CSS/JS) | Medium (immediate mode, suits tools/inspection) | High (declarative) | Medium |
| Windows runtime dependency | WebView2 (usually present on Win10/11) | None | None | None |
| USB/serial integration | Core in Rust, easy | Core in Rust, easy | Core in Rust, easy | Core in Rust, easy |
| Size & performance | Medium | Small | Small | Small |
| Licence | MIT/Apache | MIT/Apache | Needs checking (some commercial modes) | MIT |
| Team skills | Needs web frontend | Rust only | Needs the Slint DSL | Rust only |
| Risk | Two languages (Rust + frontend) | UI feels less "product" | Licence terms | Younger ecosystem |

**Provisional recommendation (superseded):** Tauri 2, because the UI needs (dashboard, channel tables, step-by-step status, wizards) fit a web UI best, while the core stays Rust. The final decision depended on:
1. A spike: USB enumeration + COM port + arrival event inside Tauri.
2. The team's frontend skills.
3. A licence check of WebView2 and dependencies.

If the team does not want to add a web stack, egui is a viable alternative for Stage 1.

## 8. Technical options for the USB/serial layer (need a spike)

| Need | Candidates | Verification note |
|---|---|---|
| COM port list + VID/PID | `serialport` crate | Make sure the VID/PID/serial fields are filled on Windows for the target chipsets. |
| Detailed USB descriptors | `nusb` (pure Rust) or `rusb` (libusb) | `rusb`/libusb on Windows needs a WinUSB/libusb driver; this can **disturb the built-in serial driver**. Avoid unless needed. |
| Windows plug/unplug events | WM_DEVICECHANGE / `RegisterDeviceNotification` via the `windows` crate | Alternative: poll `serialport::available_ports()` with debounce. Compare latency and load. |

Initial decision: **prefer the Windows PnP API and COM port data**; avoid raw USB access unless truly required, because raw access can need a different driver and break a port that already works. (Implemented so far: SetupAPI enumeration with 500 ms polling and 800 ms stability, decision D-11; `WM_DEVICECHANGE` is not implemented yet.)
