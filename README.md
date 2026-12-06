# RADLINK

Satu workspace Rust, dua lini produk:

- **Programming**: deteksi kabel USB programming secara pasif dan (kelak) setel radio HT. Desktop Windows (GPUI) dan antarmuka web.
- **Gateway**: bridge audio/PTT antar radio (VHF ↔ UHF) dengan interlock, watchdog, dan audit. Bukan PBX/SIP/VoIP.

Alur: setel radio di Programming → profil radio → Gateway.

## Status jujur
Semua hasil saat ini berasal dari build dan tes (mock/sintetis). Belum ada kabel, radio, atau soundcard nyata yang diuji. Kompatibilitas tidak diklaim sebelum diuji.

## Perintah
```
cargo test --workspace --exclude radlink-desktop
cargo run -p radlink-web -- --demo      # Programming (web), http://127.0.0.1:8090
```
`radlink-desktop` (GPUI) hanya dibangun di Windows; unduh `.exe` dari artifact GitHub Actions.

Dokumentasi: [docs/README.md](docs/README.md).
