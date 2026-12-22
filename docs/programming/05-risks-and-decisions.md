# 05 — Risks, Assumptions, and Decisions

## 1. Decisions taken

| ID | Decision | Reason | Status |
|---|---|---|---|
| D-01 | The application core is written in Rust. | Matches the mandate; good memory and concurrency limits for serial I/O. | Accepted |
| D-02 | Stage 1 detection is passive; there are no write bytes. | The "Safe by default" principle. | Accepted |
| D-03 | USB, cable, radio, and capability statuses are separate. | Prevents a misleading "Connected" claim. | Accepted |
| D-04 | The detect/identify/read/edit/write/verify capabilities are independent. | Partial support per model must be honest. | Accepted |
| D-05 | The compatibility database is versioned separately from the binary. | Adds models without a re-release. | Accepted |
| D-06 | Prefer the Windows PnP API and COM ports; avoid raw USB access. | Raw access can disturb the built-in serial driver. | Accepted, needs a spike |
| D-07 | UI framework: **GPUI** for the Windows desktop app (the owner's decision, 2026-12; replaces the provisional Tauri 2 recommendation). | Chosen by the owner; the core stays Rust. | **Accepted** (build-verified only; not yet run on Windows by us) |
| D-08 | No CHIRP code is taken without a licence check. | Licence and attribution obligations. | Accepted |
| D-09 | Writing only through a `WriteToken` created by the orchestrator after confirmation. | Prevents accidental writes from other paths. | Accepted |
| D-10 | Port/cable ambiguity is shown as a candidate list, not picked at random. | Avoids silent errors. | Accepted |
| D-11 | Arrival events use SetupAPI polling (500 ms) with an 800 ms stability window, instead of `WM_DEVICECHANGE`. | Simpler to test; time injected into the debouncer. Provisional. | Accepted (provisional) |
| D-12 | One workspace, two product lines (Programming and Gateway); the repo and application use English. | Owner's decision (see `docs/gateway/DECISIONS.md`, G-01..G-05). | Accepted |
| D-13 | The project is licensed under Apache-2.0. | Owner's decision, 2026-12-22: permissive, with an explicit patent grant. | Accepted |

## 2. Decisions still to be taken (open)

| ID | Question | Options | Needed for |
|---|---|---|---|
| Q-01 | ~~Final UI framework~~ | Decided: GPUI (D-07) | — |
| Q-02 | USB enumeration library | `serialport` + PnP only / add `nusb` (currently SetupAPI via the `windows` crate) | Stage 1 |
| Q-03 | Arrival event method | WM_DEVICECHANGE / polling + debounce (currently polling, D-11) | Stage 1 |
| Q-04 | ~~Application licence~~ | Decided: Apache-2.0 (D-13) | — |
| Q-05 | Log policy: serials masked by default or optional | Masked by default / full by default (currently masked) | Diagnostics |
| Q-06 | Confidence threshold for "cable identified" | To be set from test data | Stage 1 |

## 3. Risks

| ID | Risk | Impact | Likelihood | Mitigation |
|---|---|---|---|---|
| R-01 | A common chipset VID/PID is used by many different cables. | Wrong cable identification. | High | Confidence `low` + a candidate list + extra evidence (string descriptor, serial). |
| R-02 | Cables with the same connector but different electronics. | Writing to a radio on a wrong assumption. | Medium | The connector is not evidence; writing only after per-cable verification. |
| R-03 | A passive probe still triggers radio behaviour (e.g. a mode change). | Radio configuration disturbed. | Medium | Probe only documented protocols; HIL tests; circuit breaker. |
| R-04 | Raw USB access replaces the serial driver. | The port stops working. | Medium | D-06; avoid libusb/WinUSB unless needed. |
| R-05 | Repeated PnP events (flapping) trigger duplicate detection. | Unstable status, CPU load. | High | Debounce in the Device Monitor. |
| R-06 | Disconnect during a write. | Radio configuration corrupted/half written. | Medium | `NeedsManualCheck` status; read-back; risk documentation; no promise of automatic recovery. |
| R-07 | Vendor drivers differ per OS/version. | Test results do not generalise. | High | Record the OS and driver version per test. |
| R-08 | A speculative support claim enters the database. | Damaged user trust; safety risk. | Medium | Status validator; only a passing `CompatibilityTest` raises the status. |
| R-09 | A licence violation from third-party code. | Legal problems. | Low–medium | D-08; audit dependencies and licences. |
| R-10 | Frequency/regulatory limits differ per region. | Users breach regulations. | Medium | Per-region validation in the database; no feature to bypass limits. |
| R-11 | The UI framework is unstable on Windows for serial access. | Wasted development time. | Low | Spike before commitment (D-07; now chosen, so verify on Windows). |
| R-12 | A user's serial number leaks through logs/reports. | Privacy. | Medium | Masking by default on export. |

## 4. Assumptions to validate

| ID | Assumption | How to validate |
|---|---|---|
| A-01 | The target USB-to-serial cables appear as a COM port on Windows 10/11. | HIL, record the driver. |
| A-02 | The target chipset VID/PID can be read from the PnP descriptor. | Enumeration spike. |
| A-03 | Detection latency is small enough for a "plug in and see" experience. | Measure in HIL (initial target ≤ 2 seconds, unverified). |
| A-04 | The team has access to cables and test radios. | Team confirmation (see the questions in §5). |
| A-05 | Not every radio supports automatic identification. | Protocol documentation + tests. |

## 5. Data needed from the team (blockers)

The following cannot be settled from documents alone:

1. A list of the physical cables owned, with photos of the label/PCB and the `Get-PnpDevice` or Device Manager output (VID/PID, instance ID).
2. A list of test radios together with any official protocol documentation.
3. The target Windows versions and the chipset drivers to be tested.
4. Decisions Q-01 to Q-06 (or permission to take the proposed defaults).

## 6. Suggested next steps

1. Enumeration spike: COM port list + VID/PID + arrival event on one test cable (no radio). *(Implemented as `radlink-monitor`; its first run on Windows with a real cable is still outstanding.)*
2. UI spike: a step-by-step status dashboard in the candidate framework. *(GPUI chosen and built.)*
3. Write the database validator and placeholder example entries marked `experimental`. *(Done in `radlink-compat`.)*
4. Build mock tests for Stage 1 and the HIL checklist. *(Mock tests done; HIL pending.)*
5. Once cable data is available, fill in the stage 1 hardware matrix.
