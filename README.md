# RADLINK

One Rust workspace, two product lines:

- **Programming**: passively detects USB programming cables and (later) configures HT radios. Windows desktop app (GPUI) and a web interface.
- **Gateway**: audio/PTT bridge between radios (VHF ↔ UHF) with interlock, watchdog, and audit. Not a PBX/SIP/VoIP product.

Flow: configure a radio in Programming → radio profile → Gateway.

## Honest status
Every result so far comes from builds and tests (mock/synthetic). No real cable, radio, or soundcard has been tested. Compatibility is not claimed until it has been tested.

## Commands
```
cargo test --workspace --exclude radlink-desktop
cargo run -p radlink-web -- --demo      # Programming (web), http://127.0.0.1:8090
RADLINK_ADMIN_TOKEN=... RADLINK_OPERATOR_TOKEN=... \
  cargo run -p radlink-gateway -- --config configs/gateway.example.toml   # Gateway (simulated), http://127.0.0.1:8100
```
`radlink-desktop` (GPUI) is only built on Windows; download the `.exe` from the GitHub Actions artifacts.
The Linux build of the audio layer needs `libasound2-dev` and `pkg-config`.

Documentation: [docs/README.md](docs/README.md).
