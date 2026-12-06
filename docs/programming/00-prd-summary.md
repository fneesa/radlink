# 00 — PRD and Product Summary

Status: **Early design draft (not yet verified on hardware)**
Priority platform: Windows desktop · Core language: Rust

## 1. Summary

A desktop application that automatically detects a radio (HT) programming cable when it is plugged in (One-Plug Auto Detection), identifies the cable and — if a protocol is available and safe — the radio, then reads, edits, and writes the radio configuration.

The first stage only proves the USB/port/cable detection foundation. The application does **not** yet claim to recognise radios universally.

## 2. Problem and goals

| Aspect | Target |
|---|---|
| User experience | Plug in the cable → the application starts detecting by itself. No button combination on the radio. |
| Honest status | USB, cable, radio, and capability status are shown separately. |
| Safety | Detection never sends write commands. Writing happens only after validation and confirmation. |
| Expansion | New models, cables, and chipsets are added through data/adapters, not scattered `if/else`. |

## 3. Personas

- **Non-technical radio operator:** wants to plug in the cable and see a clear status.
- **Experienced technician/amateur:** wants to read, edit, and save channel profiles.
- **Engineering/QA team:** needs logs, test evidence, and a compatibility matrix.

## 4. Scope

### Stage 1 (in scope)
- Plug-and-play USB monitoring on Windows.
- Enumeration of VID/PID, descriptors, USB-to-serial chipset, COM port.
- Driver status and port access checks.
- Database-based cable matching (layered evidence, see document 02).
- Dashboard with step-by-step status and a diagnostic log.
- Automated connect/disconnect tests.

### Stage 2 (partial: framework + AutoTone; no real radio protocol)
Status: `radlink-adapters` (probe/read/write guards, tested with synthetic mocks) and `radlink-tone` (Sync Mode A, tables must be verified per model) exist. Real protocol adapters, identification, read, and write do NOT exist yet: they need official documentation and a test radio. The desktop UI framework is now GPUI (replacing the Tauri recommendation in document 01 §7 and D-07).

- Protocol registry and adapters per protocol family.
- Safe radio identification, reading, editor, validation, writing, read-back.
- AutoTone Sync Mode A (CTCSS/DCS normalisation from configuration data).

### Stage 3 (backlog)
- Model/cable expansion, Linux support, DMR evaluation.

### Out of scope
- Repeater, cross-band, SIP/VoIP. (The radio gateway is a separate product line in this repo; see `docs/gateway/`.)
- Features that disable device or regulatory limits.
- Silent driver download/installation.

## 5. Functional requirements (Stage 1)

| ID | Requirement | Priority |
|---|---|---|
| FR-01 | The application monitors USB changes without user intervention. | Required |
| FR-02 | When a new device appears, detection starts automatically. | Required |
| FR-03 | Reads VID, PID, manufacturer, product, serial number (if available). | Required |
| FR-04 | Identifies known USB-to-serial chipsets. | Required |
| FR-05 | Maps the device to a COM port/interface with evidence, not guesses. | Required |
| FR-06 | Checks driver status and port access (busy, permission, missing). | Required |
| FR-07 | Matches cable candidates with a confidence level. | Required |
| FR-08 | Shows explicit step statuses (see document 01, §4). | Required |
| FR-09 | Debounce: one physical connection triggers only one detection cycle. | Required |
| FR-10 | Writes a diagnostic log per step and per USB event. | Required |
| FR-11 | Provides an exportable compatibility report (serials masked by default). | Required |
| FR-12 | Sends no byte to any port during the passive detection stage. | Required |

## 6. Non-functional requirements

| ID | Category | Requirement |
|---|---|---|
| NFR-01 | Responsiveness | The UI does not freeze during enumeration/I/O; I/O is asynchronous. |
| NFR-02 | Resilience | Every I/O has a timeout; a disconnect mid-operation is handled without a crash. |
| NFR-03 | Safety | No write operations during detection; writing needs explicit confirmation. |
| NFR-04 | Privacy | Serial numbers and device data are not sent out without consent. |
| NFR-05 | Offline | Core functions run without internet once dependencies are installed. |
| NFR-06 | Data updates | The compatibility database has its own version, separate from the application binary. |
| NFR-07 | Licensing | Dependencies are audited; third-party code (including CHIRP references) is not copied without a licence check. |
| NFR-08 | Build | Reproducible build (lockfile, pinned toolchain). |
| NFR-09 | Portability | OS abstraction so a Linux path can be added later. |

## 7. Stage 1 success metrics

- On the target Windows machine, plugging in the cable → "USB detected" status within the set time limit (initial target: ≤ 2 seconds, **an assumption that must be measured**).
- 0 write events recorded in the log during detection.
- A 100-cycle connect/disconnect test without crashes or "ghost" statuses.
- Every test cable is recorded in the hardware matrix with evidence.

## 8. Facts, hypotheses, and what must be tested

| Claim | Status |
|---|---|
| USB-to-serial cables usually appear as a COM port on Windows. | General fact; **verify per chipset**. |
| Chipset VID/PIDs (e.g. CH340, CP210x, FTDI, Prolific) can be recognised from the descriptor. | Hypothesis; **verify the actual VID/PID values** with real devices. |
| The cable VID/PID is enough to determine the radio model. | **Rejected** — must not be assumed. |
| The same physical connector means the same pinout/electronics. | **Rejected** — must be proven per cable. |
| The cable can detect RF tones directly. | **Rejected** — tone data comes only from configuration, not RF analysis. |
| A given radio supports read/write through a given cable. | **Unknown** — only stated after a hardware test. |

## 9. Assumptions

- Initial target: Windows 10/11 64-bit.
- The USB-to-serial chipset driver is installed by the user (or from an official source); the application only checks and gives instructions.
- Stage 1 needs no internet connection.

## 10. Questions that need real hardware

1. What are the VID/PID and chipset name for every cable the team owns?
2. Which driver version is installed, and does the port appear without an extra driver?
3. Are there cables that use the same chipset but a different circuit?
4. Is a test radio available for stage 2, together with its official protocol documentation?
5. Are there licensing or regulatory restrictions in the target region for each model?

## 11. Related documents

- [01 — Architecture and detection flow](01-architecture-and-detection-flow.md)
- [02 — Compatibility database schema](02-compatibility-database-schema.md)
- [03 — Rust trait contracts](03-trait-contracts.md)
- [04 — Test plan](04-test-plan.md)
- [05 — Risks, assumptions, and decisions](05-risks-and-decisions.md)
