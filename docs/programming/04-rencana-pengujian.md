# 04 — Rencana Pengujian

Simulasi tidak dihitung sebagai bukti dukungan hardware. Setiap hasil yang masuk ke Compatibility DB harus berasal dari pengujian nyata yang tercatat.

## 1. Tingkat pengujian

### 1.1 Unit test (Tahap 1)
- Parser descriptor USB dan string VID/PID (format hex, panjang, nilai tidak valid).
- Pemetaan signature → chipset.
- Aturan `CableIdentifier`: kecocokan tunggal, ambigu, tidak ada kecocokan, dan kasus "VID/PID chipset saja → confidence low".
- Debounce event: rangkaian arrive/remove cepat hanya menghasilkan satu siklus.
- Validator status database: `verified` ditolak tanpa `CompatibilityTest` pass; `limitations` kosong ditolak untuk status < verified; deteksi USB tidak menaikkan status identify/read/write.
- Enum error: setiap varian `PortError` dipetakan ke status UI yang benar.

### 1.2 Integration test dengan mock (Tahap 1)
Mock transport dan mock USB/PnP yang dapat memicu skenario:
- Arrive → driver OK → port ditemukan → kabel dikenal.
- Arrive → driver missing / error code / access denied.
- Port busy (sudah dibuka proses lain).
- Dua port kandidat (ambigu).
- Disconnect di tengah tahap apa pun → kembali ke `MenungguPerangkat`, tanpa crash, log tercatat.
- Burst event (flapping) → debounce.
- **Assert tanpa byte tulis:** mock transport mencatat setiap byte keluar; pada fase deteksi, daftar harus kosong.

### 1.3 Hardware-in-the-loop (HIL) — Tahap 1
Untuk setiap kabel uji:
1. Komputer dalam keadaan tanpa kabel, aplikasi sudah berjalan.
2. Colok kabel. **Tidak menekan tombol apa pun pada HT** (HT boleh tidak dinyalakan atau tidak terhubung ke kabel untuk tes kabel saja).
3. Catat latensi "USB terdeteksi", status driver, nama COM port, dan kandidat kabel.
4. Cabut. Catat status kembali ke "Menunggu perangkat".
5. Ulangi 100 siklus connect/disconnect; catat crash, status hantu, dan kebocoran handle.
6. Uji dengan driver bawaan Windows dan driver vendor (jika berbeda), dan catat versinya.
7. Uji dengan port yang sedang dibuka oleh aplikasi lain (mis. terminal serial) → harus "Port sedang dipakai".

### 1.4 HIL — Tahap 2 (radio)
Per model/firmware, terpisah per kapabilitas:
- **detect**: kabel terhubung, HT tidak dinyalakan vs dinyalakan (catat apakah identifikasi memerlukan langkah manual).
- **identify**: respons protokol valid; model/varian sesuai label fisik/menu radio.
- **read**: baca dua kali, hasilnya identik; checksum valid; data tidak berubah di sisi radio.
- **edit & validasi**: nilai di luar batas ditolak; field tak didukung tidak muncul.
- **write**: pada radio uji dengan konfigurasi cadangan sudah tersimpan; tulis satu perubahan kecil; read-back dan bandingkan.
- **verify**: bandingkan citra; laporkan selisih byte.
- **gangguan**: cabut di tengah baca dan tulis (pada radio uji) → hasil harus `MemeriksaManual` untuk tulis, bukan sukses diam-diam.

## 2. Matriks hardware (template)

Isi satu baris per kombinasi yang diuji. Baris kosong di kolom "bukti" berarti status tidak boleh dinaikkan.

| Tanggal | App | OS & build | Driver | Kabel (chipset, VID/PID) | Radio, varian | Firmware | Detect | Identify | Read | Edit | Write | Verify | Gangguan | Log | Catatan |
|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|
| — | — | — | — | — | — | — | — | — | — | — | — | — | — | — | (belum ada data) |

Aturan pengisian:
- Nilai kapabilitas: `pass` / `partial` / `fail` / `n/a`.
- Kolom Log wajib berisi referensi berkas log yang disimpan.
- Radio/firmware yang tidak tersedia untuk diuji tidak diisi `pass`.

## 3. Kriteria lulus Tahap 1

- [ ] Deteksi USB otomatis tanpa tombol HT pada seluruh kabel uji.
- [ ] Tidak ada byte tulis tercatat selama fase deteksi (bukti dari log & mock).
- [ ] Driver, port busy, dan ambigu ditampilkan dengan status yang benar.
- [ ] 100 siklus connect/disconnect tanpa crash.
- [ ] Latensi "USB terdeteksi" diukur dan dilaporkan.
- [ ] Log diagnostik per tahap tersedia dan dapat diekspor dengan serial disamarkan.
- [ ] Matriks hardware tahap 1 terisi untuk setiap kabel yang diklaim.

## 4. Kriteria lulus Tahap 2 (per model)

- [ ] Identifikasi aman: tidak ada tulis; respons dicatat.
- [ ] Read dua kali konsisten.
- [ ] Write hanya pada model dengan status `write ≥ partially_verified`, dengan konfirmasi dan read-back.
- [ ] Gangguan saat tulis menghasilkan status `MemeriksaManual`, bukan sukses.
- [ ] Batasan dan known issues dicatat di database.

## 5. Data uji dan fixture

- Descriptor USB dan respons protokol yang direkam dari hardware disimpan di `tests/fixtures/` dengan serial disamarkan.
- Fixture dari simulasi diberi label `synthetic` dan tidak dihitung sebagai bukti.
- Tidak ada firmware pihak ketiga yang disalin ke fixture tanpa pemeriksaan lisensi.

## 6. Hal yang belum dapat diuji tanpa perangkat

- VID/PID kabel dan chipset aktual.
- Perilaku driver vendor di Windows 10 vs 11.
- Protokol dan respons setiap model radio.
- Dampak akses USB mentah terhadap driver serial (lihat dokumen 01 §8).
