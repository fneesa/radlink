<div align="center">

# 📡 RADLINK

**Passive programming-cable detection and a safe VHF/UHF audio–PTT gateway — one Rust workspace.**

[![Build](https://github.com/fneesa/radlink/actions/workflows/windows-build.yml/badge.svg)](https://github.com/fneesa/radlink/actions/workflows/windows-build.yml)
![Rust](https://img.shields.io/badge/Rust-2021-orange?logo=rust)
![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20Linux-blue)
![Status](https://img.shields.io/badge/status-pre--hardware%20(simulation%20only)-yellow)
![Tests](https://img.shields.io/badge/tests-208%20passing-brightgreen)

[Overview](#-overview) · [Quick start](#-quick-start) · [Architecture](#-architecture) · [Safety](#-safety-by-design) · [Status](#-honest-status) · [Docs](#-documentation)

</div>

---

## ✨ Overview

RADLINK has two product lines that share one workspace and one flow:
**configure a radio in Programming → get a radio profile → use it in Gateway.**

| | 🔌 Programming | 🎙️ Gateway |
|---|---|---|
| **What it does** | Passively detects USB programming cables, reports honest per-stage status, later configures HT radios | Bridges audio and PTT between radios (e.g. VHF ↔ UHF) on a base station |
| **Interface** | Windows desktop app (GPUI) + web UI | Web dashboard + REST API (Axum) |
| **Platforms** | Windows, Linux (web) | Linux, Windows |
| **Key ideas** | Never writes to a device during detection · compatibility only from test evidence | Interlock · watchdog · PTT off at startup · audit log |

> RADLINK is **not** a PBX, SIP or VoIP product.

<div align="center">

![Programming web UI (demo mode)](docs/images/programming-web.png)

*Programming web UI in demo mode with a simulated CH340 cable. The status honestly says the cable is only "possibly" detected and the radio step is not available yet.*

![Gateway dashboard (simulated backend)](docs/images/gateway-dashboard.png)

*Gateway dashboard running against the simulated backend. Audio shows "missing" because the example config uses placeholder soundcard selectors, so TX stays denied.*

</div>

## 🚀 Quick start

```bash
# Run all tests (the desktop crate is Windows-only)
cargo test --workspace --exclude radlink-desktop

# Programming — web UI in demo mode → http://127.0.0.1:8090
cargo run -p radlink-web -- --demo

# Gateway — simulated backend, no real radio → http://127.0.0.1:8100
RADLINK_ADMIN_TOKEN=change-me-0123456789 \
RADLINK_OPERATOR_TOKEN=change-me-too-0123456789 \
  cargo run -p radlink-gateway -- --config configs/gateway.example.toml
```

- Tokens come **only** from environment variables and must be at least 16 characters.
- Copy [`configs/gateway.example.toml`](configs/gateway.example.toml) and adjust it; the example is deliberately conservative.
- Unknown keys in the configuration are errors, so a typo cannot silently fall back to a default.
- `--addr` accepts only local addresses unless `[network] remote_access = "behind_tls_proxy"` is set. The gateway has no TLS itself.
- For named, revocable credentials use `[auth] tokens_file`; `radlink-gateway --hash-token` makes the entries.
- `radlink-gateway --verify-audit audit/gateway-audit.jsonl` checks the audit log's hash chain.
- Linux audio needs `libasound2-dev` and `pkg-config`.
- **Windows `.exe`** (desktop, web, gateway)**:** download from the *Actions → Build → Artifacts* page (`radlink-windows`, includes `SHA256SUMS.txt`). Tagged `v*` releases publish them as pre-releases.

## 🧱 Architecture

```mermaid
flowchart LR
  subgraph Programming
    M[monitor<br/>USB polling] --> C[core service]
    K[compat<br/>evidence DB] --> C
    C --> W[web UI]
    C --> D[desktop GPUI]
    A[adapters<br/>guarded protocols] -.future.-> C
    T[tone<br/>CTCSS / DCS]
  end
  subgraph Gateway
    G[gateway<br/>Axum API + dashboard] --> P[ptt<br/>interlock + watchdog]
    G --> B[bridge<br/>anti-loop rules]
    G --> AU[audio<br/>devices + monitor]
    G --> CF[config<br/>validation]
    G --> AL[(audit JSONL)]
  end
  C -. radio profile .-> CF
  T --> G
```

| Crate | Purpose |
|---|---|
| `radlink-domain` | Brand-neutral model: devices, steps, confidence |
| `radlink-monitor` | USB polling with debounce (SetupAPI on Windows) |
| `radlink-compat` | Compatibility database; claims need test evidence |
| `radlink-diag` | Append-only journal, serial masking, redacted export |
| `radlink-core` | Combines monitor, database and journal for all UIs |
| `radlink-web` / `radlink-desktop` | Web UI (Tokio/Axum) and Windows desktop (GPUI) |
| `radlink-adapters` | Budget-limited probing, capability gates, write+verify |
| `radlink-tone` | CTCSS/DCS tables, detection from audio, detected→mapped→applied |
| `radlink-ptt` | PTT state, interlock, watchdog, fail-safe, audit |
| `radlink-bridge` | Monitor-only / simulated bridge with anti-loop |
| `radlink-config` | TOML gateway configuration with strict validation |
| `radlink-profile` | Radio profile: the Programming → Gateway hand-off (no PTT wiring) |
| `radlink-audio` | Device enumeration, capture/playback streams, level analysis, device-loss tracking |
| `radlink-gateway` | Server, auth, dashboard, durable audit |

## 🛡️ Safety by design

- **No automatic transmit.** Detection, audits and simulations never key a radio.
- **PTT is off at startup** and released on shutdown, on watchdog timeout, on audio-device loss and on emergency release.
- **Conservative interlock.** Only one radio transmits at a time unless written RF-verification evidence exists.
- **A stuck PTT blocks everyone.** If a release fails, the radio may still transmit: other radios stay locked out, the release is retried, and only an admin can clear the fault.
- **Releasing is never rate limited** and SIGTERM/SIGINT releases PTT before anything else.
- **Fail-safe audit.** If the audit log cannot be written, new TX is refused while releases keep working. Records are hash-chained and rotated.
- **Never guess.** Pinouts, audio levels and protocols are not assumed; unknowns are marked `UNVERIFIED`.
- **Private by default.** Serial numbers are masked on export; the gateway binds to `127.0.0.1`; tokens are never hard-coded.

## 🔎 Honest status

Everything so far is verified by builds and **mock or synthetic tests only**. No real cable, radio or USB soundcard has been tested, so no compatibility is claimed.

| Area | State |
|---|---|
| USB detection, compatibility DB, journal | ✅ Implemented · tested with fake devices |
| Web UI and Windows build in CI | ✅ Builds · desktop never run by us |
| Protocol adapters | 🧪 Safe framework only · no real protocol |
| Gateway PTT, interlock, bridge, audit, API | ✅ Implemented · **simulated backend only** |
| Audio enumeration / loss handling | 🧪 Implemented · untested on real USB soundcards |
| Audio capture streams | 🧪 Implemented, off by default · tested with synthetic data and ALSA `null` only |
| Audio playback streams | 🧪 Library only · the gateway never opens one |
| CTCSS / DCS detection | 🧪 Synthetic signals only (DCS word checked against a published value) |
| Physical PTT, radio protocols, DMR | ⏳ Needs hardware and documentation |

Compatibility labels used across the project: `SUPPORTED` · `PARTIAL` · `EXPERIMENTAL` · `UNVERIFIED` · `UNSUPPORTED`.

## 📚 Documentation

- [Documentation index](docs/README.md)
- Gateway: [decisions](docs/gateway/DECISIONS.md) · [security](docs/gateway/SECURITY.md) · [audit follow-up](docs/gateway/AUDIT-2026-12-22.md) · [hardware verification](docs/gateway/HARDWARE-VERIFICATION.md)
- Programming: [PRD summary](docs/programming/00-prd-summary.md) · [architecture](docs/programming/01-architecture-and-detection-flow.md) · [test plan](docs/programming/04-test-plan.md) · [risks](docs/programming/05-risks-and-decisions.md)

## 🤝 Contributing

The repository and application are **English only** (code, UI, docs, commit messages). Before opening a change run `cargo fmt --all --check`, `cargo clippy --workspace --exclude radlink-desktop --all-targets -- -D warnings`, `cargo test --workspace --exclude radlink-desktop` and `cargo deny --exclude radlink-desktop check`; CI enforces all four. 

## 📄 License

[Apache-2.0](LICENSE). Contributions are accepted under the same license.
