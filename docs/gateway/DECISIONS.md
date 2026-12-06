# Keputusan — Lini Produk Gateway

Status: Tahap 0 (audit). Belum ada kode gateway. Tanggal: 2026-12-07.

## Keputusan terkunci dari pemilik proyek

| ID | Keputusan | Sumber |
|----|-----------|--------|
| G-01 | Nama repo dan produk tetap **RADLINK** (`fneesa/radlink`). Tidak ada perubahan nama. | Pengguna |
| G-02 | **Satu workspace, dua lini produk**: *Programming* (setel radio) dan *Gateway* (bridge/base station). | Pengguna |
| G-03 | Kedua lini harus punya versi **Windows dan Linux**. | Pengguna |
| G-04 | Alur produk: radio disetel di Programming, lalu diarahkan ke Gateway. | Pengguna |

## Keputusan dari master prompt Gateway (baseline)

Rust; Tokio; Axum; audio CPAL (ALSA di Linux); PostgreSQL untuk konfigurasi/profil/audit; UI web ringan terpisah dari core; tanpa Kubernetes/Redis/Kafka; tanpa SIP/VoIP/WebRTC; pilot dua SCOM FC10 PRO (VHF + UHF) dengan soundcard USB terpisah dan PTT independen; antena Mode A (dual, default) dan Mode B (single, opsional, tanpa klaim TX simultan); TX arbitration/interlock konservatif; PTT mati saat start dan dilepas saat shutdown/error; AutoTone Sync Mode A hanya analog; DMR hanya roadmap (Tahap 5); status kompatibilitas SUPPORTED/PARTIAL/EXPERIMENTAL/UNVERIFIED/UNSUPPORTED; Apache-2.0 diusulkan (belum dikonfirmasi).

## Dampak G-03 pada baseline (perlu dicatat, belum dibahas)

Master prompt menyebut target Linux/Debian. G-03 memperluasnya ke Windows. Konsekuensi yang harus diputuskan sebelum Tahap 1 gateway:

1. **Audio**: CPAL mendukung Windows (WASAPI) dan Linux (ALSA). Dapat satu basis kode, tetapi identifikasi perangkat stabil berbeda per OS (Linux: by-path/serial USB; Windows: endpoint ID). Perlu lapisan identifikasi per OS.
2. **PTT**: metode berbeda per OS (GPIO/serial RTS/DTR/HID). Antarmuka `PttAdapter` sama, implementasi per OS. Metode PTT belum diverifikasi untuk FC10 PRO.
3. **Service**: Linux memakai systemd; Windows memakai Windows Service. Keduanya wajib melepas PTT saat berhenti.
4. **PostgreSQL di Windows**: lebih berat untuk pilot kecil. Usulan: repositori konfigurasi lewat trait, PostgreSQL sebagai backend utama; keputusan backend Windows menunggu persetujuan.
5. **UI**: gateway memakai dashboard web (sama di kedua OS). GPUI tetap hanya untuk aplikasi desktop Programming di Windows.
6. **Kendala build Linux GPUI**: `xattr 0.2.3` gagal di mesin Linux ini (lihat riwayat). Linux untuk Programming desktop belum terbukti; antarmuka web Programming adalah jalur Linux yang sudah berjalan.

## Alur Programming → Gateway (G-04), batasan desain

- Programming menghasilkan **berkas profil radio** (model, band, tone RX/TX, catatan kabel) yang diimpor Gateway dengan validasi.
- Hanya data yang berasal dari baca radio terverifikasi atau input operator yang masuk profil; tidak ada nilai tebakan.
- Gateway tidak menulis ke radio. Penyetelan hanya dari Programming, dengan gerbang keselamatan yang sudah ada.
- Status per kapabilitas tetap jujur: profil yang belum diuji ditandai `UNVERIFIED`.

## Pertanyaan terbuka

- Backend DB di Windows (G-03 poin 4).
- Lisensi Apache-2.0: konfirmasi sebelum publikasi.
- Apakah FC10 PRO punya protokol programming (menentukan apakah Programming bisa menyetel tone, atau hanya instruksi manual).

## Status Tahap 1 (2026-12-07)

Default usulan dipakai untuk memulai (belum dikonfirmasi pengguna secara rinci): satu basis kode, `PttLine` sebagai antarmuka, penyimpanan lewat trait. Sudah ada, hanya logika + mock (bukan bukti hardware):
- `radlink-ptt`: state per radio, watchdog, interlock eksklusif (TX simultan hanya dengan bukti RF tertulis), lepas darurat, fail-safe saat startup/Drop/disconnect, audit. 10 tes.
- `radlink-bridge`: MonitorOnly / SimulatedBridge / ControlledBridge (butuh semua `SafetyChecks`), anti-loop, penguncian sumber setelah timeout. 9 tes.

Belum ada: audio (CPAL/ALSA, butuh `libasound2-dev`), PostgreSQL, API/dashboard gateway, AutoTone dari audio (deteksi tone), adapter PTT fisik, layanan systemd/Windows.

## Status konfigurasi (2026-12-07)
`radlink-config` + `configs/gateway.example.toml`: TOML dengan validasi (id unik, satu radio per band, pemilih audio stabil wajib, batas TX 1–600 dtk, aturan bridge merujuk radio yang ada, TX simultan butuh bukti RF dan tidak dengan antena tunggal, `controlled_bridge` ditolak selama radio `unverified`/PTT belum terverifikasi, token hanya nama variabel lingkungan). 10 tes. Pemilih audio pada contoh masih placeholder.

## Status server gateway (2026-12-07)
`radlink-gateway` (Axum): `/healthz`, `/readyz`, `/api/status`, `/api/audit`, `/api/config` (admin), `/api/tx/{request,release,emergency-release}`, `/api/sim/rx`, dashboard `/`. Token Bearer dari variabel lingkungan (min. 16 karakter, tanpa default), peran admin/operator, rate limit 20 perintah/10 dtk, header `X-Operator` wajib untuk perintah kontrol (masuk audit), watchdog 200 ms, shutdown melepas PTT, bind default 127.0.0.1. **Backend selalu `simulated`**; start ditolak untuk `controlled_bridge` atau metode PTT fisik. 11 tes + uji asap manual. Belum ada: TLS (taruh di belakang reverse proxy), perlindungan replay, impor konfigurasi, penyimpanan audit permanen, audio nyata.

## Status audio (2026-12-07)
`radlink-audio`: enumerasi CPAL/ALSA, pemilihan perangkat (AND semua pemilih, ambiguitas ditolak, urutan tidak berpengaruh), meter level dBFS, deteksi clipping dan senyap, ring buffer dengan hitung underrun/overrun dan latensi, sumber sinus sintetis, loopback sintetis. 13 tes. Endpoint gateway `/api/audio/devices`. Belum ada: stream capture/playback ke perangkat, penanganan banyak-PCM-per-kartu, reconnect saat perangkat putus.
