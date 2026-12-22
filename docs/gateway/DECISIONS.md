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
| G-06 | The project is licensed under **Apache-2.0** (2026-12-22). | Owner |

## Decisions from the Gateway master prompt (baseline)

Rust; Tokio; Axum; CPAL audio (ALSA on Linux); PostgreSQL for configuration/profiles/audit; a light web UI separated from the core; no Kubernetes/Redis/Kafka; no SIP/VoIP/WebRTC; pilot of two SCOM FC10 PRO radios (VHF + UHF) with separate USB soundcards and independent PTT; antenna Mode A (dual, default) and Mode B (single, optional, no simultaneous-TX claim); conservative TX arbitration/interlock; PTT off at start and released on shutdown/error; AutoTone Sync Mode A is analog only; DMR is roadmap only (stage 5); compatibility statuses SUPPORTED/PARTIAL/EXPERIMENTAL/UNVERIFIED/UNSUPPORTED; Apache-2.0 (confirmed, G-06).

## Impact of G-03 on the baseline (recorded, not yet discussed)

The master prompt targets Linux/Debian. G-03 extends that to Windows. Consequences to decide before gateway stage 2:

1. **Audio**: CPAL supports Windows (WASAPI) and Linux (ALSA). One code base is possible, but stable device identification differs per OS (Linux: by-path/USB serial; Windows: endpoint ID). A per-OS identification layer is needed.
2. **PTT**: the method differs per OS (GPIO/serial RTS/DTR/HID). The `PttLine` interface is the same, the implementation is per OS. The PTT method is unverified for the FC10 PRO.
3. **Service**: Linux uses systemd; Windows uses a Windows Service. Both must release PTT when stopping. *(Done 2026-12-22.)*
4. **PostgreSQL**: *(Decided 2026-12-22.)* Local first on both systems: configuration is a file and the audit log a local file. PostgreSQL is an optional central archive, never needed to operate a radio, so Windows needs no database.
   **Updates on Windows** *(2026-12-22, owner)*: installed copies update themselves from every release, and every change on `main` is a release. An own Ed25519 key signs the update description, because the installer has no code-signing certificate and runs as SYSTEM. Linux is updated by hand.
5. **UI**: the gateway uses a web dashboard (same on both OSes). GPUI stays only for the Windows Programming desktop app.
6. **GPUI Linux build limitation**: `xattr 0.2.3` fails on the Linux development machine. Linux for the Programming desktop app is unproven; the Programming web interface is the Linux path that already works.

## Programming → Gateway flow (G-04), design limits

- Programming produces a **radio profile file** (model, band, RX/TX tone, cable notes) that the Gateway imports with validation.
- Only data from a verified radio read or operator input enters a profile; no guessed values.
- The Gateway never writes to a radio. Configuration happens only from Programming, through the existing safety gates.
- Per-capability status stays honest: a profile that has not been tested is marked `UNVERIFIED`.

## Open questions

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

## AutoTone status (2026-12-07)

`radlink-tone` now has three layers: normalisation/comparison (`lib.rs`), detection from audio (`detect.rs`) and the detected → mapped → applied state model (`autotone.rs`). 24 tests, all on synthetic signals.

- **CTCSS**: Goertzel over all 50 standard tones on a 4th-order low-passed, Hann-windowed signal (needs ≥ 500 ms; ≥ 1 s recommended). Confidence from the tone's share of signal power and its margin over tones ≥ 4 Hz away. Off-grid frequencies (e.g. 90.0 Hz) never reach `High`.
- **DCS**: matched filter over the 23-bit code word at 134.4 bit/s, all rotations. The word construction is **verified against a published value** (D023N = `0x763813`, inverted `0x09C7EC`; the generator that matches this layout is `0xC75`, not `0xAE3`) and every table code is a valid Golay codeword. Different codes share the same bits on air (e.g. 023N ≡ 047I), so the detector returns **all equivalent candidates** and the state model asks the operator to choose.
- **State model**: `Applied` can only be reached by an explicit operator confirmation of the mapped tone; detection or mapping alone never sets it. Statuses: Detected / Mapped / Applied / Unsupported / LowConfidence / Failed, with history.

Not verified (needs real radio audio): behaviour with real speech overlapping the CTCSS band, squelch tails, discriminator polarity (the N/I mapping assumes bit 1 = positive level), and the CTCSS/DCS tables per radio model. The audio capture path that feeds these detectors does not exist yet.

References for the DCS code word: [Rebuilt From the Air, Part 3 (GopherTrunk)](https://gophertrunk.org/blog/solution-postmortem/rebuilt-from-the-air-03-ctcss-dcs-tone-gates/) and [dsd-neo PR #586](https://github.com/arancormonk/dsd-neo/pull/586).

## Audio loss handling (2026-12-07)

The gateway polls audio devices once per second and feeds `SelectionTracker`. Losing or ambiguating a radio's input or output releases its PTT immediately and marks it Disconnected. TX is refused (409) unless both devices of the radio are present and stable for 2 s. Reconnecting returns the radio to Idle and never asserts PTT. A failed enumeration is treated as "no devices" (fail-safe). Events appear in `/api/status` as `audio_events`.

Unverified: behaviour with real USB soundcards (see the ALSA multiple-PCM ambiguity in HARDWARE-VERIFICATION.md). With the placeholder selectors in the example config, TX stays denied until real selectors match.

## Persistent audit (2026-12-07)

PTT and audio events are persisted by an `AuditSink` (append-only JSON lines, default `audit/gateway-audit.jsonl`, override with `--audit-file`; the file must be writable at startup or the gateway refuses to start). Each record carries a UTC timestamp derived from the process start time plus elapsed monotonic time, so it can drift from wall clock if the system clock is stepped. If a write fails, PTT release keeps working but new TX is refused (503) until a later write succeeds; missed entries are then written. `/api/status` reports `audit_persisted`.

Not done at that time: PostgreSQL, log rotation, tamper protection. All three were added on 2026-12-22.

## Configuration import (2026-12-07)

`POST /api/config/validate` (admin only, rate limited, 64 KiB max, body `{"toml": "..."}`) checks a candidate configuration and reports schema/semantic issues plus things this build refuses to run (controlled_bridge, any physical PTT method). It never applies anything (`applied: false` always): the running configuration changes only by editing the file and restarting. Live reload is deliberately not implemented because changing PTT-related settings under a running transmitter is a safety risk.

## Radio profile (2026-12-07)

`radlink-profile` implements the Programming → Gateway hand-off (G-04) as a versioned TOML file (`schema_version = 1`, unknown fields rejected). It carries model, band, compatibility status (with an evidence reference from `partial` upwards) and operator-confirmed CTCSS/DCS tones. It deliberately carries **no** PTT wiring, audio selectors, frequencies or levels. `to_radio_config` yields a gateway radio entry with PTT `unverified`, so importing a profile can never enable transmission.

`POST /api/config/merge-profile` (admin, rate limited) adds a profile plus operator-supplied id and audio selectors to the running configuration and returns the validated candidate TOML. It is a dry run (`applied: false`): save the text as the config file and restart.

Not done yet: Programming does not export profiles (no radio read/write exists).

## Audit follow-up (2026-12-22)

The sections above describe the state on 2026-12-07. Changes since then (persistent audit format, rate limits, readiness, capture streams, token file, network binding, AutoTone from live audio, Linux packaging) are in [AUDIT-2026-12-22](AUDIT-2026-12-22.md) and [SECURITY](SECURITY.md).
