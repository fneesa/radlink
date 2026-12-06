# 00 — PRD dan Ringkasan Produk

Status: **Draft rancangan awal (belum diverifikasi hardware)**
Platform prioritas: Windows Desktop · Bahasa inti: Rust

## 1. Ringkasan

Aplikasi desktop untuk mendeteksi kabel pemrograman HT secara otomatis saat dicolokkan (One-Plug Auto Detection), mengidentifikasi kabel dan—jika protokolnya tersedia dan aman—radio, lalu membaca, mengedit, dan menulis konfigurasi radio.

Tahap pertama hanya membuktikan fondasi deteksi USB/port/kabel. Aplikasi **belum** mengklaim dapat mengenali radio secara universal.

## 2. Masalah dan tujuan

| Aspek | Target |
|---|---|
| Pengalaman pengguna | Colok kabel → aplikasi mulai mendeteksi sendiri. Tanpa kombinasi tombol HT. |
| Kejujuran status | Status USB, kabel, radio, dan kapabilitas ditampilkan terpisah. |
| Keamanan | Deteksi tidak pernah mengirim perintah tulis. Tulis hanya setelah validasi dan konfirmasi. |
| Ekspansi | Model, kabel, dan chipset baru ditambah lewat data/adapter, bukan `if/else` tersebar. |

## 3. Persona

- **Operator radio non-teknis:** ingin colok kabel dan melihat status yang jelas.
- **Teknisi/amatir berpengalaman:** ingin membaca, mengedit, dan menyimpan profil kanal.
- **Tim engineering/QA:** butuh log, bukti pengujian, dan matriks kompatibilitas.

## 4. Lingkup

### Tahap 1 (dalam lingkup)
- Pemantauan plug-and-play USB di Windows.
- Enumerasi VID/PID, descriptor, chipset USB-to-serial, COM port.
- Pemeriksaan status driver dan akses port.
- Pencocokan kabel berbasis database (bukti berlapis, lihat dokumen 02).
- Dashboard dengan status bertahap dan log diagnostik.
- Uji otomatis connect/disconnect.

### Tahap 2 (sebagian: kerangka + AutoTone; tanpa protokol radio nyata)
Status: `radlink-adapters` (penjaga probe/baca/tulis, diuji dengan mock sintetis) dan `radlink-tone` (Sync Mode A, tabel perlu diverifikasi per model) sudah ada. Adapter protokol nyata, identifikasi, baca, dan tulis BELUM ada: butuh dokumentasi resmi dan radio uji. Framework UI desktop kini GPUI (menggantikan rekomendasi Tauri di docs/01 §7 dan D-07).

- Registri protokol dan adapter per keluarga protokol.
- Identifikasi radio aman, pembacaan, editor, validasi, penulisan, read-back.
- AutoTone Sync Mode A (normalisasi CTCSS/DCS dari data konfigurasi).

### Tahap 3 (backlog)
- Ekspansi model/kabel, dukungan Linux, evaluasi DMR.

### Di luar lingkup
- Sistem gateway, repeater, cross-band, SIP/VoIP.
- Fitur untuk menonaktifkan batasan perangkat atau regulasi.
- Pengunduhan/instalasi driver secara diam-diam.

## 5. Requirement fungsional (Tahap 1)

| ID | Requirement | Prioritas |
|---|---|---|
| FR-01 | Aplikasi memantau perubahan USB tanpa intervensi pengguna. | Wajib |
| FR-02 | Saat perangkat baru muncul, deteksi dimulai otomatis. | Wajib |
| FR-03 | Membaca VID, PID, manufacturer, product, serial number (jika tersedia). | Wajib |
| FR-04 | Mengidentifikasi chipset USB-to-serial yang dikenal. | Wajib |
| FR-05 | Memetakan perangkat ke COM port/interface dengan bukti, bukan tebakan. | Wajib |
| FR-06 | Memeriksa status driver dan akses port (busy, permission, tidak ada). | Wajib |
| FR-07 | Mencocokkan kandidat kabel dengan tingkat keyakinan. | Wajib |
| FR-08 | Menampilkan tahapan status yang eksplisit (lihat dokumen 01, §4). | Wajib |
| FR-09 | Debounce: satu koneksi fisik hanya memicu satu siklus deteksi. | Wajib |
| FR-10 | Menulis log diagnostik per tahap dan per event USB. | Wajib |
| FR-11 | Menyediakan laporan kompatibilitas yang dapat diekspor (serial disamarkan secara default). | Wajib |
| FR-12 | Tidak mengirim byte apa pun ke port selama tahap deteksi pasif. | Wajib |

## 6. Requirement nonfungsional

| ID | Kategori | Requirement |
|---|---|---|
| NFR-01 | Responsivitas | UI tidak membeku saat enumerasi/I/O; operasi I/O asynchronous. |
| NFR-02 | Ketahanan | Setiap I/O punya timeout; disconnect di tengah operasi ditangani tanpa crash. |
| NFR-03 | Keamanan | Tidak ada operasi tulis selama deteksi; tulis butuh konfirmasi eksplisit. |
| NFR-04 | Privasi | Serial number dan data perangkat tidak dikirim keluar tanpa persetujuan. |
| NFR-05 | Offline | Fungsi inti berjalan tanpa internet setelah dependensi terpasang. |
| NFR-06 | Pembaruan data | Database kompatibilitas punya versi sendiri, terpisah dari binary aplikasi. |
| NFR-07 | Lisensi | Dependensi diaudit; kode pihak ketiga (termasuk referensi CHIRP) tidak disalin tanpa pemeriksaan lisensi. |
| NFR-08 | Build | Build reproducible (lockfile, toolchain terpin). |
| NFR-09 | Portabilitas | Abstraksi OS agar jalur Linux dapat ditambahkan nanti. |

## 7. Metrik keberhasilan Tahap 1

- Pada Windows target, colok kabel → status "USB terdeteksi" dalam batas waktu yang ditetapkan (target awal: ≤ 2 detik, **asumsi, perlu diukur**).
- 0 event tulis tercatat selama deteksi pada log.
- Uji connect/disconnect 100 siklus tanpa crash atau status "hantu".
- Semua kabel uji tercatat di matriks hardware dengan bukti.

## 8. Fakta, hipotesis, dan yang perlu diuji

| Klaim | Status |
|---|---|
| Kabel USB-to-serial umumnya muncul sebagai COM port di Windows. | Fakta umum; **verifikasi per chipset**. |
| VID/PID chipset (misal CH340, CP210x, FTDI, Prolific) dapat dikenali dari descriptor. | Hipotesis; **verifikasi nilai VID/PID aktual** dengan perangkat nyata. |
| VID/PID kabel cukup untuk memastikan model radio. | **Ditolak** — tidak boleh diasumsikan. |
| Konektor fisik sama berarti pinout/elektronik sama. | **Ditolak** — harus dibuktikan per kabel. |
| Kabel dapat mendeteksi tone RF langsung. | **Ditolak** — data tone hanya dari konfigurasi, bukan analisis RF. |
| Radio tertentu mendukung baca/tulis lewat kabel tertentu. | **Belum diketahui** — hanya dinyatakan setelah uji hardware. |

## 9. Asumsi

- Target awal: Windows 10/11 64-bit.
- Driver chipset USB-to-serial dipasang pengguna (atau dari sumber resmi); aplikasi hanya memeriksa dan memberi petunjuk.
- Tahap 1 tidak memerlukan koneksi internet.

## 10. Pertanyaan yang memerlukan perangkat nyata

1. Berapa VID/PID dan nama chipset untuk setiap kabel yang dimiliki tim?
2. Driver versi berapa yang terpasang, dan apakah port muncul tanpa driver tambahan?
3. Apakah ada kabel yang memakai chipset sama tetapi rangkaian berbeda?
4. Apakah tersedia HT uji untuk tahap 2, dan dokumentasi protokol resminya?
5. Apakah ada pembatasan lisensi atau regulasi di wilayah target untuk tiap model?

## 11. Dokumen terkait

- [01 — Arsitektur dan alur deteksi](01-arsitektur-dan-alur-deteksi.md)
- [02 — Skema Compatibility Database](02-skema-compatibility-database.md)
- [03 — Kontrak trait Rust](03-kontrak-trait.md)
- [04 — Rencana pengujian](04-rencana-pengujian.md)
- [05 — Risiko, asumsi, dan keputusan](05-risiko-keputusan.md)
