# Decisions — Gateway Product Line

Status: the software is in place, but no hardware has been tested. Updated: 2026-12-23.

## Locked decisions from the project owner

| ID | Decision | Source |
|----|----------|--------|
| G-01 | The repo and product name stay **RADLINK** (`fneesa/radlink`). No rename. | Owner |
| G-02 | **One workspace, two product lines**: *Programming* (configure radios) and *Gateway* (bridge/base station). | Owner |
| G-03 | Both lines must have **Windows and Linux** versions. | Owner |
| G-04 | Product flow: a radio is configured in Programming, then pointed at the Gateway. | Owner |
| G-05 | The repo and the application use **English** (code, comments, UI text, docs). | Owner |
| G-06 | The project is licensed under **Apache-2.0** (2026-12-22). | Owner |
| G-07 | A third product line, **Voice**: an own app for Android PoC handhelds and phones, with a self-hosted LiveKit for the sound (2026-12-22). This replaces "no WebRTC" below for this line only; still no SIP and no PBX. | Owner |
| G-08 | Conventional radios on a gateway become members of a voice group, without a PoC handheld (2026-12-22). Built: [VOICE](VOICE.md). | Owner |
| G-09 | The PTT goes through a USB serial adapter (RTS or DTR) (2026-12-23). Built, not tested with hardware: [PTT](PTT.md). | Owner |
| G-10 | An administrator makes all radios of a gateway members with one code on the dashboard (2026-12-23). Whether a radio transmits for the group is still decided only in `gateway.toml`. Built: [VOICE](VOICE.md). | Owner |

## Decisions from the Gateway master prompt (baseline)

Rust; Tokio; Axum; CPAL audio (ALSA on Linux); PostgreSQL for configuration/profiles/audit; a light web UI separated from the core; no Kubernetes/Redis/Kafka; no SIP/VoIP/WebRTC; pilot of two SCOM FC10 PRO radios (VHF + UHF) with separate USB soundcards and independent PTT; antenna Mode A (dual, default) and Mode B (single, optional, no simultaneous-TX claim); conservative TX arbitration/interlock; PTT off at start and released on shutdown/error; AutoTone Sync Mode A is analog only; DMR is roadmap only (stage 5); compatibility statuses SUPPORTED/PARTIAL/EXPERIMENTAL/UNVERIFIED/UNSUPPORTED; Apache-2.0 (confirmed, G-06).

## Impact of G-03 on the baseline

The master prompt targets Linux/Debian. G-03 extends that to Windows:

1. **Audio**: CPAL supports Windows (WASAPI) and Linux (ALSA). One code base is possible, but stable device identification differs per OS (Linux: by-path/USB serial; Windows: endpoint ID). *(Done 2026-12-22, see [INSTALL](INSTALL.md#sound-cards).)*
2. **PTT**: the method differs per OS (GPIO/serial RTS/DTR/HID). The `PttLine` interface is the same on both. *(Serial since 2026-12-23, G-09.)* The connector of the FC10 PRO is unverified.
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

## Decisions made while building

| Topic | Decision | Reason |
|---|---|---|
| PTT | `PttLine` is the interface, with a simulated and a serial implementation. Without its adapter, a radio with a physical PTT is not usable; it is never simulated instead. `controlled_bridge` is refused at start | A mock must never be mistaken for hardware |
| Serial PTT *(2026-12-23)* | The port has a lasting name, the line has no default, and the port stays open. Each line has a thread of its own; after 0.5 s without an answer it counts as failed | The wrong adapter or line keys the wrong radio or never stops. Linux raises the lines whenever a port is opened. A hung adapter must not stop the watchdog of the other radios |
| Playing to a radio *(2026-12-23)* | Only from a voice group, only with a physical PTT, only while it is on | Sound without PTT could key a radio with VOX, a PTT without sound blocks the channel |
| Interlock | One radio transmits at a time, unless the configuration names written RF evidence | Two transmitters can damage a receiver |
| Audio loss | A lost or ambiguous sound card releases PTT at once. Its return never asserts PTT | Fail safe |
| Audit | No TX without a stored record. Releases always work | |
| Applying a configuration | Only by changing the file and restarting. The API checks and prepares, but never applies | Changing PTT settings under a running transmitter is a risk |
| Radio profile | Carries model, band, status with evidence, and tones a person confirmed. No PTT wiring, sound cards, frequencies or levels; an imported radio has PTT `unverified` | These depend on the installation |
| Profile export *(2026-12-22)* | The Programming web interface writes a profile from what a person enters, always `unverified`. The GPUI desktop app does not have it | No radio can be read yet |
| Several gateways *(2026-12-22)* | The overview is a mode of the gateway program and talks only to PostgreSQL. It cannot key a radio, and only proposes configurations | No open ports at radio sites, no second program to maintain, and a hacked centre cannot transmit |
| Conflicts *(2026-12-22)* | A proposal names the configuration it was made from. If the gateway has another one by now, it is refused, not merged | A central change must not silently undo a local one |
| Radios in voice groups *(2026-12-22)* | The gateway joins as a member like a phone and connects outwards only. `str0m` does WebRTC inside the gateway, not the LiveKit SDK | No open port at a radio site. Measured: 10 instead of 30 MB, no prebuilt binary of others, no newer C++ compiler. The price: own signalling code, and no voice over TCP |
| Group to radio *(2026-12-22)* | Off by default. Only while the person with the permission sends sound, and only through the same checks as a person at the dashboard | A stranger or a broken connection must not key a transmitter |
| Alerts *(2026-12-22)* | A webhook, from the gateway or the centre | Works with most chat and paging services without an account in RADLINK |

What was confirmed, fixed and tested is in [AUDIT-2026-12-22](AUDIT-2026-12-22.md).

## AutoTone

Three layers in `radlink-tone`: normalisation and comparison (`lib.rs`), detection from audio (`detect.rs`) and the detected → mapped → applied state model (`autotone.rs`).

- **CTCSS**: Goertzel over all 50 standard tones on a 4th-order low-passed, Hann-windowed signal (needs ≥ 500 ms; ≥ 1 s recommended). Confidence from the tone's share of signal power and its margin over tones ≥ 4 Hz away. Off-grid frequencies (e.g. 90.0 Hz) never reach `High`.
- **DCS**: matched filter over the 23-bit code word at 134.4 bit/s, all rotations. The word construction is **verified against a published value** (D023N = `0x763813`, inverted `0x09C7EC`; the generator that matches this layout is `0xC75`, not `0xAE3`) and every table code is a valid Golay codeword. Different codes share the same bits on air (e.g. 023N ≡ 047I), so the detector returns **all equivalent candidates** and the state model asks the operator to choose.
- **State model**: `Applied` can only be reached by an explicit operator confirmation of the mapped tone; detection or mapping alone never sets it. Statuses: Detected / Mapped / Applied / Unsupported / LowConfidence / Failed, with history.

Not verified (needs real radio audio): behaviour with real speech overlapping the CTCSS band, squelch tails, discriminator polarity (the N/I mapping assumes bit 1 = positive level), and the CTCSS/DCS tables per radio model.

References for the DCS code word: [Rebuilt From the Air, Part 3 (GopherTrunk)](https://gophertrunk.org/blog/solution-postmortem/rebuilt-from-the-air-03-ctcss-dcs-tone-gates/) and [dsd-neo PR #586](https://github.com/arancormonk/dsd-neo/pull/586).
