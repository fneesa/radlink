# Decisions — Gateway Product Line

Status: stage 1 in progress (logic + mocks + simulated server). No hardware integration. Updated: 2026-12-07.

## Locked decisions from the project owner

| ID | Decision | Source |
|----|----------|--------|
| G-01 | The repo and product name stay **RADLINK** (`fneesa/radlink`). No rename. | Owner |
| G-02 | **One workspace, two product lines**: *Programming* (configure radios) and *Gateway* (bridge/base station). | Owner |
| G-03 | Both lines must have **Windows and Linux** versions. | Owner |
| G-04 | Product flow: a radio is configured in Programming, then pointed at the Gateway. | Owner |
| G-05 | The repo and the application use **English** (code, comments, UI text, docs). | Owner |

## Decisions from the Gateway master prompt (baseline)

Rust; Tokio; Axum; CPAL audio (ALSA on Linux); PostgreSQL for configuration/profiles/audit; a light web UI separated from the core; no Kubernetes/Redis/Kafka; no SIP/VoIP/WebRTC; pilot of two SCOM FC10 PRO radios (VHF + UHF) with separate USB soundcards and independent PTT; antenna Mode A (dual, default) and Mode B (single, optional, no simultaneous-TX claim); conservative TX arbitration/interlock; PTT off at start and released on shutdown/error; AutoTone Sync Mode A is analog only; DMR is roadmap only (stage 5); compatibility statuses SUPPORTED/PARTIAL/EXPERIMENTAL/UNVERIFIED/UNSUPPORTED; Apache-2.0 proposed (not yet confirmed).

## Impact of G-03 on the baseline (recorded, not yet discussed)

The master prompt targets Linux/Debian. G-03 extends that to Windows. Consequences to decide before gateway stage 2:

1. **Audio**: CPAL supports Windows (WASAPI) and Linux (ALSA). One code base is possible, but stable device identification differs per OS (Linux: by-path/USB serial; Windows: endpoint ID). A per-OS identification layer is needed.
2. **PTT**: the method differs per OS (GPIO/serial RTS/DTR/HID). The `PttLine` interface is the same, the implementation is per OS. The PTT method is unverified for the FC10 PRO.
3. **Service**: Linux uses systemd; Windows uses a Windows Service. Both must release PTT when stopping.
4. **PostgreSQL on Windows**: heavier for a small pilot. Proposal: configuration storage behind a trait, PostgreSQL as the main backend; the Windows backend decision awaits approval.
5. **UI**: the gateway uses a web dashboard (same on both OSes). GPUI stays only for the Windows Programming desktop app.
6. **GPUI Linux build limitation**: `xattr 0.2.3` fails on the Linux development machine. Linux for the Programming desktop app is unproven; the Programming web interface is the Linux path that already works.

## Programming → Gateway flow (G-04), design limits

- Programming produces a **radio profile file** (model, band, RX/TX tone, cable notes) that the Gateway imports with validation.
- Only data from a verified radio read or operator input enters a profile; no guessed values.
- The Gateway never writes to a radio. Configuration happens only from Programming, through the existing safety gates.
- Per-capability status stays honest: a profile that has not been tested is marked `UNVERIFIED`.

## Open questions

- DB backend on Windows (G-03 point 4).
- Apache-2.0 licence: confirm before publishing.
- Whether the FC10 PRO has a programming protocol (decides whether Programming can set tones, or only give manual instructions).

## Stage 1 status (2026-12-07)

Proposed defaults were used to start (not yet confirmed in detail by the owner): one code base, `PttLine` as the interface, storage behind a trait. What exists is logic + mocks only (not hardware evidence):
- `radlink-ptt`: per-radio state, watchdog, exclusive interlock (simultaneous TX only with written RF evidence), emergency release, fail-safe on startup/Drop/disconnect, audit. 10 tests.
- `radlink-bridge`: MonitorOnly / SimulatedBridge / ControlledBridge (needs every `SafetyChecks` item), anti-loop, source lock-out after timeout. 9 tests.

## Configuration status (2026-12-07)

`radlink-config` + `configs/gateway.example.toml`: TOML with validation (unique ids, one radio per band, a stable audio selector is required, TX limit 1–600 s, bridge rules must reference existing radios, simultaneous TX needs RF evidence and is not allowed with a single antenna, `controlled_bridge` is refused while a radio is `unverified` or its PTT is unverified, tokens are only environment variable names). 10 tests. The audio selectors in the example are still placeholders.

## Gateway server status (2026-12-07)

`radlink-gateway` (Axum): `/healthz`, `/readyz`, `/api/status`, `/api/audit`, `/api/config` (admin), `/api/tx/{request,release,emergency-release}`, `/api/sim/rx`, `/api/audio/devices`, dashboard at `/`. Bearer tokens from environment variables (minimum 16 characters, no defaults), admin/operator roles, rate limit of 20 commands per 10 s, the `X-Operator` header is required for control commands (it goes into the audit), 200 ms watchdog, shutdown releases PTT, binds to 127.0.0.1 by default. **The backend is always `simulated`**; start-up is refused for `controlled_bridge` or a physical PTT method. 12 tests + a manual smoke test. Not yet present: TLS (put it behind a reverse proxy), replay protection, configuration import, persistent audit storage.

## Audio status (2026-12-07)

`radlink-audio`: CPAL/ALSA enumeration, device selection (AND of all selectors, ambiguity refused, order-independent), dBFS level meter, clipping and silence detection, a ring buffer that counts underruns/overruns and reports latency, a synthetic sine source, a synthetic loopback. 13 tests. Gateway endpoint `/api/audio/devices`. Not yet present: capture/playback streams to a device, handling of many PCMs per card, reconnect when a device drops.
