<div align="center">

![RADLINK](docs/images/banner.svg)

**Know what is plugged in. Bridge two radios. Never transmit by accident.**

[![Build](https://github.com/fneesa/radlink/actions/workflows/windows-build.yml/badge.svg)](https://github.com/fneesa/radlink/actions/workflows/windows-build.yml)
[![License](https://img.shields.io/badge/license-Apache--2.0-5aa9ff)](LICENSE)
![Rust](https://img.shields.io/badge/Rust-2021-orange?logo=rust)
![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20Linux-5ef2d6)
![Status](https://img.shields.io/badge/status-pre--hardware%20%C2%B7%20not%20tested%20on%20air-yellow)

[Overview](#-overview) · [Features](#-features) · [Quick start](#-quick-start) · [Configuration](#%EF%B8%8F-configuration) · [API](#-gateway-api) · [Architecture](#-architecture) · [Safety](#%EF%B8%8F-safety-by-design) · [Status](#-honest-status) · [Roadmap](#%EF%B8%8F-roadmap)

</div>

> [!IMPORTANT]
> RADLINK is **not ready for on-air use**. No real radio, cable, PTT adapter or USB soundcard has been tested yet. The gateway only simulates transmitting, unless you [set up a PTT adapter](docs/gateway/PTT.md).

## 📡 Overview

RADLINK has three products for VHF/UHF radio operators:

| | 🔌 Programming | 🎙️ Gateway | 📱 Voice |
|---|---|---|---|
| **Purpose** | Detect USB programming cables passively and report honestly what is known; later, configure handheld radios | Bridge audio and PTT between radios, for example VHF ↔ UHF at a base station | Push-to-talk groups for Android PoC handhelds and phones, over the internet |
| **Interface** | Windows desktop app (GPUI) and web UI | Web dashboard and REST API | Android app and admin page |
| **Platforms** | Windows · Linux (web) | Linux · Windows | Android 5+ · server on Linux |

They share one flow: **configure a radio in Programming → export a radio profile → load it into the Gateway.** Profile export from Programming is not built yet; the Gateway can already check and merge a profile.

A radio on a gateway can be a [member of a voice group](docs/gateway/VOICE.md), so that people with a conventional radio talk with people who have a phone or a PoC handheld. RADLINK is not a PBX or SIP product.

<div align="center">

![Gateway dashboard](docs/images/gateway-dashboard.png)

*The gateway in simulation. "Radio VHF" listens to a virtual sound device that plays an 88.5 Hz tone; "Radio UHF" has no device, so the gateway reports that it is not ready.*

</div>

## ✨ Features

**Gateway**

- **PTT control**, simulated or through a [USB serial adapter](docs/gateway/PTT.md), with an exclusive interlock, a time limit per radio, emergency release, and retries for a release that was not confirmed
- **Live audio capture** with levels, clipping, silence, latency, overruns and automatic reconnect
- **AutoTone**: finds CTCSS and DCS tones in received audio, then waits for an operator to confirm them
- **Health per subsystem**: PTT, audio, audit and watchdog are reported separately
- **Audit log** that is rotated, hash-chained and verifiable, with a redacted export and an incident list
- **Access control** with named credentials that can be revoked without a restart

**Voice**

- **One speaks, the others listen.** The server decides who may speak, and a transmission ends after a time limit or a lost connection
- **Conventional radios in the same groups**, through a gateway, without an extra device for their users. One code on its dashboard makes all its radios members
- **PTT button of the handheld**, learned by pressing it, also with the screen off where the device allows it
- **Joining with a QR code** that works once; a lost device is removed at once
- **Your own server.** No voice is stored, and the microphone is off unless you speak

**Programming**

- **Passive USB detection** that never writes to a device
- **Compatibility database** in which every claim needs test evidence
- **Guarded protocol framework**: a write needs a verified backup of the same device and is read back afterwards

<div align="center">

![Programming web UI in demo mode](docs/images/programming-web.png)

*Programming web UI with a simulated CH340 cable. The chip alone does not identify the cable, so it is only "possibly" detected.*

</div>

## 🚀 Quick start

You need a stable [Rust toolchain](https://rustup.rs). On Debian or Ubuntu also run `sudo apt install libasound2-dev pkg-config cmake`.

**Gateway** (simulated) → <http://127.0.0.1:8100>

```bash
export RADLINK_ADMIN_TOKEN=$(openssl rand -hex 32)
export RADLINK_OPERATOR_TOKEN=$(openssl rand -hex 32)
echo "$RADLINK_OPERATOR_TOKEN"      # paste this into the dashboard
cargo run -p radlink-gateway -- --config configs/gateway.example.toml
```

TX stays refused until every radio has a real sound card. `--list-audio` shows what is there; `--setup-audio` listens to all inputs and helps to assign them. Internal, USB and mixed cards work, and two radios can share one stereo card.

**Programming web UI** (demo) → <http://127.0.0.1:8090>

```bash
cargo run -p radlink-web -- --demo
```

**Prebuilt files** are attached to each run on the [Actions](https://github.com/fneesa/radlink/actions/workflows/windows-build.yml) page: `radlink-windows` with the installer `radlink-setup-x64.exe`, and `radlink-linux` with a systemd service. [Installing](docs/gateway/INSTALL.md) covers Windows, Linux and Proxmox (VM or container); [Operations](docs/gateway/OPERATIONS.md) covers updating and recovery.

## ⚙️ Configuration

Copy [`configs/gateway.example.toml`](configs/gateway.example.toml). The defaults are conservative, and an unknown key is an error, so a typo cannot silently become a default.

```toml
gateway_id   = "gateway-01"
antenna_mode = "dual_external"
bridge_mode  = "monitor_only"      # or "simulated_bridge"

[audio]
capture = true                     # needed for levels and AutoTone

[[radios]]
id = 1
name = "Radio VHF"
band = "vhf"
model = "SCOM FC10 PRO"
max_tx_secs = 60
audio_in  = { auto = true }        # the only real sound card; --setup-audio if there are more
audio_out = { auto = true }
tones     = { ctcss = true, dcs = true }   # only what you know the radio supports
```

This is an excerpt; `[interlock]` and `[auth]` are also required.

| Command-line option | Effect |
|---|---|
| `--config <file>` | Configuration file (default `configs/gateway.toml`) |
| `--addr <ip:port>` | Listen address (default `127.0.0.1:8100`). Non-local addresses need `remote_access = "behind_tls_proxy"` |
| `--audit-file <file>` | Audit log (default `audit/gateway-audit.jsonl`) |
| `--data-dir <dir>` | Keep configuration, tokens and audit log in one folder; `--init` creates it with random tokens |
| `--install-service` · `--uninstall-service` | Windows service; add `--start` to start it |
| `--list-audio` | Show the sound cards and how to refer to them |
| `--list-serial` | Show the serial ports for a [PTT adapter](docs/gateway/PTT.md) |
| `--test-ptt <radio>` | Transmit for one second, after a confirmation |
| `--setup-audio` | Listen to the inputs, assign cards to radios and save the choice |
| `--central` | Overview of [several gateways](docs/gateway/CENTRAL.md) instead of a gateway |
| `--apply-proposal` | Show and, if you agree, apply the configuration proposed by the centre |
| `--test-alert` | Send a test message to the `[alerts]` webhook |
| `--verify-audit <file>` | Check an audit log and exit |
| `--hash-token` | Turn a token from standard input into a token file entry |

## 🔗 Gateway API

Send `Authorization: Bearer <token>`. With the shared tokens, commands also need an `X-Operator` name.

| Endpoint | Role | Purpose |
|---|---|---|
| `GET /healthz` · `GET /readyz` | none | Process alive · ready, per subsystem |
| `GET /api/status` | operator | Radios, audio, health |
| `GET /api/audio/devices` | operator | Sound devices and how the selectors match |
| `GET /api/audit` · `GET /api/incidents` | operator | Recent events · problems only |
| `POST /api/tx/request` · `/release` · `/emergency-release` | operator | PTT |
| `GET /api/tone` · `POST /api/tone/detect` · `/select` · `/confirm` | operator | AutoTone |
| `POST /api/sim/rx` | operator | Simulate a received signal; the voice group of the radio hears a test tone |
| `POST /api/voice/join` · `/leave` | admin | Make all radios members of a voice group with one code · end it |
| `POST /api/tx/clear-fault` | admin | Return a checked radio to service |
| `GET /api/audit/export` | admin | Export with operator names replaced |
| `GET /api/config` · `POST /api/config/validate` · `/merge-profile` | admin | Read, check and merge; never applied while running |

```bash
curl -s http://127.0.0.1:8100/api/tone/detect \
  -H "Authorization: Bearer $RADLINK_OPERATOR_TOKEN" -H "X-Operator: dewi" \
  -H "Content-Type: application/json" -d '{"radio": 1}'
```

## 🧱 Architecture

```mermaid
flowchart LR
  subgraph Programming
    M[monitor<br/>USB polling] --> C[core]
    K[compat<br/>evidence DB] --> C
    C --> W[web UI]
    C --> D[desktop]
    A[adapters<br/>guarded protocols] -.planned.-> C
  end
  subgraph Gateway
    G[gateway<br/>API + dashboard] --> P[ptt<br/>interlock + watchdog]
    G --> B[bridge<br/>anti-loop rules]
    AU[audio<br/>capture streams] --> T[tone<br/>CTCSS / DCS]
    AU --> G
    T --> G
    CF[config<br/>validation] --> G
    G --> AL[(audit log)]
  end
  C -. radio profile, planned .-> CF
```

Audio capture and the PTT watchdog run apart from HTTP requests, so a slow request cannot hold up a release.

<details>
<summary><b>All crates</b></summary>

| Crate | Purpose |
|---|---|
| `radlink-domain` | Brand-neutral model: devices, steps, confidence |
| `radlink-monitor` | USB polling with debounce (SetupAPI on Windows) |
| `radlink-compat` | Compatibility database; claims need test evidence |
| `radlink-diag` | Append-only journal, serial masking, redacted export |
| `radlink-core` | Combines monitor, database and journal for all UIs |
| `radlink-web` · `radlink-desktop` | Web UI (Axum) · Windows desktop (GPUI) |
| `radlink-adapters` | Limited probing, capability gates, verified backup and write |
| `radlink-tone` | CTCSS/DCS tables, detection, detected → mapped → applied |
| `radlink-ptt` | PTT state, interlock, watchdog, fail-safe |
| `radlink-bridge` | Bridge rules with anti-loop |
| `radlink-config` · `radlink-profile` | Gateway configuration · radio profile |
| `radlink-audio` | Devices, capture and playback streams, level analysis |
| `radlink-gateway` | Server, access control, dashboard, audit log |
| `radlink-service` | Login and audit log for the gateway and the voice server |
| `radlink-media` | A LiveKit room for sound, for the gateway |
| `radlink-voice` | Voice server: devices, groups, who may speak, admin page |
| `radlink-updater` | Signs releases and installs them on Windows |

</details>

## 🛡️ Safety by design

- **Nothing transmits by itself.** Detection, checks and AutoTone never key a radio.
- **PTT is off at startup** and is released on shutdown, timeout, audio loss and emergency release.
- **One radio at a time**, unless the configuration refers to written RF test evidence.
- **A stuck PTT blocks every other radio.** The release is retried, and only an admin can clear the fault.
- **Releasing is never rate limited.**
- **No audit, no TX.** If the audit log cannot be written, new TX is refused; releases still work.
- **No guessing.** Pinouts, levels and protocols stay `UNVERIFIED` until they are measured.

If the computer freezes, software cannot release PTT. Set a time limit in the radio, too. See [Security](docs/gateway/SECURITY.md) for the threat model.

## 🔎 Honest status

A build or a simulation is not hardware evidence, so no compatibility is claimed.

| Area | State |
|---|---|
| USB detection, compatibility database | ✅ Built · tested with fake devices |
| Gateway PTT, interlock, audit, access control | ✅ Built · tested with simulated radios |
| PTT through USB serial (RTS, DTR) | 🧪 Emulated FTDI adapter in a VM · no real adapter, no radio, not on Windows |
| Audio capture, device loss | 🧪 Tested with virtual ALSA devices · no real soundcard |
| Sound card detection and setup | 🧪 Internal, USB and equal cards, emulated in a VM · no real soundcard |
| AutoTone (CTCSS/DCS) | 🧪 Tested with generated signals · no radio audio |
| Playing a voice group to a radio | 🧪 Virtual sound card, real LiveKit · no real soundcard, no radio |
| Windows desktop app | 🧪 Starts and stays open in CI (demo mode) · nobody has used it with a cable |
| Windows installer and service | 🧪 Install, update and removal tested in CI · not code-signed |
| Central audit archive (PostgreSQL) | 🧪 Tested in CI with PostgreSQL 17 · optional |
| Several gateways, proposals, alerts | 🧪 Tested with two gateways on one computer · optional |
| Automatic updates on Windows | 🧪 Signed releases, with a way back if one fails · tested in CI |
| Linux service package | 🧪 Installed in a Debian 13 VM · not on a real machine yet |
| Proxmox container script | 🧪 Dry run only · not on a real Proxmox host yet |
| Voice server and Android app | 🧪 Emulators with Android 9 and 15, real LiveKit · no real handheld, no mobile network |
| Radios in voice groups | 🧪 Both ways with the app in an emulator · no real radio |
| Radio protocols, connector of the SCOM FC10 PRO | ⏳ Need hardware and documentation |

## 🗺️ Roadmap

- [x] PTT safety, access control, audit log, CI checks
- [x] Audio capture engine and AutoTone from live audio (software)
- [ ] First USB soundcard test record
- [x] PTT through a USB serial adapter, and playback to a radio (software)
- [ ] First transmission of a SCOM FC10 PRO, with a test record
- [x] Radio profiles from Programming to the Gateway
- [ ] First real radio protocol
- [x] Windows installer and service, with automatic updates
- [x] Central audit archive in PostgreSQL for one or more gateways
- [x] Voice server and app for Android PoC handhelds and phones
- [x] Radios on a gateway as members of a voice group
- [x] Several gateways on one page, with alerts and configuration proposals

Testing with real hardware helps most: the [test record template](docs/gateway/HARDWARE-VERIFICATION.md#7-test-record-template) lists what to note.

## 📚 Documentation

| Gateway | Programming | Voice |
|---|---|---|
| [Operations](docs/gateway/OPERATIONS.md) | [Product summary](docs/programming/00-prd-summary.md) | [Installing the server](docs/voice/INSTALL.md) |
| [Security](docs/gateway/SECURITY.md) | [Architecture and detection](docs/programming/01-architecture-and-detection-flow.md) | [Devices](docs/voice/DEVICES.md) |
| [Decisions](docs/gateway/DECISIONS.md) | [Test plan](docs/programming/04-test-plan.md) | [Privacy](docs/voice/PRIVACY.md) |
| [Radios in voice groups](docs/gateway/VOICE.md) | [Risks and decisions](docs/programming/05-risks-and-decisions.md) | |
| [Technical audit](docs/gateway/AUDIT-2026-12-22.md) | | |

## 🤝 Contributing

Code, UI, docs and commit messages are in English. CI runs these checks on every pull request:

```bash
cargo fmt --all --check
cargo clippy --workspace --exclude radlink-desktop --all-targets -- -D warnings
cargo test --workspace --exclude radlink-desktop
cargo deny --exclude radlink-desktop check
```

The desktop crate targets Windows and is built there by CI.

## 📄 License

[Apache-2.0](LICENSE). Contributions are accepted under the same license.
