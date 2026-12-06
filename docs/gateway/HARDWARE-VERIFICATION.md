# Verifikasi Hardware — Gateway (Tahap 0)

Tanggal audit: 2026-12-07. Tidak ada transmit. Tidak ada perangkat radio atau soundcard USB terhubung ke mesin audit.

## 1. Fakta (diukur di mesin audit)

| Item | Hasil |
|------|-------|
| OS | Ubuntu 24.04.5 LTS (bukan Debian), kernel 7.0.0-44-generic |
| Virtualisasi | `kvm` (USB tablet QEMU terlihat, jadi VM) |
| CPU / RAM / Disk | 4 core / 12,6 GB (±7,4 GB tersedia) / 81 GB bebas |
| Rust | rustc/cargo 1.100.0; target terpasang: linux-gnu, windows-gnu, windows-msvc |
| Kartu suara ALSA | 1 kartu: Intel HDA (virtual). **Tidak ada soundcard USB.** |
| `aplay`/`arecord` | ada |
| Header ALSA (`libasound2-dev`), `pkg-config` | terpasang 2026-12-07 (ALSA 1.2.11); CPAL 0.18 terkompilasi |
| USB | hanya root hub dan tablet QEMU. **Tidak ada radio/kabel/soundcard.** |
| Port serial | tidak ada `/dev/ttyUSB*`, `/dev/ttyACM*` |
| Grup pengguna | tidak termasuk `audio` |
| PostgreSQL | klien dan layanan ada di mesin ini. Tidak disentuh; dipakai proyek lain, jadi gateway akan memakai database/peran sendiri hanya atas persetujuan |
| systemd | ada |

## 2. Asumsi (belum terbukti)

- Mesin pilot nanti Debian di VM Proxmox; mesin audit ini Ubuntu. Perilaku USB passthrough soundcard ke VM belum diuji.
- Dua soundcard USB bisa dibedakan secara stabil (by-path/serial). Belum ada perangkat untuk dibuktikan.

## 3. Belum diketahui, dibutuhkan dari hardware nyata (blocker)

Per radio SCOM FC10 PRO (dan DSR sebagai target evaluasi). Tidak ada yang diisi dari tebakan; semua `UNVERIFIED`.

| # | Pertanyaan | Status |
|---|------------|--------|
| 1 | Revisi hardware dan firmware | UNVERIFIED |
| 2 | Jenis konektor aksesori dan pinout (MIC, SPK, PTT, GND) | UNVERIFIED |
| 3 | Level audio keluar (speaker/line) dan masuk (mic), impedansi | UNVERIFIED |
| 4 | Metode PTT dan batas listrik (tegangan/arus) antarmuka | UNVERIFIED |
| 5 | Perlu isolasi/atenuasi antara soundcard dan radio? | UNVERIFIED |
| 6 | Ada protokol programming/kontrol? (menentukan jalur tone otomatis vs manual) | UNVERIFIED |
| 7 | Perilaku VOX/squelch untuk deteksi RX | UNVERIFIED |
| 8 | Dua soundcard USB: model, serial/by-path stabil, passthrough Proxmox | UNVERIFIED |
| 9 | Konfigurasi antena (Mode A/B), rating combiner jika Mode B | UNVERIFIED |
| 10 | Izin frekuensi/daya di wilayah operasi | belum dinyatakan |

## 4. Langkah sebelum Tahap 1 gateway

1. Jawab G-03 poin 1–4 di `DECISIONS.md`.
2. Pasang `libasound2-dev` dan `pkg-config` (butuh sudo; dijalankan pengguna, mis. `! sudo apt install -y libasound2-dev pkg-config`).
3. Sediakan dokumentasi/foto konektor FC10 PRO atau izinkan pengukuran terkendali.

Tahap 1 (core, mock audio, mock PTT, interlock, watchdog) tidak memerlukan hardware dan dapat dimulai setelah poin 1.

## 5. Temuan enumerasi audio (2026-12-07, mesin audit, tanpa soundcard USB)

- CPAL/ALSA melaporkan satu kartu fisik sebagai banyak "perangkat" (`alsa:front:CARD=Intel`, `surround40:`, `surround51:`, dll.), ditambah `alsa:default`, `alsa:pipewire`, `alsa:null`.
- Akibatnya pemilih `name_contains`/`by_path` pada soundcard USB nyata hampir pasti memberi hasil `ambiguous` (beberapa PCM untuk kartu yang sama). Belum ditangani: perlu aturan memilih satu PCM per kartu (mis. `hw:`/`plughw:` saja) setelah diuji dengan soundcard USB nyata. Sampai itu, hasil `ambiguous` memang ditolak, bukan dipilih acak.
- `usb_serial` dan `by_path` hanya mencocokkan ID/alamat yang dilaporkan CPAL; belum terbukti memuat serial USB.
