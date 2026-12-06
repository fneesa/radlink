# 04 — Test Plan

Simulation does not count as evidence of hardware support. Every result that enters the Compatibility DB must come from a recorded real test.

## 1. Test levels

### 1.1 Unit tests (Stage 1)
- USB descriptor and VID/PID string parsers (hex format, length, invalid values).
- Signature → chipset mapping.
- `CableIdentifier` rules: a single match, ambiguous, no match, and the "chipset VID/PID only → confidence low" case.
- Event debounce: a rapid arrive/remove series produces only one cycle.
- Database status validator: `verified` is rejected without a passing `CompatibilityTest`; empty `limitations` is rejected for a status < verified; USB detection does not raise the identify/read/write status.
- Error enums: every `PortError` variant maps to the correct UI status.

### 1.2 Integration tests with mocks (Stage 1)
A mock transport and a mock USB/PnP that can trigger scenarios:
- Arrive → driver OK → port found → cable recognised.
- Arrive → driver missing / error code / access denied.
- Port busy (already opened by another process).
- Two candidate ports (ambiguous).
- Disconnect in the middle of any stage → back to `WaitingForDevice`, no crash, a log entry written.
- Event burst (flapping) → debounce.
- **Assert no write bytes:** the mock transport records every outgoing byte; in the detection phase the list must be empty.

### 1.3 Hardware-in-the-loop (HIL) — Stage 1
For every test cable:
1. The computer has no cable attached and the application is already running.
2. Plug in the cable. **Press no button on the radio** (the radio may be off or not attached to the cable for a cable-only test).
3. Record the "USB detected" latency, the driver status, the COM port name, and the cable candidates.
4. Unplug. Record that the status returns to "Waiting for device".
5. Repeat 100 connect/disconnect cycles; record crashes, ghost statuses, and handle leaks.
6. Test with the built-in Windows driver and the vendor driver (if different), and record the versions.
7. Test with a port that is currently open in another application (e.g. a serial terminal) → it must show "Port in use".

### 1.4 HIL — Stage 2 (radio)
Per model/firmware, separately per capability:
- **detect**: cable attached, radio off vs on (record whether identification needs a manual step).
- **identify**: a valid protocol response; the model/variant matches the physical label/radio menu.
- **read**: read twice, the results are identical; the checksum is valid; the data does not change on the radio side.
- **edit & validation**: out-of-range values are rejected; unsupported fields do not appear.
- **write**: on a test radio whose backup configuration is already saved; write one small change; read back and compare.
- **verify**: compare the images; report the byte differences.
- **interruption**: unplug in the middle of a read and a write (on a test radio) → the result must be `NeedsManualCheck` for a write, not a silent success.

## 2. Hardware matrix (template)

Fill in one row per tested combination. An empty cell in the "evidence" column means the status must not be raised.

| Date | App | OS & build | Driver | Cable (chipset, VID/PID) | Radio, variant | Firmware | Detect | Identify | Read | Edit | Write | Verify | Interruption | Log | Notes |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| — | — | — | — | — | — | — | — | — | — | — | — | — | — | — | (no data yet) |

Filling rules:
- Capability values: `pass` / `partial` / `fail` / `n/a`.
- The Log column must contain a reference to a stored log file.
- A radio/firmware that is not available for testing is not filled with `pass`.

## 3. Stage 1 pass criteria

- [ ] Automatic USB detection without any radio button on all test cables.
- [ ] No write bytes recorded during the detection phase (evidence from the log & mock).
- [ ] Driver, port busy, and ambiguous cases are shown with the right status.
- [ ] 100 connect/disconnect cycles without a crash.
- [ ] The "USB detected" latency is measured and reported.
- [ ] A per-stage diagnostic log is available and can be exported with serials masked.
- [ ] The stage 1 hardware matrix is filled in for every claimed cable.

## 4. Stage 2 pass criteria (per model)

- [ ] Safe identification: no writes; the response is recorded.
- [ ] Two reads are consistent.
- [ ] Write only on a model with status `write ≥ partially_verified`, with confirmation and read-back.
- [ ] An interruption during a write yields `NeedsManualCheck`, not success.
- [ ] Limits and known issues are recorded in the database.

## 5. Test data and fixtures

- USB descriptors and protocol responses recorded from hardware are stored in `tests/fixtures/` with serials masked.
- Fixtures from simulation are labelled `synthetic` and do not count as evidence.
- No third-party firmware is copied into fixtures without a licence check.

## 6. What cannot be tested without a device yet

- The actual cable and chipset VID/PID.
- Vendor driver behaviour on Windows 10 vs 11.
- The protocol and responses of every radio model.
- The effect of raw USB access on the serial driver (see document 01 §8).
