# 05 — Risiko, Asumsi, dan Keputusan

## 1. Keputusan yang sudah diambil (rancangan)

| ID | Keputusan | Alasan | Status |
|---|---|---|---|
| D-01 | Inti aplikasi ditulis dalam Rust. | Sesuai mandat; batas memori dan konkurensi yang baik untuk I/O serial. | Diterima |
| D-02 | Deteksi tahap 1 bersifat pasif; tidak ada byte tulis. | Prinsip "Safe by default". | Diterima |
| D-03 | Status USB, kabel, radio, dan kapabilitas dipisah. | Mencegah klaim "Connected" yang menyesatkan. | Diterima |
| D-04 | Kapabilitas detect/identify/read/edit/write/verify independen. | Dukungan parsial per model harus jujur. | Diterima |
| D-05 | Database kompatibilitas versi terpisah dari binary. | Penambahan model tanpa rilis ulang. | Diterima |
| D-06 | Utamakan API PnP Windows dan COM port; hindari akses USB mentah. | Akses mentah dapat mengganggu driver serial bawaan. | Diterima, perlu spike |
| D-07 | Framework UI: Tauri 2 sebagai rekomendasi sementara. | Cocok untuk dashboard; inti tetap Rust. | **Menunggu spike** |
| D-08 | Tidak mengambil kode CHIRP tanpa pemeriksaan lisensi. | Kewajiban lisensi dan atribusi. | Diterima |
| D-09 | Tulis hanya lewat `WriteToken` yang dibuat orchestrator setelah konfirmasi. | Mencegah tulis tidak sengaja dari jalur lain. | Diterima |
| D-10 | Ambiguitas port/kabel ditampilkan sebagai daftar kandidat, bukan dipilih acak. | Menghindari kesalahan diam-diam. | Diterima |

## 2. Keputusan yang harus diambil (terbuka)

| ID | Pertanyaan | Opsi | Dibutuhkan untuk |
|---|---|---|---|
| Q-01 | Framework UI final | Tauri 2 / egui / Slint / Iced | Awal implementasi UI |
| Q-02 | Library enumerasi USB | Hanya `serialport` + PnP / tambah `nusb` | Tahap 1 |
| Q-03 | Metode event arrival | WM_DEVICECHANGE / polling + debounce | Tahap 1 |
| Q-04 | Lisensi aplikasi | Belum ditentukan (perlu keputusan pemilik produk) | Distribusi |
| Q-05 | Kebijakan log: serial disamarkan default atau opsional | Default disamarkan / default lengkap | Diagnostik |
| Q-06 | Ambang keyakinan untuk "kabel teridentifikasi" | Ditetapkan dari data uji | Tahap 1 |

## 3. Risiko

| ID | Risiko | Dampak | Kemungkinan | Mitigasi |
|---|---|---|---|---|
| R-01 | VID/PID chipset umum dipakai banyak kabel berbeda. | Salah identifikasi kabel. | Tinggi | Confidence `low` + daftar kandidat + bukti tambahan (string descriptor, serial). |
| R-02 | Kabel dengan konektor sama tetapi elektronik berbeda. | Tulis ke radio dengan asumsi salah. | Sedang | Konektor bukan bukti; write hanya setelah verifikasi per kabel. |
| R-03 | Probe pasif ternyata tetap memicu perilaku radio (mis. mode berubah). | Konfigurasi radio terganggu. | Sedang | Probe hanya protokol terdokumentasi; uji HIL; circuit breaker. |
| R-04 | Akses USB mentah mengganti driver serial. | Port tidak berfungsi lagi. | Sedang | D-06; hindari libusb/WinUSB kecuali perlu. |
| R-05 | Event PnP berulang (flapping) memicu deteksi ganda. | Status tidak stabil, beban CPU. | Tinggi | Debounce di Device Monitor. |
| R-06 | Disconnect saat tulis. | Konfigurasi radio rusak/setengah tertulis. | Sedang | Status `MemeriksaManual`; read-back; dokumentasi risiko; tidak menjanjikan pemulihan otomatis. |
| R-07 | Driver vendor berbeda per OS/versi. | Hasil uji tidak berlaku umum. | Tinggi | Catat OS dan versi driver per uji. |
| R-08 | Klaim dukungan spekulatif masuk database. | Kepercayaan pengguna rusak; risiko keselamatan. | Sedang | Validator status; hanya hasil `CompatibilityTest` pass menaikkan status. |
| R-09 | Pelanggaran lisensi dari kode pihak ketiga. | Masalah hukum. | Rendah–sedang | D-08; audit dependensi dan lisensi. |
| R-10 | Batas frekuensi/regulasi berbeda per wilayah. | Pengguna melanggar ketentuan. | Sedang | Validasi per wilayah di database; tidak ada fitur untuk melewati batasan. |
| R-11 | Framework UI tidak stabil di Windows untuk akses serial. | Waktu pengembangan terbuang. | Rendah | Spike sebelum komitmen (D-07). |
| R-12 | Serial number pengguna bocor lewat log/laporan. | Privasi. | Sedang | Penyamaran default saat ekspor. |

## 4. Asumsi yang perlu divalidasi

| ID | Asumsi | Cara validasi |
|---|---|---|
| A-01 | Kabel USB-to-serial target muncul sebagai COM port di Windows 10/11. | HIL, catat driver. |
| A-02 | VID/PID chipset target dapat diambil dari descriptor PnP. | Spike enumerasi. |
| A-03 | Latensi deteksi cukup kecil untuk pengalaman "colok dan lihat". | Ukur di HIL (target awal ≤ 2 detik, belum terverifikasi). |
| A-04 | Tim memiliki akses ke kabel dan radio uji. | Konfirmasi tim (lihat pertanyaan §5). |
| A-05 | Tidak semua radio mendukung identifikasi otomatis. | Dokumentasi protokol + uji. |

## 5. Data yang diperlukan dari tim (blocker)

Hal berikut tidak dapat diselesaikan dari dokumen saja:

1. Daftar kabel fisik yang dimiliki, dengan foto label/PCB dan hasil `Get-PnpDevice` atau Device Manager (VID/PID, instance ID).
2. Daftar HT uji beserta dokumentasi protokol resmi yang tersedia.
3. Target versi Windows dan driver chipset yang diuji.
4. Keputusan Q-01 sampai Q-06 (atau izin untuk mengambil default yang diusulkan).

## 6. Langkah berikutnya yang disarankan

1. Spike enumerasi: daftar COM port + VID/PID + event arrival pada satu kabel uji (tanpa radio).
2. Spike UI: dashboard status bertahap di framework kandidat (Tauri 2 vs egui).
3. Tulis validator database dan contoh entri placeholder yang ditandai `experimental`.
4. Susun test mock untuk Tahap 1 dan HIL checklist.
5. Setelah data kabel tersedia, isi matriks hardware tahap 1.
